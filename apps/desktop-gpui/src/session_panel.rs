//! Panel flotante que ve el usuario del equipo controlado durante una sesión: quién está
//! conectado, tiempo de sesión, chat, micrófono, pizarra, pausar el control y cortar.
//! Lo comparten el cliente (host integrado) y QuickSupport (`#[path]`).

use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc as tokio_mpsc, watch};

pub enum PanelEvent {
    Chat { sender: String, text: String },
    Toast(String),
    /// El técnico abrió (true) o cerró su micrófono.
    RemoteVoice(bool),
    Close,
}

/// Lo que el panel le pide al bucle de la sesión del host.
pub enum PanelCommand {
    Chat(String),
    /// Abrir/cerrar el micrófono local (voz hacia el técnico).
    Mic(bool),
    /// Dibujar con el mouse sobre la propia pantalla.
    Draw(bool),
    /// Borrar la pizarra (trazos del técnico y propios).
    ClearBoard,
    /// Pausar (true) o devolver el control de mouse y teclado al técnico.
    PauseControl(bool),
    /// Mostrar (true) u ocultar la flecha que marca dónde apunta el técnico.
    ShowPointer(bool),
}

pub struct FloatingPanelLaunch {
    pub caller_name: String,
    pub allow_control: bool,
    pub connection_id: String,
    pub dark: bool,
    pub logo: Arc<RenderImage>,
    pub stop_tx: watch::Sender<bool>,
    pub stop_rx: watch::Receiver<bool>,
    pub chat_tx: tokio_mpsc::UnboundedSender<PanelCommand>,
    pub incoming_rx: Receiver<PanelEvent>,
}

/// Tamaños de la ventana del panel (px lógicos).
const PANEL_W: i32 = 344;
const PANEL_H: i32 = 206;
const PANEL_H_CHAT: i32 = 470;
/// Pestaña colapsada: tarjeta azul de AgentDesk pegada al borde derecho.
const TAB_W: i32 = 96;
const TAB_H: i32 = 34;
/// Tope de una sesión: 999:59 (minutos:segundos). Al llegar, se corta y hay que reconectar.
const MAX_SESSION_SECS: u64 = 999 * 60 + 59;

/// Reloj de la sesión en minutos:segundos ("00:13", "125:07", hasta "999:59").
fn session_clock(secs: u64) -> String {
    let secs = secs.min(MAX_SESSION_SECS);
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

#[cfg(windows)]
fn screen_bottom() -> i32 {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CYSCREEN};
    unsafe { GetSystemMetrics(SM_CYSCREEN) }
}

#[cfg(not(windows))]
fn screen_bottom() -> i32 {
    720
}

/// Borde inferior donde se apoya el panel y cuánto se separa de él (px físicos): 2 px sobre
/// la barra de tareas si está abajo; si está a un costado, arriba u oculta, 4 px sobre el
/// borde de la pantalla.
fn dock_bottom(scale: f32) -> (i32, i32) {
    let (_, _, _, bottom) = work_area_rect();
    let screen = screen_bottom();
    let px = |v: f32| (v * scale).round().max(v) as i32;
    if bottom < screen - 1 {
        (bottom, px(2.))
    } else {
        (screen, px(4.))
    }
}

#[cfg(windows)]
fn work_area_rect() -> (i32, i32, i32, i32) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SystemParametersInfoW, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA,
    };
    unsafe {
        let mut rect = RECT::default();
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rect as *mut RECT as *mut _),
            Default::default(),
        )
        .is_ok()
        {
            return (rect.left, rect.top, rect.right, rect.bottom);
        }
        let w = GetSystemMetrics(SM_CXSCREEN).max(800);
        let h = GetSystemMetrics(SM_CYSCREEN).max(600);
        (0, 0, w, h - 40)
    }
}

#[cfg(not(windows))]
fn work_area_rect() -> (i32, i32, i32, i32) {
    (0, 0, 1280, 720)
}

#[cfg(windows)]
fn extract_hwnd(window: &mut Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(h) = handle.as_raw() else {
        return None;
    };
    Some(h.hwnd.get() as isize)
}

#[cfg(not(windows))]
fn extract_hwnd(_window: &mut Window) -> Option<isize> {
    None
}

#[cfg(windows)]
fn dock_hwnd_bottom_right(hwnd_val: Option<isize>, w: i32, h: i32, flush_edge: bool, scale: f32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW};
    let Some(val) = hwnd_val else {
        return;
    };
    // w/h vienen en px lógicos (los de gpui); SetWindowPos usa px físicos.
    let scale = if scale > 0.5 { scale } else { 1.0 };
    let (w, h) = ((w as f32 * scale).round() as i32, (h as f32 * scale).round() as i32);
    let (_, _, right, _) = work_area_rect();
    // Pegados al borde derecho; abajo, separados de la barra de tareas (ver `dock_bottom`).
    let _ = flush_edge;
    let (bottom, gap) = dock_bottom(scale);
    let x = (right - w).max(0);
    let y = (bottom - h - gap).max(0);
    unsafe {
        let _ = SetWindowPos(
            HWND(val as *mut _),
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

#[cfg(not(windows))]
fn dock_hwnd_bottom_right(_hwnd: Option<isize>, _w: i32, _h: i32, _flush_edge: bool, _scale: f32) {}

#[derive(Clone)]
struct ChatBubble {
    mine: bool,
    sender: String,
    text: String,
}

pub struct FloatingSessionPanel {
    caller_name: String,
    allow_control: bool,
    #[allow(dead_code)]
    connection_id: String,
    dark: bool,
    logo: Arc<RenderImage>,
    stop_tx: watch::Sender<bool>,
    stop_rx: watch::Receiver<bool>,
    cmd_tx: tokio_mpsc::UnboundedSender<PanelCommand>,
    incoming_rx: Receiver<PanelEvent>,
    hwnd: Option<isize>,
    /// Escala de la pantalla (px físicos por px lógico) para dimensionar la ventana.
    scale: f32,
    compact: bool,
    chat_open: bool,
    unread: usize,
    messages: Vec<ChatBubble>,
    last_toast: String,
    chat_input: Entity<InputState>,
    started: Instant,
    last_second: u64,
    /// Ya se cortó la sesión por llegar a 999:59.
    time_limit_hit: bool,
    mic_on: bool,
    remote_voice: bool,
    drawing: bool,
    control_paused: bool,
    show_pointer: bool,
    ticks: u32,
}

impl FloatingSessionPanel {
    pub fn open(launch: FloatingPanelLaunch, cx: &mut App) {
        let (_, _, right, bottom) = work_area_rect();
        let (w, h) = (PANEL_W as f32, PANEL_H as f32);
        let x = ((right as f32) - w).max(0.0);
        let y = ((bottom as f32) - h - 1.0).max(0.0);

        let bounds = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let _ = open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                kind: WindowKind::PopUp,
                titlebar: None,
                is_resizable: false,
                is_minimizable: false,
                // Fondo transparente: las esquinas redondeadas no dejan cuadrados oscuros.
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            },
            cx,
            |window, cx| {
                let hwnd = extract_hwnd(window);
                let scale = window.scale_factor();
                // Demo (`--panel-demo`): AGENTDESK_PANEL_DEMO_COMPACT abre la pestaña colapsada.
                let compact = std::env::var_os("AGENTDESK_PANEL_DEMO_COMPACT").is_some();
                if compact {
                    dock_hwnd_bottom_right(hwnd, TAB_W, TAB_H, true, scale);
                } else {
                    dock_hwnd_bottom_right(hwnd, PANEL_W, PANEL_H, false, scale);
                }
                cx.new(|cx| {
                    let mut panel = Self::new(launch, hwnd, scale, window, cx);
                    panel.compact = compact;
                    panel
                })
            },
        );
    }

    fn new(launch: FloatingPanelLaunch, hwnd: Option<isize>, scale: f32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let chat_input = Self::make_input(window, cx);

        let weak = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| loop {
                cx.background_executor().timer(Duration::from_millis(80)).await;
                let keep = cx
                    .update(|window, cx| {
                        let Some(ent) = weak.upgrade() else {
                            return false;
                        };
                        ent.update(cx, |this, cx| this.poll(window, cx))
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            })
            .detach();

        Self {
            caller_name: launch.caller_name,
            allow_control: launch.allow_control,
            connection_id: launch.connection_id,
            dark: launch.dark,
            logo: launch.logo,
            stop_tx: launch.stop_tx,
            stop_rx: launch.stop_rx,
            cmd_tx: launch.chat_tx,
            incoming_rx: launch.incoming_rx,
            hwnd,
            scale,
            compact: false,
            chat_open: false,
            unread: 0,
            messages: Vec::new(),
            last_toast: String::new(),
            chat_input,
            // Demo: AGENTDESK_PANEL_DEMO_ELAPSED=<segundos> arranca el reloj adelantado
            // (p. ej. 59990 para ver el corte en 999:59).
            started: std::env::var("AGENTDESK_PANEL_DEMO_ELAPSED")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .and_then(|s| Instant::now().checked_sub(Duration::from_secs(s)))
                .unwrap_or_else(Instant::now),
            time_limit_hit: false,
            last_second: 0,
            mic_on: false,
            remote_voice: false,
            drawing: false,
            control_paused: false,
            show_pointer: false,
            ticks: 0,
        }
    }

    fn make_input(window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Escribile al técnico…"));
        cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.send_chat(window, cx);
            }
        })
        .detach();
        input
    }

    /// Ajusta tamaño y posición de la ventana al estado (pestaña, panel o panel con chat).
    ///
    /// El `SetWindowPos` va diferido: llamado dentro de un clic (con la ventana de gpui en
    /// uso) el `WM_SIZE` llega reentrante y gpui no se entera del tamaño nuevo, así que
    /// dibujaba con el tamaño viejo (la tira oscura al minimizar, el chat cortado al abrir).
    fn sync_window_size(&self, cx: &mut Context<Self>) {
        let (w, h, flush) = if self.compact {
            (TAB_W, TAB_H, true)
        } else if self.chat_open {
            (PANEL_W, PANEL_H_CHAT, false)
        } else {
            (PANEL_W, PANEL_H, false)
        };
        let (hwnd, scale) = (self.hwnd, self.scale);
        cx.spawn(async move |this, cx| {
            dock_hwnd_bottom_right(hwnd, w, h, flush, scale);
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if *self.stop_rx.borrow() {
            window.remove_window();
            return false;
        }
        let mut dirty = false;
        while let Ok(ev) = self.incoming_rx.try_recv() {
            dirty = true;
            match ev {
                PanelEvent::Chat { sender, text } => {
                    self.messages.push(ChatBubble { mine: false, sender, text });
                    if self.compact || !self.chat_open {
                        self.unread += 1;
                    }
                    if self.messages.len() > 80 {
                        self.messages.remove(0);
                    }
                }
                PanelEvent::Toast(msg) => {
                    self.last_toast = msg;
                }
                PanelEvent::RemoteVoice(on) => {
                    self.remote_voice = on;
                    self.last_toast = if on {
                        "El técnico abrió su micrófono. Abrí el tuyo para hablar.".into()
                    } else {
                        "El técnico cerró su micrófono.".into()
                    };
                }
                PanelEvent::Close => {
                    window.remove_window();
                    return false;
                }
            }
        }
        // Reloj de la sesión: redibuja una vez por segundo.
        let secs = self.started.elapsed().as_secs();
        if secs != self.last_second {
            self.last_second = secs;
            dirty = true;
            if secs >= MAX_SESSION_SECS && !self.time_limit_hit {
                // 999:59: se corta la sesión; el técnico tiene que volver a conectarse.
                self.time_limit_hit = true;
                let _ = self.stop_tx.send(true);
            }
            // Demo: AGENTDESK_PANEL_DEMO_CYCLE alterna pestaña → panel con chat → panel cada 3 s.
            if std::env::var_os("AGENTDESK_PANEL_DEMO_CYCLE").is_some() && secs % 3 == 0 {
                match (secs / 3) % 3 {
                    1 => self.compact = true,
                    2 => {
                        self.compact = false;
                        self.chat_open = true;
                    }
                    _ => self.chat_open = false,
                }
                self.sync_window_size(cx);
            }
        }
        // Mientras se dibuja, la capa de la pizarra cubre la pantalla: el panel se re-sube
        // cada ~1 s para seguir siendo clickeable.
        self.ticks = self.ticks.wrapping_add(1);
        if self.drawing && self.ticks % 12 == 0 {
            self.sync_window_size(cx);
        }
        if dirty {
            cx.notify();
        }
        true
    }

    fn send_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let msg = self.chat_input.read(cx).value().trim().to_string();
        if msg.is_empty() {
            return;
        }
        let _ = self.cmd_tx.send(PanelCommand::Chat(msg.clone()));
        self.messages.push(ChatBubble { mine: true, sender: "Yo".into(), text: msg });
        self.chat_input = Self::make_input(window, cx);
        cx.notify();
    }

    fn initials(&self) -> String {
        let parts: Vec<_> = self.caller_name.split_whitespace().collect();
        let s: String = parts
            .first()
            .into_iter()
            .chain(parts.last().filter(|_| parts.len() > 1))
            .filter_map(|p| p.chars().find(|c| c.is_alphanumeric()))
            .collect::<String>()
            .to_uppercase();
        if s.is_empty() {
            "AD".into()
        } else {
            s
        }
    }
}

#[derive(Clone, Copy)]
struct PanelPalette {
    bg: u32,
    raised: u32,
    border: u32,
    text: u32,
    muted: u32,
    accent: u32,
    active: u32,
    success: u32,
    danger: u32,
    warning: u32,
}

// Tokens del cliente (docs/ui-mockup/agentdesk-maqueta.html).
const PANEL_DARK: PanelPalette = PanelPalette {
    bg: 0x13161D,
    raised: 0x1A1E27,
    border: 0x2A3040,
    text: 0xE9ECF2,
    muted: 0x8C95A8,
    accent: 0x3B7BFF,
    active: 0x16233F,
    success: 0x2BC46A,
    danger: 0xF05252,
    warning: 0xF5A524,
};

const PANEL_LIGHT: PanelPalette = PanelPalette {
    bg: 0xFFFFFF,
    raised: 0xF1F3F7,
    border: 0xD9DEE6,
    text: 0x0E1117,
    muted: 0x667085,
    accent: 0x2563EB,
    active: 0xE8EFFE,
    success: 0x16A34A,
    danger: 0xDC2626,
    warning: 0xC97A06,
};

fn panel_tip(text: &'static str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |window, cx| gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
}

impl Render for FloatingSessionPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Sigue el tema del cliente en vivo (si se cambia durante la sesión, también).
        let dark = cx
            .try_global::<gpui_kit::component::Theme>()
            .map(|t| t.is_dark())
            .unwrap_or(self.dark);
        let p = if dark { PANEL_DARK } else { PANEL_LIGHT };
        let elapsed = self.started.elapsed().as_secs();
        let clock = session_clock(elapsed);

        if self.compact {
            // Mínima: logo con el LED en la esquina (verde = conectado, rojo = control en
            // pausa), un espacio y el tiempo en minutos:segundos.
            let pulse = elapsed % 2 == 0;
            let dot_col = if self.control_paused { 0xEF4444 } else { 0x2BE07A };
            return div()
                .id("panel-compact-tab")
                .size_full()
                .flex()
                .items_center()
                .gap(px(8.))
                .pl(px(6.))
                .pr(px(8.))
                // Oreja pegada al borde derecho: redondeada a la izquierda (arriba y abajo),
                // sin borde parcial, que en la curva se veía cortado.
                .rounded_l(px(8.))
                .overflow_hidden()
                .bg(rgb(0x2457D6))
                .text_color(rgb(0xFFFFFF))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0x3B7BFF)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.compact = false;
                    this.sync_window_size(cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(22.))
                        .rounded(px(6.))
                        .bg(rgb(0xFFFFFF))
                        .child(img(ImageSource::Render(self.logo.clone())).size(px(16.)).rounded(px(3.)))
                        .when(self.unread > 0, |b| {
                            b.child(
                                div()
                                    .absolute()
                                    .top(px(-4.))
                                    .right(px(-4.))
                                    .size(px(10.))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(rgb(0xFFFFFF))
                                    .bg(rgb(p.danger)),
                            )
                        })
                        // LED de estado sobre el logo, como en el ícono de la bandeja.
                        .child(
                            div()
                                .absolute()
                                .bottom(px(-3.))
                                .right(px(-3.))
                                .size(px(9.))
                                .rounded_full()
                                .border_1()
                                .border_color(rgb(0x2457D6))
                                .bg(rgb(dot_col))
                                .opacity(if pulse { 1.0 } else { 0.55 }),
                        ),
                )
                .child(div().text_xs().font_family("Consolas").whitespace_nowrap().child(clock.clone()));
        }

        // Botón de acción redondo (icono + tooltip), estilo de la barra de la sesión.
        let action = |id: &'static str, icon: IconName, label: &'static str, on: bool, on_color: u32| {
            div()
                .id(id)
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(40.))
                .rounded(px(11.))
                .cursor_pointer()
                .border_1()
                .border_color(rgb(if on { on_color } else { p.border }))
                .bg(rgb(if on { p.active } else { p.raised }))
                .text_color(rgb(if on { on_color } else { p.text }))
                .hover(move |s| s.border_color(rgb(on_color)))
                .child(Icon::new(icon).size(px(18.)))
                .tooltip(panel_tip(label))
        };

        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(42.))
            .pl(px(12.))
            .pr(px(6.))
            .border_b_1()
            .border_color(rgb(p.border))
            .child(img(ImageSource::Render(self.logo.clone())).size(px(20.)).rounded(px(5.)))
            .child(div().text_sm().font_semibold().child("AgentDesk"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .px(px(7.))
                    .py(px(2.))
                    .rounded_full()
                    .bg(rgb(p.raised))
                    .text_xs()
                    .text_color(rgb(p.success))
                    .child(div().size(px(6.)).rounded_full().bg(rgb(p.success)))
                    .child(div().font_family("Consolas").child(clock)),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("panel-compact-btn")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_color(rgb(p.muted))
                    .hover(|s| s.bg(rgb(p.raised)).text_color(rgb(p.text)))
                    .child(Icon::new(IconName::ChevronRight).size(px(16.)))
                    .tooltip(panel_tip("Minimizar al costado"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.compact = true;
                        this.sync_window_size(cx);
                        cx.notify();
                    })),
            );

        let (status_text, status_color) = if !self.allow_control {
            ("Solo ve tu pantalla", p.muted)
        } else if self.control_paused {
            ("Control en pausa", p.warning)
        } else {
            ("Puede usar el mouse y el teclado", p.muted)
        };
        let person = div()
            .flex()
            .items_center()
            .gap_3()
            .px(px(12.))
            .pt(px(12.))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(36.))
                    .rounded_full()
                    .bg(rgb(p.accent))
                    .text_color(rgb(0xFFFFFF))
                    .text_sm()
                    .font_semibold()
                    .child(self.initials()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(div().text_sm().font_semibold().truncate().child(self.caller_name.clone()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .text_xs()
                            .text_color(rgb(status_color))
                            .child(Icon::new(IconName::ShieldCheck).size(px(12.)).text_color(rgb(p.success)))
                            .child(status_text),
                    ),
            )
            .when(self.remote_voice, |d| {
                d.child(
                    div()
                        .id("panel-remote-voice")
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(26.))
                        .rounded_full()
                        .bg(rgb(p.active))
                        .text_color(rgb(p.success))
                        .child(Icon::new(IconName::Volume2).size(px(14.)))
                        .tooltip(panel_tip("El técnico tiene el micrófono abierto")),
                )
            });

        let chat_badge = self.unread;
        let actions = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(12.))
            .py(px(12.))
            .child(
                action("panel-chat-toggle", IconName::MessageSquare, "Chat", self.chat_open, p.accent)
                    .when(chat_badge > 0, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top(px(-5.))
                                .right(px(-5.))
                                .min_w(px(16.))
                                .h(px(16.))
                                .px(px(3.))
                                .rounded_full()
                                .bg(rgb(p.danger))
                                .text_color(rgb(0xFFFFFF))
                                .text_size(px(10.))
                                .font_semibold()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(chat_badge.to_string()),
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chat_open = !this.chat_open;
                        if this.chat_open {
                            this.unread = 0;
                        }
                        this.sync_window_size(cx);
                        cx.notify();
                    })),
            )
            .child(
                action(
                    "panel-mic",
                    if self.mic_on { IconName::Mic } else { IconName::MicOff },
                    if self.mic_on { "Cerrar micrófono" } else { "Hablar con el técnico (micrófono)" },
                    self.mic_on,
                    p.success,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mic_on = !this.mic_on;
                    let _ = this.cmd_tx.send(PanelCommand::Mic(this.mic_on));
                    cx.notify();
                })),
            )
            .child(
                action(
                    "panel-draw",
                    IconName::PenLine,
                    if self.drawing { "Dejar de dibujar" } else { "Dibujar en la pantalla" },
                    self.drawing,
                    p.accent,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.drawing = !this.drawing;
                    let _ = this.cmd_tx.send(PanelCommand::Draw(this.drawing));
                    this.sync_window_size(cx);
                    cx.notify();
                })),
            )
            .child(
                action("panel-clear-board", IconName::Eraser, "Borrar la pizarra", false, p.accent).on_click(
                    cx.listener(|this, _, _, cx| {
                        let _ = this.cmd_tx.send(PanelCommand::ClearBoard);
                        cx.notify();
                    }),
                ),
            )
            .child(
                action(
                    "panel-pointer",
                    IconName::MousePointer2,
                    if self.show_pointer { "Ocultar el puntero del técnico" } else { "Ver el puntero del técnico" },
                    self.show_pointer,
                    p.accent,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_pointer = !this.show_pointer;
                    let _ = this.cmd_tx.send(PanelCommand::ShowPointer(this.show_pointer));
                    cx.notify();
                })),
            )
            .when(self.allow_control, |d| {
                d.child(
                    action(
                        "panel-pause",
                        if self.control_paused { IconName::Play } else { IconName::Pause },
                        if self.control_paused { "Devolver el control" } else { "Pausar el control del técnico" },
                        self.control_paused,
                        p.warning,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.control_paused = !this.control_paused;
                        let _ = this.cmd_tx.send(PanelCommand::PauseControl(this.control_paused));
                        cx.notify();
                    })),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .id("panel-cut-btn")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(40.))
                    .rounded(px(11.))
                    .cursor_pointer()
                    .bg(rgb(p.danger))
                    .text_color(rgb(0xFFFFFF))
                    .hover(|s| s.opacity(0.88))
                    .child(Icon::new(IconName::PhoneOff).size(px(18.)))
                    .tooltip(panel_tip("Cortar la sesión"))
                    .on_click(cx.listener(|this, _, window, _| {
                        let _ = this.stop_tx.send(true);
                        window.remove_window();
                    })),
            );

        let toast = (!self.last_toast.is_empty()).then(|| {
            div()
                .mx(px(12.))
                .mb(px(10.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(8.))
                .bg(rgb(p.raised))
                .text_xs()
                .text_color(rgb(p.muted))
                .child(self.last_toast.clone())
        });

        let chat = self.chat_open.then(|| {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap_2()
                .px(px(12.))
                .pb(px(12.))
                .child(
                    div()
                        .id("panel-chat-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .p_2()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.raised))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .when(self.messages.is_empty(), |m| {
                            m.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_1()
                                    .py_4()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(Icon::new(IconName::MessageCircle).size(px(20.)))
                                    .child("Escribile al técnico"),
                            )
                        })
                        .children(self.messages.iter().map(|m| {
                            div().flex().w_full().when(m.mine, |d| d.justify_end()).child(
                                div()
                                    .max_w(px(220.))
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded(px(10.))
                                    .bg(rgb(if m.mine { p.accent } else { p.bg }))
                                    .text_color(rgb(if m.mine { 0xFFFFFF } else { p.text }))
                                    .text_xs()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.))
                                    .when(!m.mine, |d| {
                                        d.child(div().font_semibold().text_color(rgb(p.muted)).child(m.sender.clone()))
                                    })
                                    .child(m.text.clone()),
                            )
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(Input::new(&self.chat_input).flex_1())
                        .child(
                            div()
                                .id("panel-send-chat")
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .size(px(34.))
                                .rounded(px(9.))
                                .cursor_pointer()
                                .bg(rgb(p.accent))
                                .text_color(rgb(0xFFFFFF))
                                .hover(|s| s.opacity(0.9))
                                .child(Icon::new(IconName::Send).size(px(16.)))
                                .tooltip(panel_tip("Enviar"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.send_chat(window, cx);
                                })),
                        ),
                )
        });

        div()
            .id("floating-session-panel")
            .size_full()
            .flex()
            .flex_col()
            // Pegado a la esquina inferior derecha: solo se redondea la esquina libre.
            .rounded_tl(px(14.))
            .overflow_hidden()
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.bg))
            .text_color(rgb(p.text))
            .child(header)
            .child(person)
            .child(actions)
            .children(toast)
            .children(chat)
    }
}
