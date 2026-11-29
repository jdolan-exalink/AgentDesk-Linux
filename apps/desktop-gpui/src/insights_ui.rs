//! Ajustes › AgentDesk AI › Información de sesión: métricas del período,
//! tipos de problema, equipos más atendidos, resumen con IA y revisión de
//! salud de un grupo (la IA lee los logs de todos sus equipos).

use crate::ai_config::{drop_btn, drop_item, drop_list};
use crate::ui::*;
use crate::Client;
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

impl Client {
    pub fn load_ai_insights(&mut self, cx: &mut Context<Self>) {
        let Some(auth) = &self.auth else { return };
        let base = self.base_url(cx);
        let tok = auth.token.clone();
        let days = self.ai_insights_days;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    reqwest::blocking::Client::builder()
                        .timeout(Duration::from_secs(20))
                        .build()
                        .ok()?
                        .get(format!("{base}/api/v1/ai/insights?days={days}"))
                        .bearer_auth(tok)
                        .send()
                        .ok()?
                        .json::<Value>()
                        .ok()
                })
                .await;
            this.update(cx, |this, cx| {
                this.ai_insights = res;
                cx.notify();
            })
            .ok();
        })
        .detach();
        self.load_ai_usage(cx);
    }

    fn post_ai(&mut self, path: &'static str, body: Value, target: &'static str, cx: &mut Context<Self>) {
        let Some(auth) = &self.auth else { return };
        let base = self.base_url(cx);
        let tok = auth.token.clone();
        match target {
            "summary" => {
                self.ai_insights_busy = true;
                self.ai_insights_summary = "La IA está leyendo el período…".into();
            }
            _ => {
                self.health_busy = true;
                self.health_report = "Juntando los logs de los equipos y analizándolos (puede tardar un minuto)…".into();
            }
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let r = reqwest::blocking::Client::builder()
                        .timeout(Duration::from_secs(240))
                        .build()
                        .map_err(|e| e.to_string())?
                        .post(format!("{base}{path}"))
                        .bearer_auth(tok)
                        .json(&body)
                        .send()
                        .map_err(|e| e.to_string())?;
                    if !r.status().is_success() {
                        return Err(r.text().unwrap_or_default());
                    }
                    r.json::<Value>().map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |this, cx| {
                match target {
                    "summary" => {
                        this.ai_insights_busy = false;
                        this.ai_insights_summary = match res {
                            Ok(v) => v.get("summary").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                            Err(e) => format!("No se pudo resumir: {e}"),
                        };
                    }
                    _ => {
                        this.health_busy = false;
                        this.health_report = match res {
                            Ok(v) => {
                                let mut t = v.get("report").and_then(|s| s.as_str()).unwrap_or("").to_string();
                                let off: Vec<String> = v
                                    .get("offline")
                                    .and_then(|a| a.as_array())
                                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                                    .unwrap_or_default();
                                if !off.is_empty() {
                                    t.push_str(&format!("\n\nSin revisar (desconectados): {}", off.join(", ")));
                                }
                                t
                            }
                            Err(e) => format!("No se pudo revisar: {e}"),
                        };
                    }
                }
                this.load_ai_usage(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn render_ai_insights(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let data = self.ai_insights.clone().unwrap_or(Value::Null);
        let num = |k: &str| data.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
        let days = self.ai_insights_days;

        let period = seg(p).children([(7i64, "7 días"), (30, "30 días"), (90, "90 días")].into_iter().map(|(d, l)| {
            let on = d == days;
            div()
                .id(SharedString::from(format!("ins-d-{d}")))
                .px(px(10.))
                .h(px(28.))
                .flex()
                .items_center()
                .rounded(px(8.))
                .cursor_pointer()
                .text_xs()
                .font_medium()
                .text_color(rgb(if on { p.text } else { p.muted }))
                .when(on, |x| x.bg(rgb(p.canvas)).shadow_sm())
                .child(l)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ai_insights_days = d;
                    this.load_ai_insights(cx);
                }))
        }));

        let tile = |icon: IconName, label: &'static str, value: String| {
            card(p)
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_3()
                .px(px(16.))
                .py(px(14.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(36.))
                        .rounded(px(10.))
                        .bg(rgb(p.active))
                        .text_color(rgb(p.accent))
                        .child(Icon::new(icon).size(px(18.))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(div().text_xl().font_semibold().child(value))
                        .child(div().text_xs().text_color(rgb(p.muted)).truncate().child(label)),
                )
        };
        let tiles = div()
            .flex()
            .gap_3()
            .child(tile(IconName::MonitorPlay, "Sesiones", format!("{:.0}", num("sessions"))))
            .child(tile(IconName::Clock, "Minutos", format!("{:.0}", num("session_minutes"))))
            .child(tile(IconName::Monitor, "Equipos", format!("{:.0}", num("devices_attended"))))
            .child(tile(IconName::Sparkles, "Consultas IA", format!("{:.0}", num("ai_queries"))))
            .child(tile(
                IconName::FileCode,
                "Scripts ok/error",
                format!("{:.0} / {:.0}", num("script_ok"), num("script_failed")),
            ));

        let empty = |text: &'static str| {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .py(px(22.))
                .child(Icon::new(IconName::ChartNoAxesColumn).size(px(26.)).text_color(rgb(p.faint)))
                .child(div().text_xs().text_color(rgb(p.muted)).child(text))
        };
        let problems: Vec<(String, f64)> = data
            .get("problem_types")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .map(|x| {
                        (
                            x.get("category").and_then(|c| c.as_str()).unwrap_or("").to_string(),
                            x.get("count").and_then(|c| c.as_f64()).unwrap_or(0.0),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let maxp = problems.iter().map(|x| x.1).fold(1.0, f64::max);
        let mut prob_card = card(p)
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .p(px(16.))
            .child(div().text_sm().font_semibold().child("Principales tipos de problemas"))
            .child(div().text_xs().text_color(rgb(p.muted)).child("Según tickets y consultas a la IA del período."));
        if problems.is_empty() {
            prob_card = prob_card.child(empty("Aún no hay datos."));
        }
        for (cat, n) in problems {
            prob_card = prob_card.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child(div().w(px(140.)).flex_none().truncate().child(cat))
                    .child(
                        div()
                            .flex_1()
                            .h(px(8.))
                            .rounded_full()
                            .bg(rgb(p.raised))
                            .overflow_hidden()
                            .child(div().h_full().w(relative((n / maxp) as f32)).rounded_full().bg(rgb(p.accent))),
                    )
                    .child(div().w(px(28.)).text_right().font_family(MONO).text_color(rgb(p.muted)).child(format!("{n:.0}"))),
            );
        }
        let mut dev_card = card(p)
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .p(px(16.))
            .child(div().text_sm().font_semibold().child("Equipos más atendidos"))
            .child(div().text_xs().text_color(rgb(p.muted)).child("Sesiones remotas y tiempo de soporte."));
        let devs = data.get("top_devices").and_then(|a| a.as_array()).cloned().unwrap_or_default();
        if devs.is_empty() {
            dev_card = dev_card.child(empty("Aún no hay sesiones en el período."));
        }
        for d in devs {
            let host = d.get("hostname").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let os = d.get("os_name").and_then(|x| x.as_str()).unwrap_or("").to_string();
            dev_card = dev_card.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(30.))
                    .child(crate::os_icons::device_os_icon("", &os, d.get("kind").and_then(|x| x.as_str()).unwrap_or("desktop")).size(px(15.)).text_color(rgb(p.muted)))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(host))
                    .child(div().text_xs().text_color(rgb(p.muted)).child(format!(
                        "{} sesiones · {} min",
                        d.get("sessions").and_then(|x| x.as_i64()).unwrap_or(0),
                        d.get("minutes").and_then(|x| x.as_f64()).unwrap_or(0.0)
                    ))),
            );
        }

        // Resumen con IA
        let summary = card(p)
            .flex()
            .flex_col()
            .gap_2()
            .p(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(IconName::Sparkles).size(px(16.)).text_color(rgb(p.accent)))
                    .child(div().flex_1().text_sm().font_semibold().child("Resumen del período con IA"))
                    .child(
                        ghost_btn(
                            "ins-sum",
                            Some(IconName::WandSparkles),
                            if self.ai_insights_busy { "Resumiendo…" } else { "Resumir" },
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.ai_insights_busy {
                                let d = this.ai_insights_days;
                                this.post_ai("/api/v1/ai/insights/summary", serde_json::json!({ "days": d }), "summary", cx);
                            }
                        })),
                    ),
            )
            .child(div().text_sm().text_color(rgb(if self.ai_insights_summary.is_empty() { p.muted } else { p.text })).child(
                if self.ai_insights_summary.is_empty() {
                    "La IA lee las métricas del período y te dice qué conviene atacar primero.".to_string()
                } else {
                    self.ai_insights_summary.clone()
                },
            ));

        // Revisión de salud
        let group_label = self
            .health_group
            .and_then(|g| self.groups.iter().find(|x| x.id == g))
            .map(|g| g.name.clone())
            .unwrap_or_else(|| "Elegí un grupo".into());
        let group_list = self.health_drop.then(|| {
            let mut l = drop_list("hc-groups", 200., p);
            for g in self.groups.clone() {
                let gid: Uuid = g.id;
                l = l.child(
                    drop_item(SharedString::from(format!("hc-g-{gid}")), g.name.clone(), self.health_group == Some(gid), p)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.health_group = Some(gid);
                            this.health_drop = false;
                            cx.notify();
                        })),
                );
            }
            l
        });
        let health = card(p)
            .flex()
            .flex_col()
            .gap_2()
            .p(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(IconName::Stethoscope).size(px(16.)).text_color(rgb(p.accent)))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(div().text_sm().font_semibold().child("Revisión de salud con IA"))
                            .child(div().text_xs().text_color(rgb(p.muted)).child(
                                "Lee los logs de todos los equipos en línea del grupo y te dice cuáles tienen problemas y cómo arreglarlos.",
                            )),
                    )
                    .child(
                        drop_btn("hc-group", IconName::Folder, group_label, self.health_drop, p)
                            .w(px(200.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.health_drop = !this.health_drop;
                                cx.notify();
                            })),
                    )
                    .child(
                        primary_btn("hc-go", Some(IconName::ScanSearch), if self.health_busy { "Revisando…" } else { "Revisar" }, p)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.health_busy {
                                    return;
                                }
                                match this.health_group {
                                    Some(g) => this.post_ai("/api/v1/ai/health-check", serde_json::json!({ "group_id": g }), "health", cx),
                                    None => {
                                        this.health_report = "Elegí primero el grupo a revisar.".into();
                                        cx.notify();
                                    }
                                }
                            })),
                    ),
            )
            .when_some(group_list, |d, l| d.child(l))
            .when(!self.health_report.is_empty(), |d| {
                d.child(
                    div()
                        .p(px(12.))
                        .rounded(px(10.))
                        .bg(rgb(p.raised))
                        .text_sm()
                        .child(self.health_report.clone()),
                )
            });

        // Consultas recientes
        let mut recent = card(p)
            .flex()
            .flex_col()
            .gap_1()
            .p(px(16.))
            .child(div().text_sm().font_semibold().child("Consultas recientes a la IA"));
        let rec = data.get("recent_ai").and_then(|a| a.as_array()).cloned().unwrap_or_default();
        if rec.is_empty() {
            recent = recent.child(empty("Iniciá una consulta para ver acá la información clave."));
        }
        for r in rec {
            recent = recent.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(30.))
                    .text_xs()
                    .child(tag(r.get("category").and_then(|x| x.as_str()).unwrap_or("").to_string(), p))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(r.get("prompt").and_then(|x| x.as_str()).unwrap_or("").to_string()),
                    )
                    .child(
                        div()
                            .text_color(rgb(p.muted))
                            .child(r.get("hostname").and_then(|x| x.as_str()).unwrap_or("General").to_string()),
                    ),
            );
        }

        let usage = self.render_ai_usage_row(p);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().text_base().font_semibold().child("Información de sesión"))
                    .when_some(usage, |d, u| d.child(div().w(px(320.)).child(u)))
                    .child(div().flex_1())
                    .child(period),
            )
            .child(tiles)
            .child(div().flex().gap_3().child(prob_card).child(dev_card))
            .child(summary)
            .child(health)
            .child(recent)
    }
}
