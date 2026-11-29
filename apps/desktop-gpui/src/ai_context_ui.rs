//! Editor del contexto de la IA por tipo de equipo (Windows / Linux), dentro
//! del popup de configuración de AgentDesk AI.

use crate::ai_config::field_label;
use crate::theme::Palette;
use crate::ui::*;
use crate::Client;
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::time::Duration;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct AiContexts {
    pub windows: String,
    pub linux: String,
    #[serde(default)]
    pub windows_default: String,
    #[serde(default)]
    pub linux_default: String,
}

impl Client {
    pub fn load_ai_contexts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(auth) = &self.auth else { return };
        if self.ai_ctx_input.is_none() {
            self.ai_ctx_input = Some(cx.new(|cx| TextareaState::new(window, cx).placeholder("Qué tiene que revisar la IA en este tipo de equipo…")));
        }
        let base = self.base_url(cx);
        let tok = auth.token.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    reqwest::blocking::Client::builder()
                        .timeout(Duration::from_secs(15))
                        .build()
                        .ok()?
                        .get(format!("{base}/api/v1/ai/contexts"))
                        .bearer_auth(tok)
                        .send()
                        .ok()?
                        .json::<AiContexts>()
                        .ok()
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                if let Some(c) = res {
                    this.ai_ctx = c;
                    this.fill_ctx_input(window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn fill_ctx_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let c = &self.ai_ctx;
        let text = if self.ai_ctx_family == "linux" {
            if c.linux.trim().is_empty() { c.linux_default.clone() } else { c.linux.clone() }
        } else if c.windows.trim().is_empty() {
            c.windows_default.clone()
        } else {
            c.windows.clone()
        };
        if let Some(inp) = &self.ai_ctx_input {
            inp.update(cx, |st, cx| st.set_value(text, window, cx));
        }
    }

    fn store_ctx_input(&mut self, cx: &mut Context<Self>) {
        let Some(inp) = &self.ai_ctx_input else { return };
        let v = inp.read(cx).value().to_string();
        let (cur, def) = if self.ai_ctx_family == "linux" {
            (&mut self.ai_ctx.linux, self.ai_ctx.linux_default.clone())
        } else {
            (&mut self.ai_ctx.windows, self.ai_ctx.windows_default.clone())
        };
        // Igual al predeterminado = sin personalizar.
        *cur = if v.trim() == def.trim() { String::new() } else { v };
    }

    fn save_ai_contexts(&mut self, cx: &mut Context<Self>) {
        let Some(tok) = self.auth.as_ref().map(|a| a.token.clone()) else { return };
        self.store_ctx_input(cx);
        let base = self.base_url(cx);
        let body = self.ai_ctx.clone();
        self.ai_status = "Guardando el contexto…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move {
                    reqwest::blocking::Client::new()
                        .put(format!("{base}/api/v1/ai/contexts"))
                        .bearer_auth(tok)
                        .json(&body)
                        .send()
                        .map(|r| r.status().is_success())
                        .unwrap_or(false)
                })
                .await;
            this.update(cx, |this, cx| {
                this.ai_status = if ok { "Contexto de la IA guardado.".into() } else { "No se pudo guardar el contexto.".into() };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Sección del popup: contexto por tipo de equipo.
    pub fn render_ai_context_editor(&mut self, p: Palette, cx: &mut Context<Self>) -> Div {
        let open = self.ai_ctx_open;
        let fam = self.ai_ctx_family;
        let mut d = div().flex().flex_col().gap(px(6.)).child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field_label("Contexto de la IA por tipo de equipo", p))
                .child(div().flex_1())
                .child(
                    ghost_btn("aictx-toggle", Some(if open { IconName::ChevronUp } else { IconName::SlidersHorizontal }), if open { "Ocultar" } else { "Editar" }, p)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.ai_ctx_open = !this.ai_ctx_open;
                            if this.ai_ctx_open {
                                this.load_ai_contexts(window, cx);
                            }
                            cx.notify();
                        })),
                ),
        );
        if !open {
            return d.child(div().text_xs().text_color(rgb(p.faint)).child(
                "Qué revisa la IA en Windows y en Linux (servicios, CPU, RAM, red, eventos de 24 h…) y cómo responde.",
            ));
        }
        let seg_btn2 = |id: &'static str, label: &'static str, on: bool, p: Palette| {
            div()
                .id(id)
                .px(px(12.))
                .h(px(28.))
                .flex()
                .items_center()
                .rounded(px(8.))
                .cursor_pointer()
                .text_xs()
                .font_medium()
                .text_color(rgb(if on { p.text } else { p.muted }))
                .when(on, |x| x.bg(rgb(p.canvas)).shadow_sm())
                .child(label)
        };
        d = d
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .p(px(3.))
                    .rounded(px(10.))
                    .bg(rgb(p.raised))
                    .child(seg_btn2("aictx-win", "Windows", fam == "windows", p).on_click(cx.listener(|this, _, window, cx| {
                        this.store_ctx_input(cx);
                        this.ai_ctx_family = "windows";
                        this.fill_ctx_input(window, cx);
                        cx.notify();
                    })))
                    .child(seg_btn2("aictx-lin", "Linux", fam == "linux", p).on_click(cx.listener(|this, _, window, cx| {
                        this.store_ctx_input(cx);
                        this.ai_ctx_family = "linux";
                        this.fill_ctx_input(window, cx);
                        cx.notify();
                    }))),
            )
            .when_some(self.ai_ctx_input.clone(), |d, inp| d.child(Textarea::new(&inp).h(px(140.))))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(ghost_btn("aictx-reset", Some(IconName::RotateCcw), "Predeterminado", p).on_click(cx.listener(
                        |this, _, window, cx| {
                            if this.ai_ctx_family == "linux" {
                                this.ai_ctx.linux.clear();
                            } else {
                                this.ai_ctx.windows.clear();
                            }
                            this.fill_ctx_input(window, cx);
                            cx.notify();
                        },
                    )))
                    .child(div().flex_1())
                    .child(primary_btn("aictx-save", Some(IconName::Save), "Guardar contexto", p).on_click(cx.listener(
                        |this, _, _, cx| this.save_ai_contexts(cx),
                    ))),
            );
        d
    }
}
