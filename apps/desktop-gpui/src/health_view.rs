//! Tarjeta visual del diagnóstico "health": medidores de CPU, RAM y discos,
//! red, las 10 apps y los 10 servicios que más consumen, errores de 24 h y
//! servicios caídos. La usan el copiloto y el chat de IA.

use crate::theme::{bar_color, Palette};
use crate::ui::*;
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::Value;

fn f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.)
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

pub fn fmt_rate(bps: f64) -> String {
    let b = bps.max(0.);
    if b >= 1_048_576. {
        format!("{:.1} MB/s", b / 1_048_576.)
    } else if b >= 1024. {
        format!("{:.0} kB/s", b / 1024.)
    } else {
        format!("{b:.0} B/s")
    }
}

fn fmt_mb(mb: f64) -> String {
    if mb >= 1024. {
        format!("{:.1} GB", mb / 1024.)
    } else {
        format!("{mb:.0} MB")
    }
}

/// ¿Es un diagnóstico "health" con datos para dibujar?
pub fn is_health(v: &Value) -> bool {
    v.get("kind").and_then(|k| k.as_str()) == Some("health") && v.get("cpu").is_some()
}

/// Medidor grande: título, porcentaje y barra.
fn gauge(icon: IconName, title: &str, pct: f64, sub: String, p: Palette) -> Div {
    let pct = pct.clamp(0., 100.) as f32;
    let col = bar_color(p, pct);
    div()
        .flex_1()
        .min_w(px(84.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .p(px(10.))
        .rounded(px(10.))
        .bg(rgb(p.canvas))
        .border_1()
        .border_color(rgb(p.border))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .text_xs()
                .text_color(rgb(p.muted))
                .child(Icon::new(icon).size(px(13.)))
                .child(title.to_string()),
        )
        .child(div().text_xl().font_semibold().text_color(rgb(col)).child(format!("{pct:.0}%")))
        .child(
            div()
                .h(px(6.))
                .w_full()
                .rounded_full()
                .bg(rgb(p.raised))
                .overflow_hidden()
                .child(div().h_full().w(relative(pct / 100.)).rounded_full().bg(rgb(col))),
        )
        .child(div().text_xs().text_color(rgb(p.faint)).truncate().child(sub))
}

/// Lista "top 10" con barra relativa de CPU y la RAM.
fn top_list(title: &str, icon: IconName, items: &[Value], p: Palette) -> Div {
    let max_ram = items.iter().map(|i| f(i, "ram_mb")).fold(1., f64::max);
    let mut list = div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .p(px(10.))
        .rounded(px(10.))
        .bg(rgb(p.canvas))
        .border_1()
        .border_color(rgb(p.border))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .pb(px(4.))
                .text_xs()
                .font_semibold()
                .child(Icon::new(icon).size(px(13.)).text_color(rgb(p.accent)))
                .child(title.to_string())
                .child(div().flex_1())
                .child(div().w(px(48.)).text_right().text_color(rgb(p.faint)).child("CPU"))
                .child(div().w(px(62.)).text_right().text_color(rgb(p.faint)).child("RAM")),
        );
    for it in items.iter().take(10) {
        let name = {
            let d = s(it, "display");
            if d.is_empty() || d == s(it, "name") { s(it, "name") } else { format!("{} ({})", d, s(it, "name")) }
        };
        let cpu = f(it, "cpu_pct");
        let ram = f(it, "ram_mb");
        let shared = it.get("shared").and_then(|x| x.as_bool()).unwrap_or(false);
        let count = it.get("count").and_then(|x| x.as_u64()).unwrap_or(1);
        list = list.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(20.))
                .text_xs()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .relative()
                        .h(px(18.))
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(3.))
                                .h(px(12.))
                                .w(relative((ram / max_ram) as f32))
                                .rounded(px(3.))
                                .bg(rgb(p.active)),
                        )
                        .child(
                            div()
                                .relative()
                                .px(px(4.))
                                .truncate()
                                .child(if count > 1 { format!("{name} ×{count}") } else { name })
                                .when(shared, |d| d.text_color(rgb(p.muted))),
                        ),
                )
                .child(
                    div()
                        .w(px(48.))
                        .text_right()
                        .font_family(MONO)
                        .text_color(rgb(bar_color(p, cpu as f32)))
                        .child(format!("{cpu:.1}%")),
                )
                .child(div().w(px(62.)).text_right().font_family(MONO).text_color(rgb(p.muted)).child(fmt_mb(ram))),
        );
    }
    if items.is_empty() {
        list = list.child(div().text_xs().text_color(rgb(p.faint)).child("Sin datos"));
    }
    list
}

pub fn render(v: &Value, p: Palette) -> Div {
    let cpu = v.get("cpu").cloned().unwrap_or_default();
    let ram = v.get("ram").cloned().unwrap_or_default();
    let disks: Vec<Value> = v.get("disks").and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let net: Vec<Value> = v.get("network").and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let apps: Vec<Value> = v.get("top_apps").and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let svcs: Vec<Value> = v.get("top_services").and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let stopped: Vec<Value> = v.get("stopped_auto_services").and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let ev = v.get("events_24h").cloned().unwrap_or_default();
    let ev_top: Vec<Value> = ev.get("top").and_then(|x| x.as_array()).cloned().unwrap_or_default();

    let worst_disk = disks.iter().max_by(|a, b| f(a, "used_pct").total_cmp(&f(b, "used_pct"))).cloned();
    let mut gauges = div().flex().flex_wrap().gap(px(8.)).child(gauge(
        IconName::Cpu,
        "CPU",
        f(&cpu, "used_pct"),
        format!("{:.0} núcleos{}", f(&cpu, "cores"), {
            let la = s(&cpu, "load_avg");
            if la.is_empty() { String::new() } else { format!(" · carga {la}") }
        }),
        p,
    ));
    gauges = gauges.child(gauge(
        IconName::MemoryStick,
        "RAM",
        f(&ram, "used_pct"),
        format!("{} de {}", fmt_mb(f(&ram, "used_mb")), fmt_mb(f(&ram, "total_mb"))),
        p,
    ));
    if let Some(d) = &worst_disk {
        gauges = gauges.child(gauge(
            IconName::HardDrive,
            &format!("Disco {}", s(d, "mount")),
            f(d, "used_pct"),
            format!("{:.0} GB libres de {:.0}", f(d, "free_gb"), f(d, "total_gb")),
            p,
        ));
    }
    let (rx, tx) = net.iter().fold((0., 0.), |acc, n| (acc.0 + f(n, "rx_bps"), acc.1 + f(n, "tx_bps")));
    gauges = gauges.child(
        div()
            .flex_1()
            .min_w(px(84.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(10.))
            .rounded(px(10.))
            .bg(rgb(p.canvas))
            .border_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(Icon::new(IconName::Network).size(px(13.)))
                    .child("Red"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_sm()
                    .font_semibold()
                    .child(Icon::new(IconName::ArrowDown).size(px(13.)).text_color(rgb(p.success)))
                    .child(fmt_rate(rx)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_sm()
                    .font_semibold()
                    .child(Icon::new(IconName::ArrowUp).size(px(13.)).text_color(rgb(p.accent)))
                    .child(fmt_rate(tx)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.faint))
                    .truncate()
                    .child(net.first().map(|n| s(n, "name")).unwrap_or_default()),
            ),
    );

    let errors = f(&ev, "errors") as u64;
    let mut events = div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .p(px(10.))
        .rounded(px(10.))
        .bg(rgb(p.canvas))
        .border_1()
        .border_color(rgb(if errors > 0 { p.warning } else { p.border }))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_xs()
                .font_semibold()
                .child(
                    Icon::new(if errors > 0 { IconName::TriangleAlert } else { IconName::CircleCheck })
                        .size(px(13.))
                        .text_color(rgb(if errors > 0 { p.warning } else { p.success })),
                )
                .child(format!("Errores y críticos en 24 h: {errors}"))
                .when(!stopped.is_empty(), |d| {
                    d.child(div().flex_1()).child(
                        div().text_color(rgb(p.warning)).child(format!("{} servicios automáticos caídos", stopped.len())),
                    )
                }),
        );
    for e in ev_top.iter().take(5) {
        events = events.child(
            div()
                .flex()
                .gap(px(6.))
                .text_xs()
                .child(div().flex_none().font_family(MONO).text_color(rgb(p.warning)).child(format!("×{}", f(e, "count") as u64)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(rgb(p.muted))
                        .child(format!("{} — {}", s(e, "source"), s(e, "message"))),
                ),
        );
    }
    if !stopped.is_empty() {
        events = events.child(
            div().text_xs().text_color(rgb(p.muted)).child(format!(
                "Caídos: {}",
                stopped.iter().take(6).map(|x| s(x, "name")).collect::<Vec<_>>().join(", ")
            )),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_xs()
                .text_color(rgb(p.muted))
                .child(Icon::new(IconName::Activity).size(px(13.)).text_color(rgb(p.accent)))
                .child(div().flex_1().min_w_0().truncate().child(format!(
                    "{} · {} · encendido hace {:.0} h",
                    s(v, "hostname"),
                    s(v, "os"),
                    f(v, "uptime_hours")
                ))),
        )
        .child(gauges)
        .child(top_list("Apps que más consumen", IconName::AppWindow, &apps, p))
        .child(top_list("Servicios que más consumen", IconName::Cog, &svcs, p))
        .child(events)
}
