//! Notificaciones (alertas del último día de todos los equipos visibles por
//! grupos, con reconocer, ignorar y borrar) e Informes: árbol de equipos,
//! informe detallado por equipo y panel de salud que se refresca cada segundo.

use crate::os_icons::device_os_icon;
use crate::theme::{bar_color, Palette};
use crate::ui::*;
use crate::{Client, Page};
use chrono::{DateTime, Local, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;
use uuid::Uuid;

/// Segundos de historia del panel en vivo.
const LIVE_WINDOW: usize = 90;

#[derive(Debug, Clone, Deserialize)]
pub struct FeedAlert {
    pub id: Uuid,
    pub device_id: Uuid,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub rule: Option<String>,
    pub severity: String,
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub occurrence_count: i32,
    pub last_seen_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct LiveSample {
    pub cpu: f32,
    pub ram: f32,
    pub gpu: Option<f32>,
    /// % usado del disco más lleno.
    pub disk: f32,
    pub disk_active: Option<f32>,
    pub rx: f64,
    pub tx: f64,
    pub ram_used_mb: f64,
    pub ram_total_mb: f64,
    pub cores: u64,
    pub uptime_h: f64,
    pub disks: Vec<(String, f32, f64, f64)>,
}

impl LiveSample {
    fn from_json(v: &Value) -> Self {
        let f = |k: &str| v.get(k).and_then(Value::as_f64);
        let disks: Vec<(String, f32, f64, f64)> = v
            .get("disks")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|d| {
                        (
                            d.get("mount").and_then(Value::as_str).unwrap_or("").to_string(),
                            d.get("used_pct").and_then(Value::as_f64).unwrap_or(0.) as f32,
                            d.get("free_gb").and_then(Value::as_f64).unwrap_or(0.),
                            d.get("total_gb").and_then(Value::as_f64).unwrap_or(0.),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        LiveSample {
            cpu: f("cpu_pct").unwrap_or(0.) as f32,
            ram: f("ram_pct").unwrap_or(0.) as f32,
            gpu: f("gpu_pct").map(|g| g as f32),
            disk: disks.iter().map(|d| d.1).fold(0., f32::max),
            disk_active: f("disk_active_pct").map(|g| g as f32),
            rx: f("net_rx_bps").unwrap_or(0.),
            tx: f("net_tx_bps").unwrap_or(0.),
            ram_used_mb: f("ram_used_mb").unwrap_or(0.),
            ram_total_mb: f("ram_total_mb").unwrap_or(0.),
            cores: v.get("cores").and_then(Value::as_u64).unwrap_or(0),
            uptime_h: f("uptime_hours").unwrap_or(0.),
            disks,
        }
    }
}

fn http() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new())
    })
}

/// GET que devuelve el JSON o el mensaje de error del servidor.
fn get_json(url: String, tok: String) -> Result<Value, String> {
    let r = http().get(url).bearer_auth(tok).send().map_err(|e| e.to_string())?;
    let ok = r.status().is_success();
    let v: Value = r.json().map_err(|e| e.to_string())?;
    if ok {
        Ok(v)
    } else {
        Err(v.get("error").and_then(Value::as_str).unwrap_or("error del servidor").to_string())
    }
}

fn ago(t: DateTime<Utc>) -> String {
    let s = (Utc::now() - t).num_seconds().max(0);
    match s {
        0..=59 => "ahora".into(),
        60..=3599 => format!("hace {} min", s / 60),
        3600..=86_399 => format!("hace {} h", s / 3600),
        _ => format!("hace {} d", s / 86_400),
    }
}

fn local(t: &str) -> String {
    DateTime::parse_from_rfc3339(t)
        .map(|d| d.with_timezone(&Local).format("%d/%m %H:%M").to_string())
        .unwrap_or_default()
}

fn sev_color(sev: &str, status: &str, p: Palette) -> u32 {
    if status == "resolved" {
        p.success
    } else if sev == "critical" {
        p.danger
    } else {
        p.warning
    }
}

/// Icono según la regla (o la huella para alertas viejas).
pub fn rule_icon(rule: Option<&str>, fingerprint: &str) -> IconName {
    let r = rule.unwrap_or_else(|| fingerprint.split(':').next().unwrap_or(""));
    match r {
        "cpu_sustained" | "cpu_high" => IconName::Cpu,
        "ram_sustained" | "ram_high" | "out_of_memory" => IconName::MemoryStick,
        "disk_low" | "disk_c_low" | "disk_trend" | "disk_errors" => IconName::HardDrive,
        "smart" => IconName::HeartPulse,
        "crash" => IconName::Skull,
        "unexpected_shutdown" => IconName::PowerOff,
        "hardware_errors" => IconName::Microchip,
        "pending_reboot" => IconName::RotateCcw,
        _ if fingerprint.starts_with("check") => IconName::ListChecks,
        _ => IconName::TriangleAlert,
    }
}

fn fmt_rate(bps: f64) -> String {
    crate::health_view::fmt_rate(bps)
}

/// Gráfico de línea con área (valores 0-100).
fn area_chart(values: Vec<f32>, color: u32, h: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let n = values.len();
            if n < 2 {
                return;
            }
            let bx: f32 = bounds.origin.x.into();
            let by: f32 = bounds.origin.y.into();
            let bw: f32 = bounds.size.width.into();
            let bh: f32 = bounds.size.height.into();
            if bw < 2. || bh < 2. {
                return;
            }
            let pt = |i: usize, v: f32| point(px(bx + bw * i as f32 / (n - 1) as f32), px(by + bh - bh * v.clamp(0., 100.) / 100. * 0.96));
            let mut fill = PathBuilder::fill();
            fill.move_to(point(px(bx), px(by + bh)));
            for (i, v) in values.iter().enumerate() {
                fill.line_to(pt(i, *v));
            }
            fill.line_to(point(px(bx + bw), px(by + bh)));
            fill.close();
            if let Ok(path) = fill.build() {
                window.paint_path(path, rgba((color << 8) | 0x2E));
            }
            let mut line = PathBuilder::stroke(px(1.8));
            for (i, v) in values.iter().enumerate() {
                if i == 0 {
                    line.move_to(pt(i, *v));
                } else {
                    line.line_to(pt(i, *v));
                }
            }
            if let Ok(path) = line.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .w_full()
    .h(px(h))
}

/// Anillo de porcentaje.
fn ring(pct: Option<f32>, color: u32, track: u32, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let bx: f32 = bounds.origin.x.into();
            let by: f32 = bounds.origin.y.into();
            let bw: f32 = bounds.size.width.into();
            let bh: f32 = bounds.size.height.into();
            let r = bw.min(bh) / 2. - 6.;
            let (cx0, cy0) = (bx + bw / 2., by + bh / 2.);
            let arc = |from: f32, to: f32| {
                let mut pb = PathBuilder::stroke(px(8.));
                let steps = ((to - from) * 64.).ceil().max(2.) as usize;
                for s in 0..=steps {
                    let a = (from + (to - from) * s as f32 / steps as f32) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                    let p0 = point(px(cx0 + r * a.cos()), px(cy0 + r * a.sin()));
                    if s == 0 {
                        pb.move_to(p0);
                    } else {
                        pb.line_to(p0);
                    }
                }
                pb.build()
            };
            if let Ok(path) = arc(0., 1.) {
                window.paint_path(path, rgb(track));
            }
            if let Some(v) = pct {
                let frac = (v / 100.).clamp(0., 1.);
                if frac > 0.004 {
                    if let Ok(path) = arc(0., frac) {
                        window.paint_path(path, rgb(color));
                    }
                }
            }
        },
    )
    .size(px(size))
}

impl Client {
    // ------------------------------------------------------------------
    // Datos
    // ------------------------------------------------------------------

    pub fn load_alert_feed(&mut self, cx: &mut Context<Self>) {
        let Some(auth) = &self.auth else { return };
        let base = self.base_url(cx);
        let tok = auth.token.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { get_json(format!("{base}/api/v1/alerts/feed?hours=24"), tok) })
                .await;
            this.update(cx, |this, cx| {
                if let Ok(v) = res {
                    if let Ok(list) = serde_json::from_value::<Vec<FeedAlert>>(v) {
                        this.alert_feed = list;
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn load_device_report(&mut self, cx: &mut Context<Self>) {
        let Some(auth) = &self.auth else { return };
        let Some(did) = self.report_device else { return };
        let base = self.base_url(cx);
        let tok = auth.token.clone();
        self.report_loading = true;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { get_json(format!("{base}/api/v1/devices/{did}/report"), tok) })
                .await;
            this.update(cx, |this, cx| {
                this.report_loading = false;
                if this.report_device == Some(did) {
                    match res {
                        Ok(v) => {
                            this.report_data = Some(v);
                            this.report_status.clear();
                        }
                        Err(e) => this.report_status = format!("No se pudo cargar el informe: {e}"),
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn select_report_device(&mut self, did: Option<Uuid>, cx: &mut Context<Self>) {
        if self.report_device == did {
            return;
        }
        self.report_device = did;
        self.report_data = None;
        self.live.clear();
        self.live_error.clear();
        self.live_running = None;
        self.alert_ignore_menu = None;
        if did.is_some() {
            self.load_device_report(cx);
            self.start_live(cx);
        } else {
            self.load_audit(cx);
        }
        cx.notify();
    }

    /// Bucle de 1 s del panel en vivo; se corta solo al salir de Informes o
    /// cambiar de equipo.
    pub fn start_live(&mut self, cx: &mut Context<Self>) {
        let Some(auth) = &self.auth else { return };
        let Some(did) = self.report_device else { return };
        if self.live_running == Some(did) {
            return;
        }
        self.live_running = Some(did);
        self.live_gen = self.live_gen.wrapping_add(1);
        let gen = self.live_gen;
        let base = self.base_url(cx);
        let tok = auth.token.clone();
        cx.spawn(async move |this, cx| loop {
            let (b, t) = (base.clone(), tok.clone());
            let res = cx
                .background_executor()
                .spawn(async move { get_json(format!("{b}/api/v1/devices/{did}/live"), t) })
                .await;
            let mut failed = false;
            let keep = this
                .update(cx, |this, cx| {
                    if this.live_gen != gen || this.report_device != Some(did) || this.page != Page::Reports {
                        if this.live_gen == gen {
                            this.live_running = None;
                        }
                        return false;
                    }
                    match res {
                        Ok(v) => {
                            this.live_error.clear();
                            this.live.push_back(LiveSample::from_json(&v));
                            while this.live.len() > LIVE_WINDOW {
                                this.live.pop_front();
                            }
                        }
                        Err(e) => {
                            failed = true;
                            this.live_error = e;
                        }
                    }
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
            cx.background_executor().timer(Duration::from_millis(if failed { 5000 } else { 1000 })).await;
        })
        .detach();
    }

    fn post_and_refresh(&mut self, path: String, body: Option<Value>, delete: bool, cx: &mut Context<Self>) {
        let Some(auth) = &self.auth else { return };
        let base = self.base_url(cx);
        let tok = auth.token.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let url = format!("{base}{path}");
                    let req = if delete { http().delete(url) } else { http().post(url) };
                    let req = match body {
                        Some(b) => req.json(&b),
                        None => req,
                    };
                    let r = req.bearer_auth(tok).send().map_err(|e| e.to_string())?;
                    if r.status().is_success() {
                        Ok(())
                    } else {
                        let v: Value = r.json().unwrap_or(Value::Null);
                        Err(v.get("error").and_then(Value::as_str).unwrap_or("error del servidor").to_string())
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if let Err(e) = res {
                    this.report_status = e;
                }
                this.load_alert_feed(cx);
                if this.report_device.is_some() {
                    this.load_device_report(cx);
                }
                this.load_device_alerts(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn delete_alerts(&mut self, ids: Vec<Uuid>, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        // Se quitan ya de la vista; el servidor confirma al recargar.
        self.alert_feed.retain(|a| !ids.contains(&a.id));
        self.post_and_refresh("/api/v1/alerts/delete".into(), Some(serde_json::json!({ "ids": ids })), false, cx);
    }

    pub fn ignore_alert(&mut self, id: Uuid, duration: &str, cx: &mut Context<Self>) {
        self.alert_ignore_menu = None;
        self.alert_feed.retain(|a| a.id != id);
        self.post_and_refresh(format!("/api/v1/alerts/{id}/ignore"), Some(serde_json::json!({ "duration": duration })), false, cx);
    }

    pub fn ack_feed_alert(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if let Some(a) = self.alert_feed.iter_mut().find(|a| a.id == id) {
            a.status = "acknowledged".into();
        }
        self.post_and_refresh(format!("/api/v1/alerts/{id}/acknowledge"), None, false, cx);
    }

    pub fn clear_ignores(&mut self, did: Uuid, cx: &mut Context<Self>) {
        self.post_and_refresh(format!("/api/v1/devices/{did}/alert-ignores"), None, true, cx);
    }

    /// Alertas activas por equipo: (cantidad, ¿alguna crítica?).
    fn active_by_device(&self) -> HashMap<Uuid, (usize, bool)> {
        let mut m: HashMap<Uuid, (usize, bool)> = HashMap::new();
        for a in self.alert_feed.iter().filter(|a| a.status != "resolved") {
            let e = m.entry(a.device_id).or_default();
            e.0 += 1;
            e.1 |= a.severity == "critical";
        }
        m
    }

    pub fn has_active_alerts(&self) -> bool {
        self.alert_feed.iter().any(|a| a.status == "open")
    }

    // ------------------------------------------------------------------
    // Fila de alerta (bandeja e informe)
    // ------------------------------------------------------------------

    fn alert_row(&self, a: &FeedAlert, show_host: bool, scope: &'static str, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let id = a.id;
        let did = a.device_id;
        let col = sev_color(&a.severity, &a.status, p);
        let menu_open = self.alert_ignore_menu == Some(id);
        let open = a.status == "open";
        let resolved = a.status == "resolved";
        let icon = rule_icon(a.rule.as_deref(), &a.fingerprint);
        let title = if show_host { a.hostname.clone() } else { String::new() };
        let meta = format!(
            "{}{}{}",
            ago(a.last_seen_at),
            if a.occurrence_count > 1 { format!(" · ×{}", a.occurrence_count) } else { String::new() },
            match a.status.as_str() {
                "acknowledged" => " · visto",
                "resolved" => " · resuelta",
                _ => "",
            }
        );
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.canvas))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(30.))
                            .rounded(px(8.))
                            .bg(rgb(if resolved { p.badge_ok_bg } else if a.severity == "critical" { p.bad_soft } else { p.warn_soft }))
                            .text_color(rgb(col))
                            .child(Icon::new(icon).size(px(16.))),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{scope}-al-{id}")))
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .when(show_host, |d| d.cursor_pointer())
                            .when(show_host && !title.is_empty(), |d| {
                                d.child(div().text_xs().font_semibold().text_color(rgb(p.text)).truncate().child(title))
                            })
                            .child(div().text_xs().text_color(rgb(if resolved { p.muted } else { p.text })).child(a.summary.clone()))
                            .child(div().text_xs().text_color(rgb(p.faint)).child(meta))
                            .when(show_host, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.show_notifications = false;
                                    this.page = Page::Reports;
                                    this.select_report_device(Some(did), cx);
                                }))
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .when(open, |d| {
                                d.child(icon_btn_sm(SharedString::from(format!("{scope}-ack-{id}")), IconName::Check, "Marcar como vista", false, p).on_click(
                                    cx.listener(move |this, _, _, cx| this.ack_feed_alert(id, cx)),
                                ))
                            })
                            .when(!resolved, |d| {
                                d.child(
                                    icon_btn_sm(SharedString::from(format!("{scope}-ign-{id}")), IconName::BellOff, "Ignorar…", menu_open, p).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.alert_ignore_menu = if this.alert_ignore_menu == Some(id) { None } else { Some(id) };
                                            cx.notify();
                                        }),
                                    ),
                                )
                            })
                            .child(icon_btn_sm(SharedString::from(format!("{scope}-del-{id}")), IconName::Trash, "Borrar", false, p).on_click(
                                cx.listener(move |this, _, _, cx| this.delete_alerts(vec![id], cx)),
                            )),
                    ),
            )
            .when(menu_open, |d| {
                let chip = |key: &'static str, label: &'static str, cx: &mut Context<Self>| {
                    div()
                        .id(SharedString::from(format!("{scope}-ign-{key}-{id}")))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .px(px(8.))
                        .h(px(26.))
                        .rounded(px(7.))
                        .border_1()
                        .border_color(rgb(p.line2))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(p.text))
                        .hover(|s| s.bg(rgb(p.raised)))
                        .child(Icon::new(if key == "forever" { IconName::EyeOff } else { IconName::Clock }).size(px(13.)))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| this.ignore_alert(id, key, cx)))
                };
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .pl(px(40.))
                        .child(div().text_xs().text_color(rgb(p.muted)).child("Ignorar"))
                        .child(chip("day", "1 día", cx))
                        .child(chip("week", "1 semana", cx))
                        .child(chip("month", "1 mes", cx))
                        .child(chip("forever", "Siempre", cx)),
                )
            })
    }

    // ------------------------------------------------------------------
    // Bandeja de notificaciones
    // ------------------------------------------------------------------

    pub fn render_notifications_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        let open_tickets: Vec<_> = self
            .tickets
            .iter()
            .filter(|t| t.status != "resolved" && t.status != "closed")
            .take(8)
            .cloned()
            .collect();
        let alerts = self.alert_feed.clone();
        let has_items = !alerts.is_empty() || !open_tickets.is_empty();
        let all_ids: Vec<Uuid> = alerts.iter().map(|a| a.id).collect();
        let resolved_ids: Vec<Uuid> = alerts.iter().filter(|a| a.status == "resolved").map(|a| a.id).collect();
        let crit = alerts.iter().filter(|a| a.status != "resolved" && a.severity == "critical").count();
        let warn = alerts.iter().filter(|a| a.status != "resolved" && a.severity != "critical").count();
        let rows: Vec<Div> = alerts.iter().map(|a| self.alert_row(a, true, "nf", cx)).collect();

        div()
            .flex()
            .flex_col()
            .w(px(360.))
            .h_full()
            .p_4()
            .gap_3()
            .border_l_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(Icon::new(IconName::Bell).size(px(16.)).text_color(rgb(p.muted)))
                    .child(div().flex_1().text_sm().font_semibold().child("Último día"))
                    .when(crit > 0, |d| d.child(status_pill(crit.to_string(), p.danger, p.bad_soft)))
                    .when(warn > 0, |d| d.child(status_pill(warn.to_string(), p.warning, p.warn_soft)))
                    .child(icon_btn_sm("nf-refresh", IconName::RefreshCw, "Actualizar", false, p).on_click(cx.listener(|this, _, _, cx| {
                        this.load_alert_feed(cx);
                    })))
                    .when(!resolved_ids.is_empty(), |d| {
                        d.child(icon_btn_sm("nf-clear-resolved", IconName::CheckCheck, "Borrar las resueltas", false, p).on_click(
                            cx.listener(move |this, _, _, cx| this.delete_alerts(resolved_ids.clone(), cx)),
                        ))
                    })
                    .when(!all_ids.is_empty(), |d| {
                        d.child(icon_btn_sm("nf-clear-all", IconName::Trash, "Borrar todas", false, p).on_click(
                            cx.listener(move |this, _, _, cx| this.delete_alerts(all_ids.clone(), cx)),
                        ))
                    })
                    .child(icon_btn_sm("close-notif-panel", IconName::X, "Cerrar", false, p).on_click(cx.listener(|this, _, _, cx| {
                        this.show_notifications = false;
                        this.alert_ignore_menu = None;
                        cx.notify();
                    }))),
            )
            .when(!has_items, |d| {
                d.child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .p_4()
                        .rounded_xl()
                        .bg(rgb(p.canvas))
                        .border_1()
                        .border_color(rgb(p.border))
                        .child(Icon::new(IconName::BellCheck).size(px(34.)).text_color(rgb(p.success)))
                        .child(div().text_sm().font_semibold().child("Todo en orden"))
                        .child(div().text_xs().text_color(rgb(p.muted)).child("Sin alertas en las últimas 24 h en los equipos de tus grupos.")),
                )
            })
            .when(has_items, |d| {
                d.child(
                    div()
                        .id("notif-scroll")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .gap_2()
                        .overflow_y_scrollbar()
                        .children(rows)
                        .children(open_tickets.into_iter().map(|t| {
                            let tid = t.id;
                            div()
                                .id(SharedString::from(format!("nf-tk-{tid}")))
                                .p_3()
                                .rounded_lg()
                                .border_1()
                                .border_color(rgb(p.border))
                                .bg(rgb(p.canvas))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(p.raised)))
                                .flex()
                                .items_start()
                                .gap(px(10.))
                                .child(Icon::new(IconName::LifeBuoy).size(px(16.)).text_color(rgb(p.accent)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(div().text_xs().font_semibold().text_color(rgb(p.accent)).child(format!("Ticket {}", t.public_code)))
                                        .child(div().text_xs().child(format!("{} · {}", t.requester_name, t.description))),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.selected_ticket_id = Some(tid);
                                    this.page = Page::Support;
                                    this.show_notifications = false;
                                    cx.notify();
                                }))
                        })),
                )
            })
    }

    // ------------------------------------------------------------------
    // Informes
    // ------------------------------------------------------------------

    pub fn render_reports(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        if self.auth.is_none() {
            return div().p(px(28.)).child(self.auth_required_panel("Informes", p, cx));
        }
        if self.report_device.is_some() && self.live_running.is_none() && self.live_error.is_empty() {
            self.start_live(cx);
        }
        let tree = self.render_report_tree(cx);
        let detail = match self.report_device {
            Some(did) => self.render_device_report(did, cx).into_any_element(),
            None => self.render_org_overview(cx).into_any_element(),
        };
        div()
            .flex()
            .size_full()
            .child(tree)
            .child(div().id("report-detail").flex_1().min_w_0().h_full().overflow_y_scrollbar().child(div().w_full().p(px(24.)).child(detail)))
    }

    fn render_report_tree(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let active = self.active_by_device();
        let mut groups: Vec<(Uuid, String)> = self.groups.iter().map(|g| (g.id, g.name.clone())).collect();
        groups.sort_by_key(|g| g.1.to_lowercase());
        let known: std::collections::HashSet<Uuid> = groups.iter().map(|g| g.0).collect();
        groups.push((Uuid::nil(), "Sin grupo".into()));
        let selected = self.report_device;
        let mut list = div().flex().flex_col().gap(px(2.));
        for (gid, gname) in groups {
            let mut devs: Vec<_> = self
                .devices
                .iter()
                .filter(|d| match d.group_id {
                    Some(g) if known.contains(&g) => g == gid,
                    _ => gid.is_nil(),
                })
                .cloned()
                .collect();
            if devs.is_empty() {
                continue;
            }
            devs.sort_by_key(|d| d.hostname.to_lowercase());
            let collapsed = self.report_collapsed.contains(&gid);
            let g_alerts: usize = devs.iter().filter_map(|d| active.get(&d.id)).map(|a| a.0).sum();
            let g_crit = devs.iter().filter_map(|d| active.get(&d.id)).any(|a| a.1);
            list = list.child(
                div()
                    .id(SharedString::from(format!("rt-g-{gid}")))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(30.))
                    .px(px(6.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_color(rgb(p.muted))
                    .hover(|s| s.bg(rgb(p.raised)))
                    .child(Icon::new(if collapsed { IconName::ChevronRight } else { IconName::ChevronDown }).size(px(14.)))
                    .child(Icon::new(if collapsed { IconName::Folder } else { IconName::FolderOpen }).size(px(15.)))
                    .child(div().flex_1().min_w_0().truncate().text_xs().font_semibold().child(gname))
                    .when(g_alerts > 0, |d| d.child(dot(if g_crit { p.danger } else { p.warning })))
                    .child(div().text_xs().text_color(rgb(p.faint)).child(devs.len().to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.report_collapsed.remove(&gid) {
                            this.report_collapsed.insert(gid);
                        }
                        cx.notify();
                    })),
            );
            if collapsed {
                continue;
            }
            for d in devs {
                let did = d.id;
                let on = selected == Some(did);
                let online = d.status == "online";
                let al = active.get(&did).copied();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("rt-d-{did}")))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .h(px(32.))
                        .pl(px(26.))
                        .pr(px(6.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .when(on, |s| s.bg(rgb(p.active)))
                        .hover(move |s| if on { s } else { s.bg(rgb(p.raised)) })
                        .child(device_os_icon(&d.icon_kind, &d.os_name, &d.kind).size(px(15.)).text_color(rgb(if on { p.accent } else { p.muted })))
                        .child(div().flex_1().min_w_0().truncate().text_sm().text_color(rgb(if on { p.accent } else { p.text })).child(d.hostname.clone()))
                        .when_some(al, |s, (n, crit)| {
                            s.child(
                                div()
                                    .flex_none()
                                    .px(px(6.))
                                    .rounded_full()
                                    .bg(rgb(if crit { p.bad_soft } else { p.warn_soft }))
                                    .text_color(rgb(if crit { p.danger } else { p.warning }))
                                    .text_xs()
                                    .font_semibold()
                                    .child(n.to_string()),
                            )
                        })
                        .child(dot(if online { p.success } else { p.faint }))
                        .on_click(cx.listener(move |this, _, _, cx| this.select_report_device(Some(did), cx))),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(270.))
            .h_full()
            .border_r_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(14.))
                    .h(px(48.))
                    .child(Icon::new(IconName::FolderTree).size(px(16.)).text_color(rgb(p.muted)))
                    .child(div().flex_1().text_sm().font_semibold().child("Equipos"))
                    .child(icon_btn_sm("rt-overview", IconName::ChartNoAxesColumn, "Resumen de la organización", selected.is_none(), p).on_click(
                        cx.listener(|this, _, _, cx| this.select_report_device(None, cx)),
                    ))
                    .child(icon_btn_sm("rt-refresh", IconName::RefreshCw, "Actualizar", false, p).on_click(cx.listener(|this, _, _, cx| {
                        this.load_alert_feed(cx);
                        this.load_device_report(cx);
                        if this.report_device.is_none() {
                            this.load_audit(cx);
                        }
                    }))),
            )
            .child(div().id("rt-scroll").flex_1().min_h_0().px(px(8.)).pb(px(12.)).overflow_y_scrollbar().child(list))
    }

    fn render_org_overview(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let total = self.devices.len();
        let online = self.devices.iter().filter(|d| d.status == "online").count();
        let crit = self.alert_feed.iter().filter(|a| a.status != "resolved" && a.severity == "critical").count();
        let warn = self.alert_feed.iter().filter(|a| a.status != "resolved" && a.severity != "critical").count();
        let stat = |icon: IconName, label: &'static str, value: String, color: u32| {
            card(p)
                .flex_1()
                .min_w(px(150.))
                .flex()
                .items_center()
                .gap(px(12.))
                .p(px(16.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(38.))
                        .rounded(px(10.))
                        .bg(rgb(p.raised))
                        .text_color(rgb(color))
                        .child(Icon::new(icon).size(px(19.))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(22.)).font_semibold().font_family(MONO).child(value))
                        .child(div().text_xs().text_color(rgb(p.muted)).child(label)),
                )
        };
        // Equipos con más alertas en el último día.
        let mut by_dev: HashMap<Uuid, (String, usize, bool)> = HashMap::new();
        for a in self.alert_feed.iter().filter(|a| a.status != "resolved") {
            let e = by_dev.entry(a.device_id).or_insert((a.hostname.clone(), 0, false));
            e.1 += 1;
            e.2 |= a.severity == "critical";
        }
        let mut top: Vec<_> = by_dev.into_iter().collect();
        top.sort_by(|a, b| (b.1 .2, b.1 .1).cmp(&(a.1 .2, a.1 .1)));
        let mut top_panel = card(p).flex().flex_col().gap(px(6.)).p(px(16.)).child(section_head(IconName::TriangleAlert, "Equipos con alertas activas", p));
        if top.is_empty() {
            top_panel = top_panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .text_color(rgb(p.muted))
                    .child(Icon::new(IconName::BellCheck).size(px(16.)).text_color(rgb(p.success)))
                    .child("Ningún equipo con alertas en las últimas 24 h."),
            );
        }
        for (did, (host, n, c)) in top.into_iter().take(10) {
            top_panel = top_panel.child(
                div()
                    .id(SharedString::from(format!("ov-top-{did}")))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(32.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.raised)))
                    .child(Icon::new(IconName::Monitor).size(px(15.)).text_color(rgb(p.muted)))
                    .child(div().flex_1().text_sm().child(host))
                    .child(status_pill(n.to_string(), if c { p.danger } else { p.warning }, if c { p.bad_soft } else { p.warn_soft }))
                    .on_click(cx.listener(move |this, _, _, cx| this.select_report_device(Some(did), cx))),
            );
        }
        let mut aud = card(p).flex().flex_col().gap(px(4.)).p(px(16.)).child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().child(section_head(IconName::ScrollText, "Auditoría reciente", p)))
                .child(icon_btn_sm("export-csv", IconName::Download, "Descargar sesiones.csv", false, p).on_click(
                    cx.listener(|this, _, _, cx| this.export_sessions_csv(cx)),
                )),
        );
        if !self.report_status.is_empty() {
            aud = aud.child(div().text_xs().text_color(rgb(p.accent)).child(self.report_status.clone()));
        }
        for e in self.audit.iter().take(40) {
            aud = aud.child(
                div()
                    .flex()
                    .gap(px(10.))
                    .text_xs()
                    .child(div().flex_none().w(px(110.)).font_family(MONO).text_color(rgb(p.faint)).child(e.occurred_at.with_timezone(&Local).format("%d/%m %H:%M:%S").to_string()))
                    .child(div().flex_1().text_color(rgb(p.text)).child(e.action.clone()))
                    .child(div().text_color(rgb(if e.outcome == "success" { p.muted } else { p.danger })).child(e.resource_type.clone())),
            );
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(stat(IconName::Monitor, "Equipos", total.to_string(), p.accent))
                    .child(stat(IconName::Wifi, "En línea", online.to_string(), p.success))
                    .child(stat(IconName::OctagonAlert, "Críticas", crit.to_string(), p.danger))
                    .child(stat(IconName::TriangleAlert, "Advertencias", warn.to_string(), p.warning)),
            )
            .child(top_panel)
            .child(aud)
    }

    fn render_device_report(&mut self, did: Uuid, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let dev = self.devices.iter().find(|d| d.id == did).cloned();
        let report = self.report_data.clone().unwrap_or(Value::Null);
        let rd = report.get("device").cloned().unwrap_or(Value::Null);
        let host = dev.as_ref().map(|d| d.hostname.clone()).or_else(|| rd.get("hostname").and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
        let online = dev.as_ref().map(|d| d.status == "online").unwrap_or(false);
        let ignores = report.get("ignores").and_then(Value::as_array).cloned().unwrap_or_default();
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();

        let header = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(44.))
                    .rounded(px(12.))
                    .bg(rgb(p.raised))
                    .text_color(rgb(p.accent))
                    .child(match &dev {
                        Some(d) => device_os_icon(&d.icon_kind, &d.os_name, &d.kind).size(px(22.)),
                        None => Icon::new(IconName::Monitor).size(px(22.)),
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_size(px(18.)).font_semibold().child(host))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.))
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(div().font_family(MONO).child(group_id(&s(&rd, "public_code"))))
                            .child(s(&rd, "os_name"))
                            .when(!s(&rd, "agent_version").is_empty(), |d| d.child(format!("agente {}", s(&rd, "agent_version")))),
                    ),
            )
            .child(if online { status_pill("En línea", p.success, p.badge_ok_bg) } else { status_pill("Desconectado", p.badge_off_fg, p.badge_off_bg) })
            .when(!ignores.is_empty(), |d| {
                d.child(icon_btn("rp-clear-ign", IconName::BellRing, format!("Volver a avisar todo ({} ignoradas)", ignores.len()), false, p).on_click(
                    cx.listener(move |this, _, _, cx| this.clear_ignores(did, cx)),
                ))
            })
            .child(icon_btn("rp-refresh", IconName::RefreshCw, "Actualizar informe", false, p).on_click(cx.listener(|this, _, _, cx| {
                this.load_device_report(cx);
                this.live_error.clear();
                this.start_live(cx);
            })));

        let mut root = div().w_full().flex().flex_col().gap_4().child(header);
        if !self.report_status.is_empty() {
            root = root.child(div().text_xs().text_color(rgb(p.danger)).child(self.report_status.clone()));
        }
        root = root.child(self.render_live_panel(online, cx));
        root = root.child(self.render_24h_panel(&report));
        if self.report_loading && self.report_data.is_none() {
            return root.child(div().text_sm().text_color(rgb(p.muted)).child("Cargando informe…"));
        }

        // Pestañas de registros.
        let tab = self.report_tab;
        let alerts: Vec<FeedAlert> = report
            .get("alerts")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let n_act = report.get("sessions").and_then(Value::as_array).map_or(0, |a| a.len())
            + report.get("commands").and_then(Value::as_array).map_or(0, |a| a.len())
            + report.get("tasks").and_then(Value::as_array).map_or(0, |a| a.len());
        let tab_btn = |key: &'static str, icon: IconName, label: String, cx: &mut Context<Self>| {
            let on = tab == key;
            div()
                .id(SharedString::from(format!("rp-tab-{key}")))
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(32.))
                .px(px(12.))
                .rounded(px(8.))
                .cursor_pointer()
                .text_sm()
                .text_color(rgb(if on { p.accent } else { p.muted }))
                .when(on, |d| d.bg(rgb(p.active)))
                .hover(|s| s.text_color(rgb(p.text)))
                .child(Icon::new(icon).size(px(15.)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.report_tab = key;
                    cx.notify();
                }))
        };
        root = root.child(
            div()
                .flex()
                .gap(px(4.))
                .child(tab_btn("alerts", IconName::TriangleAlert, format!("Alertas · {}", alerts.len()), cx))
                .child(tab_btn("activity", IconName::Activity, format!("Actividad · {n_act}"), cx))
                .child(tab_btn("audit", IconName::ScrollText, "Auditoría".into(), cx))
                .when(!ignores.is_empty(), |d| d.child(tab_btn("ignored", IconName::BellOff, format!("Ignoradas · {}", ignores.len()), cx))),
        );

        let body = match tab {
            "activity" => self.render_activity(&report),
            "audit" => {
                let mut b = div().flex().flex_col().gap(px(4.));
                for e in report.get("audit").and_then(Value::as_array).cloned().unwrap_or_default() {
                    b = b.child(
                        div()
                            .flex()
                            .gap(px(10.))
                            .text_xs()
                            .child(div().flex_none().w(px(90.)).font_family(MONO).text_color(rgb(p.faint)).child(local(&s(&e, "occurred_at"))))
                            .child(div().flex_1().child(s(&e, "action")))
                            .child(div().text_color(rgb(if s(&e, "outcome") == "success" { p.muted } else { p.danger })).child(s(&e, "actor_type"))),
                    );
                }
                b
            }
            "ignored" => {
                let mut b = div().flex().flex_col().gap(px(6.));
                for i in &ignores {
                    let until = i.get("until_at").and_then(Value::as_str).map(local).unwrap_or_else(|| "siempre".into());
                    b = b.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .p(px(10.))
                            .rounded(px(10.))
                            .border_1()
                            .border_color(rgb(p.border))
                            .child(Icon::new(rule_icon(None, &s(i, "fingerprint"))).size(px(15.)).text_color(rgb(p.muted)))
                            .child(div().flex_1().text_xs().child(s(i, "summary")))
                            .child(tag(if until == "siempre" { until } else { format!("hasta {until}") }, p)),
                    );
                }
                b
            }
            _ => {
                let mut b = div().flex().flex_col().gap(px(6.));
                if alerts.is_empty() {
                    b = b.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .text_color(rgb(p.muted))
                            .child(Icon::new(IconName::BellCheck).size(px(16.)).text_color(rgb(p.success)))
                            .child("Sin alertas en los últimos 30 días."),
                    );
                }
                for a in &alerts {
                    b = b.child(self.alert_row(a, false, "rp", cx));
                }
                b
            }
        };
        root.child(body)
    }

    fn render_activity(&self, report: &Value) -> Div {
        let p = self.palette();
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let row = |icon: IconName, color: u32, when: String, text: String, extra: String| {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .py(px(6.))
                .border_b_1()
                .border_color(rgb(p.border))
                .child(Icon::new(icon).size(px(15.)).text_color(rgb(color)))
                .child(div().flex_none().w(px(90.)).font_family(MONO).text_xs().text_color(rgb(p.faint)).child(when))
                .child(div().flex_1().min_w_0().truncate().text_xs().child(text))
                .child(div().text_xs().text_color(rgb(p.muted)).child(extra))
        };
        let mut items: Vec<(String, Div)> = Vec::new();
        for x in report.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default() {
            let t = s(&x, "created_at");
            let tech = s(&x, "technician");
            items.push((t.clone(), row(IconName::MonitorSmartphone, p.accent, local(&t), format!("Sesión remota{}", if tech.is_empty() { String::new() } else { format!(" de {tech}") }), s(&x, "status"))));
        }
        for x in report.get("commands").and_then(Value::as_array).cloned().unwrap_or_default() {
            let t = s(&x, "created_at");
            let code = x.get("exit_code").and_then(Value::as_i64).unwrap_or(0);
            items.push((t.clone(), row(IconName::Terminal, if code == 0 { p.success } else { p.danger }, local(&t), s(&x, "command"), format!("{} · {code}", s(&x, "shell")))));
        }
        for x in report.get("tasks").and_then(Value::as_array).cloned().unwrap_or_default() {
            let t = s(&x, "created_at");
            let st = s(&x, "status");
            let ok = st == "success" || st == "ok" || st == "done";
            items.push((t.clone(), row(IconName::ListChecks, if ok { p.success } else { p.warning }, local(&t), s(&x, "name"), st)));
        }
        items.sort_by(|a, b| b.0.cmp(&a.0));
        let mut b = div().flex().flex_col();
        if items.is_empty() {
            b = b.child(div().text_sm().text_color(rgb(p.muted)).child("Sin sesiones, comandos ni tareas registradas."));
        }
        for (_, r) in items {
            b = b.child(r);
        }
        b
    }

    fn render_live_panel(&mut self, online: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let last = self.live.back().cloned();
        let hist = |f: &dyn Fn(&LiveSample) -> f32| -> Vec<f32> {
            let mut v: Vec<f32> = self.live.iter().map(f).collect();
            if v.len() == 1 {
                v.insert(0, v[0]);
            }
            v
        };
        let gauge = |icon: IconName, title: &'static str, val: Option<f32>, sub: String, series: Vec<f32>| {
            let col = val.map(|v| bar_color(p, v)).unwrap_or(p.faint);
            card(p)
                .flex_1()
                .min_w(px(170.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(14.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(Icon::new(icon).size(px(15.)))
                        .child(title),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .relative()
                                .size(px(78.))
                                .child(ring(val, col, p.raised, 78.))
                                .child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .font_family(MONO)
                                        .text_size(px(17.))
                                        .font_semibold()
                                        .child(val.map(|v| format!("{v:.0}%")).unwrap_or_else(|| "—".into())),
                                ),
                        )
                        .child(div().flex_1().min_w_0().text_xs().text_color(rgb(p.muted)).child(sub)),
                )
                .child(area_chart(series, col, 38.))
        };
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(section_head(IconName::Activity, "Salud en vivo", p))
            .child(div().flex_1())
            .when(self.live_error.is_empty() && last.is_some(), |d| {
                d.child(div().flex().items_center().gap(px(6.)).text_xs().text_color(rgb(p.success)).child(dot(p.success)).child("cada 1 s"))
            });
        if !online && last.is_none() {
            return card(p)
                .flex()
                .flex_col()
                .gap_3()
                .p(px(16.))
                .child(head)
                .child(div().flex().items_center().gap_2().text_sm().text_color(rgb(p.muted)).child(Icon::new(IconName::WifiOff).size(px(16.))).child("El equipo está desconectado: abajo tenés sus últimas 24 h."));
        }
        if !self.live_error.is_empty() {
            let err = self.live_error.clone();
            return card(p)
                .flex()
                .flex_col()
                .gap_3()
                .p(px(16.))
                .child(head)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_sm()
                        .text_color(rgb(p.warning))
                        .child(Icon::new(IconName::TriangleAlert).size(px(16.)))
                        .child(div().flex_1().child(err))
                        .child(icon_btn_sm("live-retry", IconName::RotateCcw, "Reintentar", false, p).on_click(cx.listener(|this, _, _, cx| {
                            this.live_error.clear();
                            this.live_running = None;
                            this.start_live(cx);
                            cx.notify();
                        }))),
                );
        }
        let l = last.clone().unwrap_or_default();
        let has = last.is_some();
        let fullest = l.disks.iter().max_by(|a, b| a.1.total_cmp(&b.1)).cloned();
        let gauges = div()
            .flex()
            .flex_wrap()
            .gap_3()
            .child(gauge(
                IconName::Cpu,
                "CPU",
                has.then_some(l.cpu),
                if l.cores > 0 { format!("{} núcleos", l.cores) } else { String::new() },
                hist(&|s| s.cpu),
            ))
            .child(gauge(
                IconName::MemoryStick,
                "RAM",
                has.then_some(l.ram),
                if l.ram_total_mb > 0. { format!("{:.1} de {:.1} GB", l.ram_used_mb / 1024., l.ram_total_mb / 1024.) } else { String::new() },
                hist(&|s| s.ram),
            ))
            .child(gauge(
                IconName::HardDrive,
                "Disco",
                has.then_some(l.disk),
                fullest.map(|d| format!("{} · {:.0} GB libres{}", d.0, d.2, l.disk_active.map(|a| format!(" · {a:.0}% activo")).unwrap_or_default())).unwrap_or_default(),
                hist(&|s| s.disk_active.unwrap_or(s.disk)),
            ))
            .child(gauge(
                IconName::Gpu,
                "GPU",
                l.gpu.filter(|_| has),
                if has && l.gpu.is_none() { "sin datos de GPU".into() } else { String::new() },
                hist(&|s| s.gpu.unwrap_or(0.)),
            ));
        let mut disks = div().flex().flex_col().gap(px(8.));
        for (m, used, free, total) in &l.disks {
            disks = disks.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().flex_none().w(px(70.)).text_xs().font_family(MONO).truncate().child(m.clone()))
                    .child(div().flex_1().child(meter(format!("{free:.0} GB libres de {total:.0} GB"), *used, p))),
            );
        }
        card(p)
            .flex()
            .flex_col()
            .gap_3()
            .p(px(16.))
            .child(head)
            .child(gauges)
            .when(has, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(18.))
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(div().flex().items_center().gap(px(6.)).child(Icon::new(IconName::ArrowDown).size(px(14.))).child(fmt_rate(l.rx)))
                        .child(div().flex().items_center().gap(px(6.)).child(Icon::new(IconName::ArrowUp).size(px(14.))).child(fmt_rate(l.tx)))
                        .child(div().flex().items_center().gap(px(6.)).child(Icon::new(IconName::Clock).size(px(14.))).child(format!("encendido hace {:.0} h", l.uptime_h))),
                )
                .when(l.disks.len() > 1, |d| d.child(disks))
            })
            .when(!has, |d| d.child(div().text_xs().text_color(rgb(p.muted)).child("Conectando con el equipo…")))
    }

    fn render_24h_panel(&self, report: &Value) -> Div {
        let p = self.palette();
        let series = report.get("series_24h").and_then(Value::as_array).cloned().unwrap_or_default();
        let st = report.get("stats_24h").cloned().unwrap_or(Value::Null);
        let col = |k: &str| -> Vec<f32> { series.iter().filter_map(|x| x.get(k).and_then(Value::as_f64)).map(|v| v as f32).collect() };
        let num = |k: &str| st.get(k).and_then(Value::as_f64);
        let fmt = |v: Option<f64>| v.map(|x| format!("{x:.0}%")).unwrap_or_else(|| "—".into());
        let chart = |icon: IconName, title: &'static str, vals: Vec<f32>, color: u32, info: String| {
            div()
                .flex_1()
                .min_w(px(200.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(12.))
                .rounded(px(10.))
                .bg(rgb(p.canvas))
                .border_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
                        .child(Icon::new(icon).size(px(14.)).text_color(rgb(p.muted)))
                        .child(div().flex_1().text_color(rgb(p.muted)).child(title))
                        .child(div().font_family(MONO).text_color(rgb(p.text)).child(info)),
                )
                .child(if vals.len() >= 2 {
                    area_chart(vals, color, 56.).into_any_element()
                } else {
                    div().h(px(56.)).flex().items_center().justify_center().text_xs().text_color(rgb(p.faint)).child("juntando muestras…").into_any_element()
                })
        };
        let disk_used: Vec<f32> = col("disk").into_iter().map(|v| 100. - v).collect();
        let samples = st.get("samples").and_then(Value::as_i64).unwrap_or(0);
        card(p)
            .flex()
            .flex_col()
            .gap_3()
            .p(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(div().flex_1().child(section_head(IconName::ChartSpline, "Últimas 24 h", p)))
                    .child(div().text_xs().text_color(rgb(p.faint)).child(format!("{samples} muestras de 1 min"))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(chart(IconName::Cpu, "CPU", col("cpu"), p.accent, format!("media {} · máx {}", fmt(num("cpu_avg")), fmt(num("cpu_max")))))
                    .child(chart(IconName::MemoryStick, "RAM", col("ram"), 0x8B5CF6, format!("media {} · máx {}", fmt(num("ram_avg")), fmt(num("ram_max")))))
                    .child(chart(IconName::HardDrive, "Disco usado", disk_used, p.warning, format!("libre mín {}", fmt(num("disk_min_free")))))
                    .child(chart(IconName::Gpu, "GPU", col("gpu"), p.success, format!("media {} · máx {}", fmt(num("gpu_avg")), fmt(num("gpu_max"))))),
            )
    }
}

/// Lista de LiveSample vacía para inicializar el estado.
pub fn new_live() -> VecDeque<LiveSample> {
    VecDeque::with_capacity(LIVE_WINDOW + 1)
}

impl Client {
    /// Datos de ejemplo para las páginas de demostración.
    pub fn demo_reports(&mut self, page: &str, cx: &mut Context<Self>) {
        let devs: Vec<(Uuid, String)> = self.devices.iter().map(|d| (d.id, d.hostname.clone())).collect();
        if devs.len() < 3 {
            return;
        }
        let now = Utc::now();
        let mk = |i: usize, rule: &str, fp: &str, sev: &str, status: &str, summary: &str, mins: i64| {
            serde_json::json!({
                "id": Uuid::new_v4(), "device_id": devs[i].0, "hostname": devs[i].1, "fingerprint": fp, "rule": rule,
                "severity": sev, "status": status, "summary": summary, "occurrence_count": 3,
                "last_seen_at": now - chrono::Duration::minutes(mins),
            })
        };
        let feed = serde_json::json!([
            mk(1, "crash", "crash", "critical", "open", "Pantallazo azul (BSOD) 0x0000009f en las últimas 24 h (1 en total)", 12),
            mk(1, "smart", "smart:Disco 0", "critical", "open", "SMART: Disco 0 (Samsung SSD 870) anuncia una falla, hacé copia y reemplazalo", 30),
            mk(2, "disk_trend", "disk_trend:C:", "warning", "open", "Disco C: se llena rápido: 6.2 GB/día, lleno en ~3.4 días", 45),
            mk(2, "cpu_sustained", "cpu_sustained", "warning", "acknowledged", "Uso de CPU alto sostenido: media 91% en 15 min (umbral 85%)", 80),
            mk(0, "ram_sustained", "ram_sustained", "critical", "open", "Uso de RAM alto sostenido: media 97% en 15 min (umbral 95%)", 5),
            mk(0, "hardware_errors", "hardware_errors", "warning", "resolved", "2 errores de hardware en 24 h (WHEA/MCE)", 300),
        ]);
        self.alert_feed = serde_json::from_value(feed.clone()).unwrap_or_default();
        if page == "notif" {
            self.show_notifications = true;
            if let Some(a) = self.alert_feed.get(2) {
                self.alert_ignore_menu = Some(a.id);
            }
            cx.notify();
            return;
        }
        self.page = Page::Reports;
        if page == "reports-org" {
            cx.notify();
            return;
        }
        let did = devs[1].0;
        self.report_device = Some(did);
        self.live_running = Some(did);
        let series: Vec<Value> = (0..144)
            .map(|i| {
                let x = i as f64;
                serde_json::json!({
                    "t": now - chrono::Duration::minutes(10 * (144 - i)),
                    "cpu": 25.0 + 20.0 * (x / 9.0).sin().abs() + if (90..100).contains(&i) { 50.0 } else { 0.0 },
                    "ram": 55.0 + x / 10.0,
                    "gpu": 5.0 + 30.0 * (x / 20.0).sin().max(0.0),
                    "disk": 40.0 - x / 8.0,
                })
            })
            .collect();
        let alerts: Vec<Value> = feed.as_array().unwrap().iter().filter(|a| a["device_id"] == serde_json::json!(did)).cloned().collect();
        self.report_data = Some(serde_json::json!({
            "device": { "public_code": "510007919", "os_name": "Windows 11 Pro", "agent_version": "0.2.6" },
            "stats_24h": { "samples": 1440, "cpu_avg": 34.0, "cpu_max": 98.0, "ram_avg": 61.0, "ram_max": 69.0, "gpu_avg": 14.0, "gpu_max": 35.0, "disk_min_free": 22.0 },
            "series_24h": series,
            "alerts": alerts,
            "ignores": [{ "fingerprint": "pending_reboot", "summary": "Reinicio pendiente por actualizaciones, encendido hace 9 días", "until_at": now + chrono::Duration::days(6) }],
            "sessions": [{ "status": "ended", "technician": "Juan", "created_at": now - chrono::Duration::hours(3) }],
            "commands": [{ "shell": "powershell", "command": "Get-PhysicalDisk | Get-StorageReliabilityCounter", "exit_code": 0, "created_at": now - chrono::Duration::hours(2) }],
            "tasks": [{ "name": "Limpiar temporales", "status": "success", "created_at": now - chrono::Duration::hours(5) }],
            "audit": [{ "action": "rmm.alert_opened", "outcome": "success", "actor_type": "system", "occurred_at": now - chrono::Duration::minutes(12) }],
        }));
        if page == "reports-activity" {
            self.report_tab = "activity";
        }
        cx.spawn(async move |this, cx| loop {
            let v = cx.background_executor().spawn(async { agentdesk_rmm::collect_live() }).await;
            let keep = this
                .update(cx, |this, cx| {
                    this.live.push_back(LiveSample::from_json(&v));
                    while this.live.len() > LIVE_WINDOW {
                        this.live.pop_front();
                    }
                    cx.notify();
                    this.page == Page::Reports
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
            cx.background_executor().timer(Duration::from_millis(1000)).await;
        })
        .detach();
        cx.notify();
    }
}
