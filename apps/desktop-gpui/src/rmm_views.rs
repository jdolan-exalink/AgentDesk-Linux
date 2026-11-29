//! Vistas del panel de equipo para los diagnósticos RMM (Rendimiento, Software, Servicios)
//! y la terminal remota en ventana emergente. Antes se mostraba el JSON crudo.

use crate::theme::Palette;
use crate::ui::*;
use crate::Client;
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::input::Input;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::Value;
use uuid::Uuid;

/// Una línea de la terminal emergente: comando y su resultado.
#[derive(Clone)]
pub struct TermEntry {
    pub shell: String,
    pub cmd: String,
    pub out: String,
    pub exit: Option<i32>,
    pub ms: i64,
}

/// Filtro de la lista de servicios.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum SvcFilter {
    #[default]
    All,
    Running,
    Stopped,
    Issues,
}

/// `data` de la respuesta del agente (`{ok, data, error}`) o el valor tal cual.
fn payload(v: &Value) -> &Value {
    v.get("data").filter(|d| !d.is_null()).unwrap_or(v)
}

/// PowerShell serializa un arreglo de un elemento como objeto suelto: aceptar ambos.
fn list(v: Option<&Value>) -> Vec<Value> {
    match v {
        Some(Value::Array(a)) => a.clone(),
        Some(o @ Value::Object(_)) => vec![o.clone()],
        _ => vec![],
    }
}

fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(x)) => x.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|t| t.parse().ok())))
}

/// Error del agente o del servidor, si lo hay.
fn diag_error(v: &Value) -> Option<String> {
    if v.get("ok").and_then(|o| o.as_bool()) == Some(false) {
        return Some(s(v, "error")).filter(|e| !e.is_empty()).or(Some("El equipo no pudo completar la consulta.".into()));
    }
    let d = payload(v);
    Some(s(d, "error")).filter(|e| !e.is_empty())
}

fn empty_state(icon: IconName, text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .py(px(28.))
        .text_xs()
        .text_color(rgb(p.muted))
        .child(Icon::new(icon).size(px(26.)).text_color(rgb(p.faint)))
        .child(div().text_center().child(text.into()))
}

fn stat_tile(icon: IconName, value: String, label: &'static str, color: u32, p: Palette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.))
        .p(px(10.))
        .rounded(px(10.))
        .border_1()
        .border_color(rgb(p.border))
        .bg(rgb(p.raised))
        .child(Icon::new(icon).size(px(15.)).text_color(rgb(color)))
        .child(div().text_base().font_semibold().font_family(MONO).child(value))
        .child(div().text_xs().text_color(rgb(p.muted)).child(label))
}

fn fmt_mb(mb: f64) -> String {
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.0} MB")
    }
}

/// Rendimiento: CPU, RAM, disco y los procesos que más memoria usan.
pub fn render_metrics(v: &Value, p: Palette) -> Div {
    if let Some(e) = diag_error(v) {
        return empty_state(IconName::TriangleAlert, e, p);
    }
    let d = payload(v);
    let d = d.get("metrics").unwrap_or(d);
    let cpu = f(d, "cpu_load_pct").unwrap_or(0.0);
    let total = f(d, "ram_total_mb").unwrap_or(0.0);
    let used = f(d, "ram_used_mb").unwrap_or(0.0);
    let ram_pct = if total > 0.0 { used / total * 100.0 } else { 0.0 };
    let disk_free = f(d, "c_drive_free_pct").or_else(|| f(d, "root_free_pct"));
    let procs = f(d, "process_count").unwrap_or(0.0);
    let top = list(d.get("top_processes"));
    let max_ram = top.iter().filter_map(|t| f(t, "ram_mb")).fold(1.0f64, f64::max);

    let mut col = div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(
            div()
                .flex()
                .gap(px(8.))
                .child(stat_tile(IconName::Cpu, format!("{cpu:.0}%"), "CPU", crate::theme::bar_color(p, cpu as f32), p))
                .child(stat_tile(
                    IconName::MemoryStick,
                    format!("{ram_pct:.0}%"),
                    "RAM",
                    crate::theme::bar_color(p, ram_pct as f32),
                    p,
                ))
                .child(stat_tile(
                    IconName::HardDrive,
                    disk_free.map(|x| format!("{:.0}%", 100.0 - x)).unwrap_or_else(|| "—".into()),
                    "Disco",
                    crate::theme::bar_color(p, disk_free.map(|x| 100.0 - x).unwrap_or(0.0) as f32),
                    p,
                )),
        )
        .child(meter(format!("Memoria · {} de {}", fmt_mb(used), fmt_mb(total)), ram_pct as f32, p))
        .when_some(disk_free, |c, free| c.child(meter(format!("Disco del sistema · {free:.0}% libre"), (100.0 - free) as f32, p)));

    if !top.is_empty() {
        let mut rows = div().flex().flex_col().gap(px(8.));
        for t in &top {
            let mb = f(t, "ram_mb").unwrap_or(0.0);
            rows = rows.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .child(div().flex_1().min_w_0().truncate().child(s(t, "name")))
                            .child(div().font_family(MONO).text_color(rgb(p.faint)).child(format!("PID {}", s(t, "pid"))))
                            .child(div().w(px(62.)).flex_none().text_right().font_family(MONO).text_color(rgb(p.muted)).child(fmt_mb(mb))),
                    )
                    .child(
                        div()
                            .h(px(4.))
                            .w_full()
                            .rounded_full()
                            .bg(rgb(p.raised))
                            .child(div().h_full().rounded_full().bg(rgb(p.accent)).w(relative((mb / max_ram) as f32))),
                    ),
            );
        }
        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(label_row(IconName::ListOrdered, "Procesos que más memoria usan", p))
                        .child(tag(format!("{procs:.0} procesos"), p)),
                )
                .child(rows),
        );
    }
    col
}

/// Software instalado, con buscador.
pub fn render_software(v: &Value, filter: &str, p: Palette) -> Div {
    if let Some(e) = diag_error(v) {
        return empty_state(IconName::TriangleAlert, e, p);
    }
    let d = payload(v);
    let Some(items) = d.get("software").map(|x| list(Some(x))) else {
        return empty_state(
            IconName::Package,
            "Este equipo tiene un agente anterior: actualizalo para ver el software instalado.",
            p,
        );
    };
    let q = filter.trim().to_lowercase();
    let shown: Vec<&Value> = items
        .iter()
        .filter(|it| q.is_empty() || s(it, "name").to_lowercase().contains(&q) || s(it, "publisher").to_lowercase().contains(&q))
        .collect();
    let mut rows = div().flex().flex_col();
    for it in shown.iter().take(250) {
        let name = s(it, "name");
        let initial = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
        let version = s(it, "version");
        let publisher = s(it, "publisher");
        let size = f(it, "size_mb").filter(|x| *x > 0.0);
        rows = rows.child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .py(px(7.))
                .border_b_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .flex_none()
                        .size(px(28.))
                        .rounded(px(7.))
                        .bg(rgb(p.active))
                        .text_color(rgb(p.accent))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_semibold()
                        .child(initial),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().text_xs().font_medium().truncate().child(name))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(p.faint))
                                .truncate()
                                .child(if publisher.is_empty() { "—".to_string() } else { publisher }),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .items_end()
                        .child(div().text_xs().font_family(MONO).text_color(rgb(p.muted)).child(version))
                        .when_some(size, |d, mb| d.child(div().text_xs().text_color(rgb(p.faint)).child(fmt_mb(mb)))),
                ),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .text_xs()
                .text_color(rgb(p.muted))
                .child(if q.is_empty() {
                    format!("{} programas instalados", items.len())
                } else {
                    format!("{} de {} programas", shown.len(), items.len())
                }),
        )
        .child(if shown.is_empty() { empty_state(IconName::Search, "Sin coincidencias.", p) } else { rows })
}

fn svc_running(st: &str) -> bool {
    matches!(st.to_ascii_lowercase().as_str(), "running" | "active")
}

/// Servicios: resumen, filtro por estado y lista.
pub fn render_services(v: &Value, filter: &str, sf: SvcFilter, p: Palette) -> (Div, Vec<(SvcFilter, usize)>) {
    if let Some(e) = diag_error(v) {
        return (empty_state(IconName::TriangleAlert, e, p), vec![]);
    }
    let d = payload(v);
    let d = d.get("services").filter(|x| x.is_object()).unwrap_or(d);
    // Agente nuevo: `services` (todos). Agente anterior: servicios clave + automáticos detenidos.
    let mut items: Vec<(String, String, String, String)> = list(d.get("services"))
        .iter()
        .map(|x| (s(x, "display"), s(x, "name"), s(x, "status"), s(x, "start")))
        .collect();
    if items.is_empty() {
        for x in list(d.get("key_services")) {
            items.push((s(&x, "display"), s(&x, "name"), s(&x, "status"), s(&x, "start")));
        }
        for x in list(d.get("stopped_auto_services")) {
            if !items.iter().any(|i| i.1 == s(&x, "name")) {
                items.push((s(&x, "display"), s(&x, "name"), s(&x, "state"), "Auto".into()));
            }
        }
    }
    let is_issue = |st: &str, start: &str| {
        !svc_running(st) && (start.eq_ignore_ascii_case("auto") || st.eq_ignore_ascii_case("failed"))
    };
    let running = items.iter().filter(|i| svc_running(&i.2)).count();
    let issues = items.iter().filter(|i| is_issue(&i.2, &i.3)).count();
    let counts = vec![
        (SvcFilter::All, items.len()),
        (SvcFilter::Running, running),
        (SvcFilter::Stopped, items.len() - running),
        (SvcFilter::Issues, issues),
    ];
    let q = filter.trim().to_lowercase();
    let shown: Vec<_> = items
        .iter()
        .filter(|i| match sf {
            SvcFilter::All => true,
            SvcFilter::Running => svc_running(&i.2),
            SvcFilter::Stopped => !svc_running(&i.2),
            SvcFilter::Issues => is_issue(&i.2, &i.3),
        })
        .filter(|i| q.is_empty() || i.0.to_lowercase().contains(&q) || i.1.to_lowercase().contains(&q))
        .collect();
    if items.is_empty() {
        return (empty_state(IconName::Cog, "El equipo no informó servicios.", p), counts);
    }
    let mut rows = div().flex().flex_col();
    for (display, name, st, start) in shown.iter().take(300) {
        let run = svc_running(st);
        let issue = is_issue(st, start);
        let color = if run { p.success } else if issue { p.danger } else { p.faint };
        let start_label = match start.to_ascii_lowercase().as_str() {
            "auto" | "automatic" => "Automático",
            "manual" => "Manual",
            "disabled" => "Deshabilitado",
            "" => "",
            _ => start.as_str(),
        };
        rows = rows.child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .py(px(7.))
                .border_b_1()
                .border_color(rgb(p.border))
                .child(dot(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().text_xs().font_medium().truncate().child(if display.is_empty() { name.clone() } else { display.clone() }))
                        .child(div().text_xs().font_family(MONO).text_color(rgb(p.faint)).truncate().child(name.clone())),
                )
                .when(!start_label.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_none()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(6.))
                            .text_xs()
                            .bg(rgb(if issue { p.bad_soft } else { p.raised }))
                            .text_color(rgb(if issue { p.danger } else { p.muted }))
                            .child(start_label.to_string()),
                    )
                }),
        );
    }
    let body = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .when(issues > 0 && sf != SvcFilter::Issues, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p(px(8.))
                    .rounded(px(8.))
                    .bg(rgb(p.bad_soft))
                    .text_xs()
                    .text_color(rgb(p.danger))
                    .child(Icon::new(IconName::TriangleAlert).size(px(14.)))
                    .child(format!("{issues} servicio(s) automáticos detenidos")),
            )
        })
        .child(if shown.is_empty() { empty_state(IconName::Search, "Sin coincidencias.", p) } else { rows });
    (body, counts)
}

impl Client {
    pub fn open_terminal_popup(&mut self, did: Uuid, cx: &mut Context<Self>) {
        if let Some(idx) = self.devices.iter().position(|x| x.id == did) {
            self.rmm_device_idx = idx;
            let d = &self.devices[idx];
            let linux = crate::is_linux_os(&d.os_name, &d.kind);
            if linux {
                self.rmm_shell = "bash".into();
            } else if self.rmm_shell == "bash" {
                self.rmm_shell = "powershell".into();
            }
        }
        self.term_device = Some(did);
        self.term_open = true;
        self.term_focus_pending = true;
        cx.notify();
    }

    pub fn render_terminal_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.term_open {
            return None;
        }
        let p = self.palette();
        let did = self.term_device?;
        let dev = self.devices.iter().find(|d| d.id == did).cloned()?;
        let label = self
            .agenda
            .iter()
            .find(|a| a.device_id == Some(did))
            .map(|a| a.alias.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dev.hostname.clone());
        let linux = self.rmm_shell == "bash";
        let prompt = match self.rmm_shell.as_str() {
            "cmd" => format!("{}>", dev.hostname),
            "bash" => format!("{}$", dev.hostname.to_lowercase()),
            _ => "PS>".to_string(),
        };
        let (bg, fg, dim) = (0x0B0E14u32, 0xD4D8E0u32, 0x6B7385u32);
        // Lista para escribir apenas se abre.
        if std::mem::take(&mut self.term_focus_pending) {
            self.rmm_command_in.update(cx, |st, cx| st.focus(window, cx));
        }

        let mut log = div().flex().flex_col().gap(px(12.));
        if self.term_log.is_empty() {
            log = log.child(
                div().text_color(rgb(dim)).child(format!(
                    "Terminal remota de {label}. Los comandos quedan auditados. Escribí un comando y presioná Enter."
                )),
            );
        }
        for e in &self.term_log {
            log = log.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_color(rgb(p.accent)).child(match e.shell.as_str() {
                                "cmd" => ">",
                                "bash" => "$",
                                _ => "PS>",
                            }))
                            .child(div().flex_1().min_w_0().text_color(rgb(0xFFFFFF)).child(e.cmd.clone()))
                            .child(match e.exit {
                                None => div().text_color(rgb(dim)).child("ejecutando…"),
                                Some(code) => div()
                                    .text_color(rgb(if code == 0 { p.success } else { p.danger }))
                                    .child(format!("{} · {} ms", if code == 0 { "✓".to_string() } else { format!("exit {code}") }, e.ms)),
                            }),
                    )
                    .when(!e.out.is_empty(), |d| d.child(div().text_color(rgb(fg)).whitespace_normal().child(e.out.clone()))),
            );
        }

        let shell_btn = |id: &'static str, key: &'static str, icon: IconName, title: &'static str, cur: &str| {
            seg_btn(id, icon, title, cur == key, p)
        };
        let cur = self.rmm_shell.clone();
        Some(
            div()
                .id("term-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x0000009A))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.term_open = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("term-window")
                        .w(relative(0.78))
                        .max_w(px(1100.))
                        .h(relative(0.74))
                        .flex()
                        .flex_col()
                        .rounded(px(14.))
                        .overflow_hidden()
                        .border_1()
                        .border_color(rgb(0x2A3142))
                        .bg(rgb(bg))
                        .shadow_2xl()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .px(px(14.))
                                .py(px(10.))
                                .bg(rgb(0x121722))
                                .border_b_1()
                                .border_color(rgb(0x222838))
                                .child(Icon::new(IconName::SquareTerminal).size(px(18.)).text_color(rgb(p.accent)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .child(div().text_sm().font_semibold().text_color(rgb(0xFFFFFF)).truncate().child(label.clone()))
                                        .child(div().text_xs().text_color(rgb(dim)).child(dev.os_name.clone())),
                                )
                                .when(!linux, |d| {
                                    d.child(
                                        seg(p)
                                            .child(shell_btn("term-ps", "powershell", IconName::SquareTerminal, "PowerShell", &cur).on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.rmm_shell = "powershell".into();
                                                    cx.notify();
                                                }),
                                            ))
                                            .child(shell_btn("term-cmd", "cmd", IconName::Hash, "CMD", &cur).on_click(cx.listener(
                                                |this, _, _, cx| {
                                                    this.rmm_shell = "cmd".into();
                                                    cx.notify();
                                                },
                                            ))),
                                    )
                                })
                                .child(
                                    icon_btn_sm("term-clear", IconName::Eraser, "Limpiar", false, p).on_click(cx.listener(|this, _, _, cx| {
                                        this.term_log.clear();
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    icon_btn_sm("term-close", IconName::X, "Cerrar", false, p).on_click(cx.listener(|this, _, _, cx| {
                                        this.term_open = false;
                                        cx.notify();
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .id("term-log")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&self.term_scroll)
                                .p(px(14.))
                                .font_family(MONO)
                                .text_xs()
                                .child(log),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .px(px(14.))
                                .py(px(10.))
                                .bg(rgb(0x121722))
                                .border_t_1()
                                .border_color(rgb(0x222838))
                                .font_family(MONO)
                                .child(div().text_sm().text_color(rgb(p.accent)).child(prompt))
                                .child(Input::new(&self.rmm_command_in).flex_1().font_family(MONO))
                                .child(
                                    icon_btn("term-run", IconName::CornerDownLeft, "Ejecutar (Enter)", false, p).on_click(cx.listener(
                                        move |this, _, window, cx| this.submit_terminal(window, cx),
                                    )),
                                ),
                        ),
                ),
        )
    }

    /// Enter en la terminal: ejecuta el comando en el equipo y vacía el campo.
    pub fn submit_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(did) = self.term_device.filter(|_| self.term_open).or(self.selected_device_id) else {
            return;
        };
        if self.rmm_command_in.read(cx).value().trim().is_empty() {
            return;
        }
        if let Some(idx) = self.devices.iter().position(|x| x.id == did) {
            self.rmm_device_idx = idx;
        }
        self.run_rmm_command(did, cx);
        self.rmm_command_in.update(cx, |st, cx| st.set_value("", window, cx));
    }
}
