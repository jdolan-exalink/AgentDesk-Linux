//! Ventana de conexiones con pestañas: cada conexión abierta es una pestaña y se puede
//! desacoplar a su propia ventana. La ventana anfitriona maneja el bucle de eventos de
//! todas sus sesiones (antes cada visor tenía su ventana y su bucle).

use crate::ui::{tip, MONO};
use crate::ssh_term::SshTerm;
use crate::theme::Palette;
use crate::viewer::RemoteSession;
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::time::Duration;

/// Una pestaña: escritorio remoto (Windows) o terminal SSH (servidor Linux).
#[derive(Clone)]
pub enum Tab {
    Remote(Entity<RemoteSession>),
    Ssh(Entity<SshTerm>),
}

impl Tab {
    fn label(&self, cx: &App) -> String {
        match self {
            Tab::Remote(t) => t.read(cx).label().to_string(),
            Tab::Ssh(t) => t.read(cx).label(),
        }
    }
    fn is_live(&self, cx: &App) -> bool {
        match self {
            Tab::Remote(t) => t.read(cx).is_live(),
            Tab::Ssh(t) => t.read(cx).is_live(),
        }
    }
    fn unread(&self, cx: &App) -> usize {
        match self {
            Tab::Remote(t) => t.read(cx).unread_chat() as usize,
            Tab::Ssh(_) => 0,
        }
    }
    fn is_closed(&self, cx: &App) -> bool {
        match self {
            Tab::Remote(t) => t.read(cx).is_closed(),
            Tab::Ssh(t) => t.read(cx).is_closed(),
        }
    }
    fn finish(&self, cx: &mut App) {
        match self {
            Tab::Remote(t) => t.update(cx, |s, _| s.finish_session(false)),
            Tab::Ssh(t) => t.update(cx, |s, _| s.finish()),
        }
    }
    fn palette(&self, cx: &App) -> Palette {
        match self {
            Tab::Remote(t) => t.read(cx).palette_pub(),
            Tab::Ssh(t) => t.read(cx).palette(),
        }
    }
    fn is_ssh(&self) -> bool {
        matches!(self, Tab::Ssh(_))
    }
    fn element(&self) -> AnyElement {
        match self {
            Tab::Remote(t) => t.clone().into_any_element(),
            Tab::Ssh(t) => t.clone().into_any_element(),
        }
    }
}

pub struct SessionTabs {
    tabs: Vec<Tab>,
    active: usize,
    /// La ventana principal de pestañas (las nuevas conexiones se abren acá).
    pub primary: bool,
    last_title: String,
}

impl SessionTabs {
    pub fn new(tabs: Vec<Tab>, primary: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Un solo bucle por ventana: procesa los eventos de todas las pestañas.
        let weak = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| loop {
                cx.background_executor().timer(Duration::from_millis(8)).await;
                let keep = cx
                    .update(|window, cx| {
                        let Some(host) = weak.upgrade() else { return false };
                        host.update(cx, |this, cx| this.tick(window, cx))
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            })
            .detach();
        Self { tabs, active: 0, primary, last_title: String::new() }
    }

    pub fn add(&mut self, view: Tab, cx: &mut Context<Self>) {
        self.tabs.push(view);
        self.active = self.tabs.len() - 1;
        cx.notify();
    }

    /// Pestaña de conexión remota activa que cumple `pred`, si hay.
    pub fn find_remote(&self, cx: &App, pred: &dyn Fn(&RemoteSession) -> bool) -> Option<usize> {
        self.tabs.iter().position(|t| match t {
            Tab::Remote(r) => {
                let s = r.read(cx);
                // Una pestaña congelada no cuenta: la reemplaza la conexión nueva.
                s.is_active() && !s.is_stale() && pred(s)
            }
            _ => false,
        })
    }

    /// Muestra un aviso (toast) en la pestaña remota `idx`.
    pub fn notify_remote(&mut self, idx: usize, text: String, cx: &mut Context<Self>) {
        if let Some(Tab::Remote(r)) = self.tabs.get(idx) {
            r.update(cx, |s, cx| {
                s.show_notice(text);
                cx.notify();
            });
        }
    }

    /// Cierra las pestañas remotas ya cortadas que cumplen `pred` (se reemplazan por la nueva).
    pub fn drop_ended_remote(&mut self, cx: &mut Context<Self>, pred: &dyn Fn(&RemoteSession) -> bool) {
        for t in &self.tabs {
            if let Tab::Remote(r) = t {
                let dead = {
                    let s = r.read(cx);
                    !s.is_closed() && (!s.is_active() || s.is_stale()) && pred(s)
                };
                if dead {
                    r.update(cx, |s, _| s.finish_session(false));
                }
            }
        }
    }

    /// Cierra las demás pestañas remotas del mismo equipo que `keep` (una sola por equipo:
    /// si dos conexiones se cruzaron, gana la más nueva).
    pub fn drop_other_remote(
        &mut self,
        keep: EntityId,
        cx: &mut Context<Self>,
        pred: &dyn Fn(&RemoteSession) -> bool,
    ) {
        for t in &self.tabs {
            if let Tab::Remote(r) = t {
                if r.entity_id() == keep {
                    continue;
                }
                let dup = {
                    let s = r.read(cx);
                    !s.is_closed() && pred(s)
                };
                if dup {
                    r.update(cx, |s, _| s.finish_session(false));
                }
            }
        }
    }

    pub fn select(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.tabs.len() {
            self.active = idx;
            cx.notify();
        }
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// Cierra todas las sesiones (cerrar la ventana termina sus conexiones).
    pub fn finish_all(&mut self, cx: &mut Context<Self>) {
        for t in self.tabs.clone() {
            t.finish(cx);
        }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        for t in self.tabs.clone() {
            if let Tab::Remote(t) = t {
                t.update(cx, |s, cx| s.drain_events(window, cx));
            }
        }
        // Sesiones cerradas (Desconectar en la barra, o terminó del otro lado y se cerró).
        let before = self.tabs.len();
        self.tabs.retain(|t| !t.is_closed(cx));
        if self.tabs.len() != before {
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
            cx.notify();
        }
        if self.tabs.is_empty() {
            window.remove_window();
            return false;
        }
        let title = format!("{} — AgentDesk", self.tabs[self.active].label(cx));
        if title != self.last_title {
            window.set_window_title(&title);
            self.last_title = title;
        }
        true
    }

    fn close_tab(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(t) = self.tabs.get(idx).cloned() {
            t.finish(cx);
        }
    }

    /// Saca la pestaña a una ventana propia.
    fn detach(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 || idx >= self.tabs.len() {
            return;
        }
        let view = self.tabs.remove(idx);
        self.active = self.active.min(self.tabs.len() - 1);
        let b = window.bounds();
        let origin = point(b.origin.x + px(48.), b.origin.y + px(48.));
        open_tabs_window(vec![view], false, Some(Bounds { origin, size: b.size }), cx);
        cx.notify();
    }
}

/// Abre una ventana de pestañas con estas sesiones ya creadas.
pub fn open_tabs_window(
    tabs: Vec<Tab>,
    primary: bool,
    bounds: Option<Bounds<Pixels>>,
    cx: &mut App,
) -> Option<WindowHandle<SessionTabs>> {
    let label = tabs.first().map(|t| t.label(cx)).unwrap_or_default();
    open_session_window(primary, bounds, label, cx, move |_, _| tabs)
}

/// Abre una ventana de pestañas y crea dentro las sesiones con `make`.
pub fn open_session_window(
    primary: bool,
    bounds: Option<Bounds<Pixels>>,
    label: String,
    cx: &mut App,
    make: impl FnOnce(&mut Window, &mut App) -> Vec<Tab> + 'static,
) -> Option<WindowHandle<SessionTabs>> {
    let title = format!("{label} — AgentDesk");
    let mut make = Some(make);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds.unwrap_or(Bounds {
                origin: point(px(100.), px(70.)),
                size: size(px(1340.), px(840.)),
            }))),
            titlebar: Some(TitlebarOptions { title: Some(title.clone().into()), ..Default::default() }),
            ..Default::default()
        },
        move |window, cx| {
            #[cfg(windows)]
            let _ = crate::apply_win32_window_branding(window, &title);
            let tabs = (make.take().expect("una sola vez"))(window, cx);
            let host = cx.new(|cx| SessionTabs::new(tabs, primary, window, cx));
            // Cerrar la ventana con la X termina todas sus conexiones.
            let weak = host.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                let _ = weak.update(cx, |this, cx| this.finish_all(cx));
                true
            });
            host
        },
    )
    .ok()
}

impl Render for SessionTabs {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(active) = self.tabs.get(self.active).cloned() else {
            return div().size_full().bg(rgb(0x090B0E));
        };
        let p = active.palette(cx);
        let multi = self.tabs.len() > 1;
        let mut strip = div()
            .id("session-tab-strip")
            .flex()
            .flex_none()
            .items_end()
            .gap(px(2.))
            .h(px(34.))
            .px(px(8.))
            .bg(rgb(0x0B0E14))
            .border_b_1()
            .border_color(rgb(0x1E2430))
            .overflow_x_scroll();
        for (i, t) in self.tabs.iter().enumerate() {
            let on = i == self.active;
            let label = t.label(cx);
            let (live, unread, ssh) = (t.is_live(cx), t.unread(cx), t.is_ssh());
            strip = strip.child(
                div()
                    .id(SharedString::from(format!("stab-{i}")))
                    .group(SharedString::from(format!("stabg-{i}")))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .h(px(28.))
                    .max_w(px(240.))
                    .pl(px(10.))
                    .pr(px(4.))
                    .rounded_t(px(8.))
                    .cursor_pointer()
                    .text_xs()
                    .bg(rgb(if on { 0x151A24 } else { 0x0B0E14 }))
                    .text_color(rgb(if on { 0xE9ECF2 } else { 0x8C95A8 }))
                    .hover(|s| s.text_color(rgb(0xE9ECF2)))
                    .when(on, |d| d.border_t_2().border_color(rgb(p.accent)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active = i;
                        cx.notify();
                    }))
                    .child(div().flex_none().size(px(7.)).rounded_full().bg(rgb(if live { p.success } else { p.warning })))
                    .when(ssh, |d| d.child(Icon::new(IconName::SquareTerminal).size(px(12.))))
                    .child(div().min_w_0().truncate().child(label))
                    .when(unread > 0, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .px(px(5.))
                                .rounded_full()
                                .bg(rgb(0xEF4444))
                                .text_color(rgb(0xFFFFFF))
                                .text_size(px(10.))
                                .font_family(MONO)
                                .child(unread.to_string()),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("stab-pop-{i}")))
                            .flex_none()
                            .p(px(3.))
                            .rounded(px(5.))
                            .text_color(rgb(0x8C95A8))
                            .hover(|s| s.bg(rgb(0x222838)).text_color(rgb(0xE9ECF2)))
                            .tooltip(tip("Abrir en otra ventana"))
                            .child(Icon::new(IconName::ExternalLink).size(px(12.)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.detach(i, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("stab-x-{i}")))
                            .flex_none()
                            .p(px(3.))
                            .rounded(px(5.))
                            .text_color(rgb(0x8C95A8))
                            .hover(|s| s.bg(rgb(0x3A1D22)).text_color(rgb(0xFF6B6B)))
                            .tooltip(tip("Desconectar"))
                            .child(Icon::new(IconName::X).size(px(12.)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_tab(i, cx);
                            })),
                    ),
            );
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x090B0E))
            .when(multi, |d| d.child(strip))
            .child(div().flex_1().min_h_0().child(active.element()))
    }
}
