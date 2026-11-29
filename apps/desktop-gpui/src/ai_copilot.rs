//! Copiloto IA (estilo Copilot/ChatGPT): flotante dentro de la ventana de
//! sesión o en una ventana propia. Conversa sobre el equipo conectado, mira la
//! pantalla, hace un diagnóstico de salud con medidores (CPU, RAM, discos, red,
//! top 10 apps y servicios, errores de 24 h), lee logs y ejecuta en el equipo
//! los comandos que propone, siempre con un clic del técnico. Guarda el
//! historial de conversaciones por equipo (lista, nueva, retomar).

use crate::theme::{Palette, DARK, LIGHT};
use crate::ui::*;
use agentdesk_protocol::{
    AiChatMessageDto, AiChatRequest, AiChatResponse, AiChatSessionSummaryDto, AiExecuteActionRequest,
    AiProposedActionDto, RmmCommandDto,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

/// A qué equipo apunta el copiloto.
#[derive(Debug, Clone)]
pub enum CopilotTarget {
    Device(Uuid),
    /// Conexión por ID: se resuelve a un equipo gestionado la primera vez.
    ConnectionId(String),
    /// Sin equipo: consultas generales.
    General,
}

#[derive(Debug, Clone)]
enum Msg {
    User(String),
    Ai { text: String, actions: Vec<AiProposedActionDto>, health: Option<Value> },
    Result { title: String, ok: bool, output: String },
    Note(String),
}

pub struct Copilot {
    server_url: String,
    token: Option<String>,
    target: CopilotTarget,
    device_id: Option<Uuid>,
    label: String,
    linux: bool,
    dark: bool,
    pub visible: bool,
    minimized: bool,
    /// En su propia ventana (con el historial a la izquierda).
    windowed: bool,
    busy: bool,
    with_screen: bool,
    chat_session_id: Option<Uuid>,
    msgs: Vec<Msg>,
    history: Vec<AiChatSessionSummaryDto>,
    show_history: bool,
    input: Entity<InputState>,
    scroll: ScrollHandle,
}

fn intro(linux: bool, general: bool) -> Msg {
    Msg::Note(if general {
        "Preguntame lo que necesites. Para revisar un equipo, abrí el copiloto desde su sesión o elegilo en el chat.".into()
    } else if linux {
        "Puedo hacer un diagnóstico completo del servidor (CPU, RAM, discos, red, servicios y errores de 24 h), revisar logs y ejecutar los comandos que te proponga cuando los apruebes.".into()
    } else {
        "Puedo ver la pantalla, hacer un diagnóstico completo (CPU, RAM, discos, red, apps y servicios que más consumen, errores de 24 h), revisar logs y ejecutar los comandos que te proponga cuando los apruebes.".into()
    })
}

/// Saca la línea interna "(Equipo: …)" que se antepone a cada pregunta.
fn clean_prompt(p: &str) -> String {
    p.lines().filter(|l| !l.trim_start().starts_with("(Equipo:")).collect::<Vec<_>>().join("\n").trim().to_string()
}

/// Quita el bloque JSON de acciones del texto visible.
fn visible_reply(r: &str) -> String {
    match r.find("```agentdesk-actions") {
        Some(i) => r[..i].trim_end().to_string(),
        None => r.to_string(),
    }
}

impl Copilot {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        server_url: String,
        token: Option<String>,
        target: CopilotTarget,
        label: String,
        linux: bool,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Pedile algo sobre este equipo…"));
        cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.send_typed(window, cx);
            }
        })
        .detach();
        let device_id = match &target {
            CopilotTarget::Device(d) => Some(*d),
            _ => None,
        };
        let general = matches!(target, CopilotTarget::General);
        let mut c = Self {
            server_url: server_url.trim_end_matches('/').to_string(),
            token,
            target,
            device_id,
            label,
            linux,
            dark,
            visible: true,
            minimized: false,
            windowed: false,
            busy: false,
            // En Windows mirar la pantalla ayuda mucho; en SSH no hay pantalla.
            with_screen: !linux && !general,
            chat_session_id: None,
            msgs: vec![intro(linux, general)],
            history: Vec::new(),
            show_history: false,
            input,
            scroll: ScrollHandle::new(),
        };
        c.load_history(cx);
        c
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.visible && !self.minimized {
            self.visible = false;
        } else {
            self.visible = true;
            self.minimized = false;
        }
        cx.notify();
    }

    fn general(&self) -> bool {
        matches!(self.target, CopilotTarget::General)
    }

    /// Resuelve el equipo (para conexiones por ID) consultando la lista de equipos.
    fn resolve_device(base: &str, token: &str, target: &CopilotTarget) -> Option<Uuid> {
        match target {
            CopilotTarget::Device(d) => Some(*d),
            CopilotTarget::General => None,
            CopilotTarget::ConnectionId(cid) => {
                let norm: String = cid.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_uppercase();
                let devs: Vec<agentdesk_protocol::DeviceDto> = reqwest::blocking::Client::builder()
                    .timeout(Duration::from_secs(15))
                    .build()
                    .ok()?
                    .get(format!("{base}/api/v1/devices"))
                    .bearer_auth(token)
                    .send()
                    .ok()?
                    .json()
                    .ok()?;
                devs.into_iter()
                    .find(|d| d.public_code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_uppercase() == norm)
                    .map(|d| d.id)
            }
        }
    }

    /// Conversaciones anteriores de este equipo (o generales).
    fn load_history(&mut self, cx: &mut Context<Self>) {
        let Some(token) = self.token.clone() else { return };
        let (base, target, known) = (self.server_url.clone(), self.target.clone(), self.device_id);
        let general = self.general();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let did = known.or_else(|| Self::resolve_device(&base, &token, &target));
                    let url = match did {
                        Some(d) => format!("{base}/api/v1/ai/sessions?device_id={d}"),
                        None => format!("{base}/api/v1/ai/sessions"),
                    };
                    let list: Vec<AiChatSessionSummaryDto> = reqwest::blocking::Client::builder()
                        .timeout(Duration::from_secs(15))
                        .build()
                        .ok()?
                        .get(url)
                        .bearer_auth(&token)
                        .send()
                        .ok()?
                        .json()
                        .ok()?;
                    Some((did, list))
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some((did, list)) = res {
                    this.device_id = this.device_id.or(did);
                    this.history = if general { list.into_iter().filter(|s| s.device_id.is_none()).collect() } else { list };
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_session(&mut self, sid: Uuid, cx: &mut Context<Self>) {
        let Some(token) = self.token.clone() else { return };
        let base = self.server_url.clone();
        self.busy = true;
        self.show_history = self.windowed;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    reqwest::blocking::Client::builder()
                        .timeout(Duration::from_secs(15))
                        .build()
                        .ok()?
                        .get(format!("{base}/api/v1/ai/sessions/{sid}/messages"))
                        .bearer_auth(token)
                        .send()
                        .ok()?
                        .json::<Vec<AiChatMessageDto>>()
                        .ok()
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                if let Some(list) = res {
                    this.chat_session_id = Some(sid);
                    let mut msgs = vec![intro(this.linux, this.general())];
                    for m in list {
                        msgs.push(Msg::User(clean_prompt(&m.prompt)));
                        msgs.push(Msg::Ai { text: visible_reply(&m.reply), actions: m.proposed_actions, health: None });
                    }
                    this.msgs = msgs;
                    this.scroll.scroll_to_bottom();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn new_chat(&mut self, cx: &mut Context<Self>) {
        self.chat_session_id = None;
        self.msgs = vec![intro(self.linux, self.general())];
        self.show_history = self.windowed;
        cx.notify();
    }

    /// Abre esta conversación en una ventana propia, con el historial al costado.
    fn detach(&mut self, cx: &mut Context<Self>) {
        let (server, token, target, label, linux, dark, sid, did) = (
            self.server_url.clone(),
            self.token.clone(),
            self.target.clone(),
            self.label.clone(),
            self.linux,
            self.dark,
            self.chat_session_id,
            self.device_id,
        );
        self.visible = false;
        cx.notify();
        open_copilot_window(server, token, target, label, linux, dark, sid, did, cx);
    }

    fn send_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() || self.busy {
            return;
        }
        self.input.update(cx, |st, cx| st.set_value("", window, cx));
        let kind = if self.general() { None } else { Some("health") };
        self.ask(text, kind, cx);
    }

    fn ask(&mut self, prompt: String, diag_kind: Option<&'static str>, cx: &mut Context<Self>) {
        let Some(token) = self.token.clone() else {
            self.msgs.push(Msg::Note("Iniciá sesión en el cliente para usar AgentDesk AI.".into()));
            cx.notify();
            return;
        };
        self.msgs.push(Msg::User(prompt.clone()));
        self.busy = true;
        self.show_history = self.windowed;
        self.scroll.scroll_to_bottom();
        cx.notify();
        let base = self.server_url.clone();
        let target = self.target.clone();
        let known = self.device_id;
        let with_screen = self.with_screen && !self.linux;
        let session = self.chat_session_id;
        let general = self.general();
        let hint = if general {
            ""
        } else if self.linux {
            "(Equipo: servidor Linux conectado por SSH; proponé comandos con shell \"bash\".)\n"
        } else {
            "(Equipo: Windows en sesión remota; proponé comandos con shell \"powershell\".)\n"
        };
        let full_prompt = format!("{hint}{prompt}");
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let device_id = known.or_else(|| Self::resolve_device(&base, &token, &target));
                    let r = reqwest::blocking::Client::builder()
                        .timeout(Duration::from_secs(180))
                        .build()
                        .map_err(|e| e.to_string())?
                        .post(format!("{base}/api/v1/ai/chat"))
                        .bearer_auth(&token)
                        .json(&AiChatRequest {
                            device_id,
                            ticket_id: None,
                            prompt: full_prompt,
                            include_diagnostics: device_id.is_some() && diag_kind.is_some(),
                            include_screenshot: with_screen && device_id.is_some(),
                            chat_session_id: session,
                            model: None,
                            reasoning_effort: None,
                            diagnostic_kind: diag_kind.map(str::to_string),
                        })
                        .send()
                        .map_err(|e| e.to_string())?;
                    if !r.status().is_success() {
                        let t = r.text().unwrap_or_default();
                        return Err(serde_json::from_str::<Value>(&t)
                            .ok()
                            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                            .unwrap_or(t));
                    }
                    let a: AiChatResponse = r.json().map_err(|e| e.to_string())?;
                    Ok((device_id, a))
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok((did, a)) => {
                        this.device_id = this.device_id.or(did);
                        let new_session = this.chat_session_id.is_none();
                        this.chat_session_id = a.chat_session_id.or(this.chat_session_id);
                        let health = a.diagnostics_snapshot.filter(crate::health_view::is_health);
                        this.msgs.push(Msg::Ai { text: visible_reply(&a.reply), actions: a.proposed_actions, health });
                        if new_session {
                            this.load_history(cx);
                        }
                    }
                    Err(e) => this.msgs.push(Msg::Note(format!("No pude consultar a la IA: {e}"))),
                }
                this.scroll.scroll_to_bottom();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn execute(&mut self, act: AiProposedActionDto, cx: &mut Context<Self>) {
        let (Some(token), Some(device_id)) = (self.token.clone(), self.device_id) else {
            self.msgs.push(Msg::Note("No sé a qué equipo gestionado corresponde esta conexión.".into()));
            cx.notify();
            return;
        };
        let base = self.server_url.clone();
        let title = if act.title.is_empty() { act.command.clone() } else { act.title.clone() };
        self.busy = true;
        self.msgs.push(Msg::Note(format!("Ejecutando: {}", act.command)));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let r = reqwest::blocking::Client::builder()
                        .timeout(Duration::from_secs(120))
                        .build()
                        .map_err(|e| e.to_string())?
                        .post(format!("{base}/api/v1/ai/execute-action"))
                        .bearer_auth(token)
                        .json(&AiExecuteActionRequest {
                            device_id,
                            shell: act.shell.clone(),
                            command: act.command.clone(),
                            rationale: act.rationale.clone(),
                        })
                        .send()
                        .map_err(|e| e.to_string())?;
                    if !r.status().is_success() {
                        return Err(r.text().unwrap_or_default());
                    }
                    r.json::<RmmCommandDto>().map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(r) => {
                        let out = if r.stderr.trim().is_empty() { r.stdout } else { format!("{}\n{}", r.stdout, r.stderr) };
                        this.msgs.push(Msg::Result { title, ok: r.exit_code == 0, output: out.trim().chars().take(4000).collect() });
                    }
                    Err(e) => this.msgs.push(Msg::Result { title, ok: false, output: e }),
                }
                this.scroll.scroll_to_bottom();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Pide a la IA que interprete el último resultado de un comando.
    fn explain_last(&mut self, cx: &mut Context<Self>) {
        let last = self.msgs.iter().rev().find_map(|m| match m {
            Msg::Result { title, output, .. } => Some(format!("Resultado de «{title}»:\n{output}")),
            _ => None,
        });
        if let Some(r) = last {
            self.ask(format!("{r}\n\nInterpretá este resultado y decime el próximo paso."), None, cx);
        }
    }

    fn render_history(&self, p: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut list = div()
            .id("cop-history")
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(8.))
            .overflow_y_scroll()
            .child(
                div()
                    .id("cop-hist-new")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(34.))
                    .px(px(10.))
                    .mb(px(4.))
                    .rounded(px(9.))
                    .border_1()
                    .border_color(rgb(p.border))
                    .cursor_pointer()
                    .text_sm()
                    .hover(|s| s.bg(rgb(p.raised)))
                    .child(Icon::new(IconName::SquarePen).size(px(15.)).text_color(rgb(p.accent)))
                    .child("Nueva conversación")
                    .on_click(cx.listener(|this, _, _, cx| this.new_chat(cx))),
            );
        if self.history.is_empty() {
            list = list.child(div().px(px(8.)).py_2().text_xs().text_color(rgb(p.faint)).child("Todavía no hay conversaciones."));
        }
        for s in self.history.clone() {
            let sid = s.chat_session_id;
            let on = self.chat_session_id == Some(sid);
            let title = if s.title.trim().is_empty() { "Conversación".to_string() } else { clean_prompt(&s.title) };
            list = list.child(
                div()
                    .id(SharedString::from(format!("cop-h-{sid}")))
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(9.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(p.active)))
                    .hover(|d| d.bg(rgb(p.raised)))
                    .child(div().text_sm().truncate().text_color(rgb(if on { p.accent } else { p.text })).child(title))
                    .child(div().text_xs().text_color(rgb(p.faint)).child(format!(
                        "{} · {} mensajes",
                        s.last_at.with_timezone(&chrono::Local).format("%d/%m %H:%M"),
                        s.message_count
                    )))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_session(sid, cx))),
            );
        }
        list
    }

    fn render_panel(&mut self, p: Palette, cx: &mut Context<Self>) -> Div {
        let general = self.general();
        let chips: Vec<(&'static str, IconName, &'static str, Option<&'static str>)> = if general {
            vec![]
        } else if self.linux {
            vec![
                ("cop-q-health", IconName::Activity, "Diagnóstico completo", Some("health")),
                ("cop-q-logs", IconName::ScrollText, "Revisar logs", Some("logs")),
                ("cop-q-disk", IconName::HardDrive, "Espacio en disco", Some("health")),
            ]
        } else {
            vec![
                ("cop-q-health", IconName::Activity, "Diagnóstico completo", Some("health")),
                ("cop-q-screen", IconName::ScanEye, "¿Qué hay en pantalla?", None),
                ("cop-q-logs", IconName::ScrollText, "Revisar logs", Some("logs")),
                ("cop-q-slow", IconName::Gauge, "¿Por qué está lento?", Some("health")),
            ]
        };

        let mut list = div()
            .id("cop-list")
            .flex()
            .flex_col()
            .gap(px(10.))
            .flex_1()
            .min_h_0()
            .p(px(12.))
            .track_scroll(&self.scroll)
            .overflow_y_scroll();
        let last_result = self.msgs.iter().rposition(|m| matches!(m, Msg::Result { .. }));
        for (i, m) in self.msgs.clone().into_iter().enumerate() {
            list = list.child(match m {
                Msg::User(t) => div().flex().justify_end().child(
                    div()
                        .max_w(px(if self.windowed { 520. } else { 280. }))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(12.))
                        .bg(rgb(p.accent))
                        .text_color(rgb(0xFFFFFF))
                        .text_sm()
                        .child(t),
                ),
                Msg::Note(t) => div().text_xs().text_color(rgb(p.muted)).child(t),
                Msg::Ai { text, actions, health } => {
                    let mut b = div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(12.))
                        .bg(rgb(p.raised))
                        .when_some(health.as_ref(), |d, h| d.child(crate::health_view::render(h, p)))
                        .child(crate::md::render(&text, p));
                    for (k, a) in actions.into_iter().enumerate() {
                        let a2 = a.clone();
                        let risky = a.risk_level.eq_ignore_ascii_case("high");
                        b = b.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .p(px(8.))
                                .rounded(px(9.))
                                .border_1()
                                .border_color(rgb(if risky { p.warning } else { p.border }))
                                .bg(rgb(p.canvas))
                                .child(div().text_xs().font_semibold().child(if a.title.is_empty() { "Acción propuesta".to_string() } else { a.title.clone() }))
                                .child(div().font_family(MONO).text_xs().text_color(rgb(p.muted)).child(a.command.clone()))
                                .when(!a.rationale.is_empty(), |d| d.child(div().text_xs().text_color(rgb(p.faint)).child(a.rationale.clone())))
                                .child(div().flex().justify_end().child(
                                    ghost_btn(
                                        SharedString::from(format!("cop-run-{i}-{k}")),
                                        Some(IconName::Play),
                                        if risky { "Ejecutar (riesgo alto)" } else { "Ejecutar" },
                                        p,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !this.busy {
                                            this.execute(a2.clone(), cx);
                                        }
                                    })),
                                )),
                        );
                    }
                    b
                }
                Msg::Result { title, ok, output } => div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(10.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgb(if ok { p.success } else { p.warning }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(Icon::new(if ok { IconName::CircleCheck } else { IconName::CircleAlert }).size(px(14.)).text_color(rgb(if ok { p.success } else { p.warning })))
                            .child(div().flex_1().min_w_0().truncate().text_xs().font_semibold().child(title)),
                    )
                    .when(!output.is_empty(), |d| d.child(div().font_family(MONO).text_xs().text_color(rgb(p.muted)).child(output)))
                    .when(last_result == Some(i), |d| {
                        d.child(div().flex().justify_end().child(
                            ghost_btn(SharedString::from(format!("cop-explain-{i}")), Some(IconName::Sparkles), "Interpretar", p)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if !this.busy {
                                        this.explain_last(cx);
                                    }
                                })),
                        ))
                    }),
            });
        }
        if self.busy {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(p.accent))
                    .child(Icon::new(IconName::LoaderCircle).size(px(14.)))
                    .child("Revisando el equipo y pensando…"),
            );
        }

        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .px(px(14.))
            .py(px(10.))
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(30.))
                    .rounded_full()
                    .bg(rgb(p.active))
                    .text_color(rgb(p.accent))
                    .child(Icon::new(IconName::Bot).size(px(17.))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_sm().font_semibold().child("Copiloto"))
                    .child(div().text_xs().text_color(rgb(p.muted)).truncate().child(self.label.clone())),
            )
            .when(!self.linux && !general, |d| {
                d.child(
                    icon_btn_sm(
                        "cop-screen",
                        IconName::ScanEye,
                        if self.with_screen { "Mira la pantalla al responder (clic para no)" } else { "No mira la pantalla (clic para que sí)" },
                        self.with_screen,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.with_screen = !this.with_screen;
                        cx.notify();
                    })),
                )
            })
            .when(!self.windowed, |d| {
                d.child(
                    icon_btn_sm("cop-hist", IconName::MessagesSquare, "Historial de conversaciones", self.show_history, p).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.show_history = !this.show_history;
                            if this.show_history {
                                this.load_history(cx);
                            }
                            cx.notify();
                        }),
                    ),
                )
            })
            .child(icon_btn_sm("cop-new", IconName::SquarePen, "Nueva conversación", false, p).on_click(cx.listener(
                |this, _, _, cx| this.new_chat(cx),
            )))
            .when(!self.windowed, |d| {
                d.child(icon_btn_sm("cop-detach", IconName::ExternalLink, "Abrir en otra ventana", false, p).on_click(
                    cx.listener(|this, _, _, cx| this.detach(cx)),
                ))
                .child(icon_btn_sm("cop-min", IconName::Minus, "Minimizar", false, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.minimized = true;
                        cx.notify();
                    },
                )))
                .child(icon_btn_sm("cop-close", IconName::X, "Cerrar", false, p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.visible = false;
                        cx.notify();
                    },
                )))
            });

        let body: AnyElement = if self.show_history && !self.windowed {
            self.render_history(p, cx).flex_1().min_h_0().into_any_element()
        } else {
            list.into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(header)
            .child(body)
            .when(!chips.is_empty(), |d| {
                d.child(
                    div().flex().flex_wrap().gap(px(6.)).px(px(12.)).pb(px(8.)).children(chips.into_iter().map(
                        |(id, icon, text, kind)| {
                            div()
                                .id(id)
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .h(px(28.))
                                .px(px(10.))
                                .rounded_full()
                                .border_1()
                                .border_color(rgb(p.border))
                                .cursor_pointer()
                                .text_xs()
                                .hover(|s| s.bg(rgb(p.raised)))
                                .child(Icon::new(icon).size(px(13.)).text_color(rgb(p.accent)))
                                .child(text)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.busy {
                                        return;
                                    }
                                    let prompt = match id {
                                        "cop-q-logs" => crate::LOGS_ANALYSIS_PROMPT.to_string(),
                                        "cop-q-health" => "Hacé un diagnóstico completo de este equipo: CPU, RAM, discos, red, las apps y servicios que más consumen y los errores críticos de las últimas 24 h. Decime qué está mal y qué hago.".to_string(),
                                        _ => format!("{text} Revisalo en este equipo y decime qué hacer."),
                                    };
                                    if id == "cop-q-screen" {
                                        this.with_screen = true;
                                    }
                                    this.ask(prompt, kind, cx);
                                }))
                        },
                    )),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .p(px(10.))
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .child(Input::new(&self.input).flex_1().min_w_0())
                    .child(icon_btn_sm("cop-mic", IconName::Mic, "Dictar (dictado de Windows)", false, p).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.input.update(cx, |st, cx| st.focus(window, cx));
                            crate::ai_config::trigger_voice_typing();
                        }),
                    ))
                    .child(
                        div()
                            .id("cop-send")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(32.))
                            .rounded(px(9.))
                            .bg(rgb(p.accent))
                            .text_color(rgb(0xFFFFFF))
                            .cursor_pointer()
                            .child(Icon::new(IconName::SendHorizontal).size(px(16.)))
                            .on_click(cx.listener(|this, _, window, cx| this.send_typed(window, cx))),
                    ),
            )
    }
}

impl Render for Copilot {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p: Palette = if self.dark { DARK } else { LIGHT };
        if self.windowed {
            let hist = self.render_history(p, cx);
            let panel = self.render_panel(p, cx);
            return div()
                .size_full()
                .flex()
                .bg(rgb(p.panel))
                .text_color(rgb(p.text))
                .child(
                    div()
                        .w(px(260.))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .border_r_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.canvas))
                        .child(
                            div()
                                .px(px(14.))
                                .pt(px(14.))
                                .pb(px(6.))
                                .text_xs()
                                .font_semibold()
                                .text_color(rgb(p.muted))
                                .child("CONVERSACIONES"),
                        )
                        .child(hist.flex_1().min_h_0()),
                )
                .child(panel);
        }
        if !self.visible {
            return div();
        }
        if self.minimized {
            return div().absolute().right(px(20.)).bottom(px(20.)).child(
                div()
                    .id("cop-bubble")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(52.))
                    .rounded_full()
                    .bg(rgb(p.accent))
                    .text_color(rgb(0xFFFFFF))
                    .shadow_lg()
                    .cursor_pointer()
                    .child(Icon::new(IconName::Bot).size(px(24.)))
                    .tooltip(tip("Abrir el copiloto"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.minimized = false;
                        cx.notify();
                    })),
            );
        }
        let panel = self.render_panel(p, cx);
        div().absolute().right(px(20.)).bottom(px(20.)).child(
            div()
                .id("copilot")
                .flex()
                .flex_col()
                .w(px(430.))
                .h(px(600.))
                .rounded(px(16.))
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.panel))
                .text_color(rgb(p.text))
                .shadow_lg()
                .overflow_hidden()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(panel),
        )
    }
}

/// Abre el copiloto en su propia ventana (con historial a la izquierda).
#[allow(clippy::too_many_arguments)]
pub fn open_copilot_window(
    server: String,
    token: Option<String>,
    target: CopilotTarget,
    label: String,
    linux: bool,
    dark: bool,
    session: Option<Uuid>,
    device_id: Option<Uuid>,
    cx: &mut App,
) {
    let title = format!("Copiloto · {label} — AgentDesk");
    let _ = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1000.), px(760.)), cx))),
            titlebar: Some(TitlebarOptions { title: Some(title.clone().into()), ..Default::default() }),
            ..Default::default()
        },
        move |window, cx| {
            #[cfg(windows)]
            let _ = crate::apply_win32_window_branding(window, &title);
            cx.new(|cx| {
                let mut c = Copilot::new(server, token, target, label, linux, dark, window, cx);
                c.windowed = true;
                c.show_history = true;
                c.device_id = c.device_id.or(device_id);
                if let Some(sid) = session {
                    c.open_session(sid, cx);
                }
                c
            })
        },
    );
}

/// `agentdesk-desktop-gpui --copilot-demo [--linux]`: el copiloto con una charla de ejemplo, sin servidor.
pub fn run_copilot_demo(linux: bool) {
    struct Host {
        c: Entity<Copilot>,
    }
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().relative().bg(rgb(0x0B0E14)).child(self.c.clone())
        }
    }
    let windowed = std::env::args().any(|a| a == "--windowed");
    gpui_kit::platform::application().with_assets(crate::os_icons::AppAssets).run(move |cx| {
        gpui_kit::init(cx);
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1000.), px(860.)), cx))),
            ..Default::default()
        };
        let _ = cx.open_window(opts, move |window, cx| {
            let c = cx.new(|cx| {
                let mut c = Copilot::new(
                    "http://127.0.0.1:9".into(),
                    None,
                    CopilotTarget::ConnectionId("510000000".into()),
                    if linux { "SERVER01 (AD-106562)".into() } else { "ADM1 (510 000 000)".into() },
                    linux,
                    false,
                    window,
                    cx,
                );
                c.windowed = windowed;
                c.history = serde_json::from_value(serde_json::json!([
                    {"chat_session_id": Uuid::from_u128(1), "device_id": null, "title": "¿Por qué no imprime?", "message_count": 3, "last_model": "gpt-6-luna", "last_reasoning_effort": "high", "last_at": chrono::Utc::now()},
                    {"chat_session_id": Uuid::from_u128(2), "device_id": null, "title": "Diagnóstico completo", "message_count": 1, "last_model": "gpt-6-luna", "last_reasoning_effort": "high", "last_at": chrono::Utc::now()}
                ]))
                .unwrap_or_default();
                c.chat_session_id = Some(Uuid::from_u128(2));
                c.msgs.push(Msg::User("Diagnóstico completo".into()));
                let health = if let Ok(raw) = std::env::var("AGENTDESK_HEALTH_JSON") {
                    std::fs::read_to_string(raw).ok().and_then(|t| serde_json::from_str(&t).ok())
                } else {
                    None
                };
                c.msgs.push(Msg::Ai {
                    text: "🟠 **Atención**: el disco D: está casi lleno y Windows Update viene fallando.\n\n## Problemas\n- **Disco D: al 99%** — quedan 10 GB; se van a frenar instalaciones y copias. Liberá espacio o mové carpetas grandes.\n- **Windows Update falla (0x80073D02)** — una app de la Store estaba abierta al actualizar. Cerrala y reintentá.\n\n## Recomendaciones\n1. Programá una limpieza semanal de temporales.\n2. Revisá `Volsnap 36`: el límite de instantáneas de C: es chico.".into(),
                    actions: vec![AiProposedActionDto {
                        id: "a1".into(),
                        title: "Ver las carpetas más grandes de D:".into(),
                        shell: "powershell".into(),
                        command: r"Get-ChildItem D:\ -Directory | ForEach-Object { [pscustomobject]@{ Carpeta=$_.Name; GB=[math]::Round((Get-ChildItem $_.FullName -Recurse -File -EA 0 | Measure-Object Length -Sum).Sum/1GB,1) } } | Sort-Object GB -Desc | Select -First 10".into(),
                        risk_level: "low".into(),
                        rationale: "Solo lee: muestra dónde está el espacio.".into(),
                    }],
                    health,
                });
                c
            });
            cx.new(|_| Host { c })
        });
    });
}
