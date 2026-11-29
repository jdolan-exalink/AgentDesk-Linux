//! Markdown liviano para las respuestas de la IA: títulos, viñetas, listas
//! numeradas, bloques de código, citas y **negrita** / `código` en línea.

use crate::theme::Palette;
use crate::ui::MONO;
use gpui_kit::base::StyledExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

/// Partes de una línea: texto normal, negrita o código. Cada palabra es un
/// hijo del mismo renglón flexible, así el texto corta bien entre estilos.
fn inline(text: &str, p: Palette) -> Div {
    #[derive(Clone, Copy, PartialEq)]
    enum St {
        Normal,
        Bold,
        Code,
    }
    let mut segs: Vec<(St, String)> = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let b = rest.find("**");
        let c = rest.find('`');
        let i = match (b, c) {
            (Some(b), Some(c)) => b.min(c),
            (Some(x), None) | (None, Some(x)) => x,
            (None, None) => {
                segs.push((St::Normal, rest.to_string()));
                break;
            }
        };
        if i > 0 {
            segs.push((St::Normal, rest[..i].to_string()));
        }
        rest = &rest[i..];
        if let Some(r) = rest.strip_prefix("**") {
            match r.find("**") {
                Some(j) => {
                    segs.push((St::Bold, r[..j].to_string()));
                    rest = &r[j + 2..];
                }
                None => {
                    segs.push((St::Normal, rest.to_string()));
                    break;
                }
            }
        } else if let Some(r) = rest.strip_prefix('`') {
            match r.find('`') {
                Some(j) => {
                    segs.push((St::Code, r[..j].to_string()));
                    rest = &r[j + 1..];
                }
                None => {
                    segs.push((St::Normal, rest.to_string()));
                    break;
                }
            }
        }
    }
    let mut row = div().flex().flex_wrap().items_baseline();
    for (st, t) in segs {
        if st == St::Code {
            row = row.child(
                div()
                    .px(px(4.))
                    .mx(px(2.))
                    .rounded(px(4.))
                    .bg(rgb(p.raised))
                    .font_family(MONO)
                    .text_xs()
                    .child(t),
            );
            continue;
        }
        // Cada palabra lleva su espacio final (no separable) para no perderlo.
        let mut words: Vec<String> = Vec::new();
        let mut cur = String::new();
        for ch in t.chars() {
            cur.push(if ch == ' ' { '\u{00A0}' } else { ch });
            if ch == ' ' {
                words.push(std::mem::take(&mut cur));
            }
        }
        if !cur.is_empty() {
            words.push(cur);
        }
        for w in words {
            row = row.child(div().when(st == St::Bold, |d| d.font_semibold()).child(w));
        }
    }
    row
}

pub fn render(text: &str, p: Palette) -> Div {
    let mut out = div().flex().flex_col().gap(px(5.)).text_sm();
    let mut code: Option<Vec<String>> = None;
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.trim_start().starts_with("```") {
            match code.take() {
                Some(lines) => {
                    out = out.child(
                        div()
                            .p(px(8.))
                            .rounded(px(8.))
                            .bg(rgb(p.raised))
                            .font_family(MONO)
                            .text_xs()
                            .flex()
                            .flex_col()
                            .children(lines.into_iter().map(|l| div().child(if l.is_empty() { " ".into() } else { l }))),
                    );
                }
                None => code = Some(Vec::new()),
            }
            continue;
        }
        if let Some(c) = code.as_mut() {
            c.push(raw.to_string());
            continue;
        }
        let t = line.trim_start();
        if t.is_empty() {
            continue;
        }
        if let Some(h) = t.strip_prefix("### ").or_else(|| t.strip_prefix("## ")).or_else(|| t.strip_prefix("# ")) {
            out = out.child(div().mt(px(4.)).text_sm().font_semibold().text_color(rgb(p.accent)).child(inline(h, p)));
        } else if let Some(b) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).or_else(|| t.strip_prefix("• ")) {
            let indent = (line.len() - t.len()) as f32;
            out = out.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .pl(px(indent.min(24.) * 4.))
                    .child(div().flex_none().text_color(rgb(p.accent)).child("•"))
                    .child(div().flex_1().min_w_0().child(inline(b, p))),
            );
        } else if let Some((n, rest)) = t.split_once(". ").filter(|(n, _)| !n.is_empty() && n.len() <= 3 && n.chars().all(|c| c.is_ascii_digit())) {
            out = out.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(div().flex_none().text_color(rgb(p.accent)).font_semibold().child(format!("{n}.")))
                    .child(div().flex_1().min_w_0().child(inline(rest, p))),
            );
        } else if let Some(q) = t.strip_prefix("> ") {
            out = out.child(
                div().pl(px(8.)).border_l_2().border_color(rgb(p.line2)).text_color(rgb(p.muted)).child(inline(q, p)),
            );
        } else if t.chars().all(|c| c == '-' || c == '_' || c == '*') && t.len() >= 3 {
            out = out.child(div().h(px(1.)).bg(rgb(p.border)));
        } else {
            out = out.child(inline(t, p));
        }
    }
    if let Some(lines) = code {
        out = out.child(
            div()
                .p(px(8.))
                .rounded(px(8.))
                .bg(rgb(p.raised))
                .font_family(MONO)
                .text_xs()
                .flex()
                .flex_col()
                .children(lines.into_iter().map(|l| div().child(l))),
        );
    }
    out.when(false, |d| d)
}
