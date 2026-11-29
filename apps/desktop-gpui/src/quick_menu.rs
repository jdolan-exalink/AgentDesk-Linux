//! Desplegable del cuadro "Conectar a otro equipo": al hacer clic muestra las últimas
//! conexiones y los equipos gestionados (nombre, ID y punto de en línea); al escribir
//! filtra por nombre o por ID. Elegir una fila completa el ID (Enter o la flecha conectan).

use crate::config::normalize_conn_code;
use crate::theme::Palette;
use crate::ui::*;
use crate::Client;
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

/// Filas como máximo en el desplegable.
const MAX_ROWS: usize = 8;

#[derive(Clone)]
pub struct QuickCandidate {
    pub name: String,
    pub code: String,
    /// `None` si el equipo no está en la libreta (no sabemos su estado).
    pub online: Option<bool>,
    pub recent: bool,
    pub icon: Icon,
}

/// Une historial (primero, por recencia) y equipos gestionados, sin repetir IDs, y filtra
/// por nombre (sin mayúsculas) o por dígitos del ID.
pub fn quick_candidates(client: &Client, query: &str) -> Vec<QuickCandidate> {
    let q = query.trim().to_lowercase();
    let q_digits = normalize_conn_code(&q);
    let matches = |name: &str, code: &str| {
        q.is_empty()
            || name.to_lowercase().contains(&q)
            || (!q_digits.is_empty() && normalize_conn_code(code).contains(&q_digits))
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for h in &client.cfg.connection_history {
        let norm = normalize_conn_code(&h.connection_id);
        if norm.is_empty() || !seen.insert(norm.clone()) {
            continue;
        }
        let dev = client.devices.iter().find(|d| normalize_conn_code(&d.public_code) == norm);
        let name = dev.map(|d| d.hostname.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| h.hostname.clone());
        if !matches(&name, &h.connection_id) {
            continue;
        }
        out.push(QuickCandidate {
            name,
            code: h.connection_id.clone(),
            online: dev.map(|d| d.status.to_lowercase().contains("online")),
            recent: true,
            icon: dev
                .map(|d| crate::os_icons::device_os_icon(&d.icon_kind, &d.os_name, &d.kind))
                .unwrap_or_else(|| crate::os_icons::device_os_icon("", "windows", "desktop")),
        });
    }
    // Equipos de la libreta: en línea primero.
    let mut devs: Vec<_> = client.devices.iter().collect();
    devs.sort_by_key(|d| !d.status.to_lowercase().contains("online"));
    for d in devs {
        let norm = normalize_conn_code(&d.public_code);
        if norm.is_empty() || !seen.insert(norm) || !matches(&d.hostname, &d.public_code) {
            continue;
        }
        out.push(QuickCandidate {
            name: d.hostname.clone(),
            code: d.public_code.clone(),
            online: Some(d.status.to_lowercase().contains("online")),
            recent: false,
            icon: crate::os_icons::device_os_icon(&d.icon_kind, &d.os_name, &d.kind),
        });
    }
    out.truncate(MAX_ROWS);
    out
}

impl Client {
    /// Abre/cierra el desplegable según el foco y lo que se escribe en el cuadro del ID.
    pub(crate) fn bind_quick_id_menu(
        &self,
        input: &Entity<gpui_kit::component::input::InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe_in(input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::Focus => {
                this.quick_menu_open = true;
                this.quick_menu_sel = None;
                cx.notify();
            }
            InputEvent::Change => {
                if std::mem::take(&mut this.quick_menu_skip_change) {
                    return;
                }
                this.quick_menu_open = true;
                this.quick_menu_sel = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                this.quick_menu_open = false;
                cx.notify();
            }
            InputEvent::Blur => {}
        })
        .detach();
    }

    fn pick_quick_candidate(&mut self, code: String, window: &mut Window, cx: &mut Context<Self>) {
        self.quick_menu_open = false;
        self.quick_menu_skip_change = true;
        let shown = group_id(&code);
        self.quick_id.update(cx, |st, cx| {
            st.set_value(shown, window, cx);
            st.focus(window, cx);
        });
        cx.notify();
    }

    /// Mueve la selección con las flechas; Enter con selección completa el ID.
    pub(crate) fn quick_menu_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.quick_menu_open {
            return false;
        }
        let query = self.quick_id.read(cx).value().to_string();
        let list = quick_candidates(self, &query);
        match key {
            "escape" => {
                self.quick_menu_open = false;
                cx.notify();
                true
            }
            "down" if !list.is_empty() => {
                self.quick_menu_sel = Some(self.quick_menu_sel.map_or(0, |i| (i + 1) % list.len()));
                cx.notify();
                true
            }
            "up" if !list.is_empty() => {
                self.quick_menu_sel = Some(self.quick_menu_sel.map_or(list.len() - 1, |i| (i + list.len() - 1) % list.len()));
                cx.notify();
                true
            }
            "enter" => {
                if let Some(c) = self.quick_menu_sel.and_then(|i| list.get(i)).cloned() {
                    self.pick_quick_candidate(c.code, window, cx);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// El desplegable, flotando debajo del cuadro del ID (`None` si está cerrado o vacío).
    pub(crate) fn render_quick_menu(&mut self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.quick_menu_open {
            return None;
        }
        let query = self.quick_id.read(cx).value().to_string();
        let list = quick_candidates(self, &query);
        let sel = self.quick_menu_sel;
        let body = if list.is_empty() {
            div()
                .px(px(12.))
                .py(px(10.))
                .text_sm()
                .text_color(rgb(p.muted))
                .child(if query.trim().is_empty() {
                    "Todavía no hay conexiones recientes."
                } else {
                    "Ningún equipo coincide. Enter conecta a ese ID."
                })
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .children(list.into_iter().enumerate().map(|(i, c)| {
                    let code = c.code.clone();
                    div()
                        .id(SharedString::from(format!("quick-menu-{i}")))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .h(px(44.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .when(sel == Some(i), |d| d.bg(rgb(p.active)))
                        .hover(|s| s.bg(rgb(p.raised)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.pick_quick_candidate(code.clone(), window, cx);
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .size(px(30.))
                                .rounded(px(8.))
                                .bg(rgb(p.raised))
                                .text_color(rgb(p.muted))
                                .child(c.icon.size(px(15.))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .font_semibold()
                                .text_color(rgb(p.text))
                                .truncate()
                                .child(c.name),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(6.))
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .when(c.recent, |d| d.child(Icon::new(IconName::Clock).size(px(12.)).text_color(rgb(p.faint))))
                                .child(div().font_family(MONO).child(group_id(&c.code)))
                                .child(dot(match c.online {
                                    Some(true) => p.success,
                                    _ => p.faint,
                                })),
                        )
                }))
                .into_any_element()
        };
        Some(
            deferred(
                anchored().snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id("quick-menu")
                        .occlude()
                        .mt(px(6.))
                        .w(px(440.))
                        .p(px(4.))
                        .rounded(px(12.))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.panel))
                        .shadow_lg()
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.quick_menu_open = false;
                            cx.notify();
                        }))
                        .child(body),
                ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    #[::core::prelude::v1::test]
    fn digits_filter_matches_spaced_ids() {
        let code = "123 456 789";
        let q = crate::config::normalize_conn_code("4567");
        assert!(crate::config::normalize_conn_code(code).contains(&q));
    }
}
