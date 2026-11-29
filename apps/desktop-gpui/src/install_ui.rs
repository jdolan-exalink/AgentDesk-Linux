//! Ajustes → "Acceso desatendido": instalar AgentDesk en este equipo (servicio estilo
//! TeamViewer) o desinstalarlo. La lógica vive en `winsvc::install`.

use crate::theme::Palette;
use crate::{action_button, subtle_button, winsvc, Client};
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::sync::atomic::Ordering;

impl Client {
    pub fn render_unattended_install(&mut self, p: Palette, cx: &mut Context<Self>) -> Div {
        let installed = winsvc::service_installed_cached();
        let here = winsvc::running_installed();
        let busy = winsvc::INSTALL_BUSY.load(Ordering::Relaxed);
        let (icon, title, desc) = if installed {
            (
                IconName::ShieldCheck,
                "Instalado en este equipo",
                "El servicio systemd AgentDesk atiende las conexiones en segundo plano para soporte desatendido.",
            )
        } else {
            (
                IconName::Download,
                "Instalar en este equipo",
                "Pide permiso de administrador una vez (Polkit). Instala AgentDesk en /opt/agentdesk con un servicio systemd para soporte desatendido.",
            )
        };
        let right = if busy {
            div().text_xs().text_color(rgb(p.muted)).child("Esperando permiso de administrador…")
        } else if installed {
            div().flex().items_center().gap_2().when(!here, |d| {
                d.child(
                    subtle_button("Abrir la copia instalada", "open-installed", p)
                        .id("open-installed")
                        .on_click(cx.listener(|this, _, _, _| {
                            let _ = this.cfg.save(&this.config_path);
                            winsvc::install::launch_installed_and_exit();
                        })),
                )
            })
            .child(
                subtle_button("Desinstalar", "uninstall-agentdesk", p)
                    .id("uninstall-agentdesk")
                    .on_click(cx.listener(|this, _, _, cx| this.start_uninstall(cx))),
            )
        } else {
            div().child(
                action_button("Instalar en este equipo", "install-agentdesk", p)
                    .id("install-agentdesk")
                    .on_click(cx.listener(|this, _, _, cx| this.start_install(cx))),
            )
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .py_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .flex_1()
                    .child(Icon::new(icon).size(px(18.)).text_color(rgb(if installed { p.accent } else { p.muted })))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .child(div().text_sm().font_semibold().child(title))
                            .child(div().text_xs().text_color(rgb(p.muted)).child(desc)),
                    ),
            )
            .child(right)
    }

    fn start_install(&mut self, cx: &mut Context<Self>) {
        if winsvc::INSTALL_BUSY.swap(true, Ordering::AcqRel) {
            return;
        }
        let server = self.base_url(cx);
        let owner = self.cfg.owner_email.clone();
        let _ = self.cfg.save(&self.config_path);
        self.server_status = "Instalando AgentDesk… aceptá el permiso de administrador".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { winsvc::install::install_from_ui(&server, &owner) })
                .await;
            winsvc::INSTALL_BUSY.store(false, Ordering::Release);
            this.update(cx, |this, cx| {
                match res {
                    // Pasar a la copia instalada (usa el servicio para el ID y la contraseña).
                    Ok(()) => winsvc::install::launch_installed_and_exit(),
                    Err(e) => this.server_status = e,
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn start_uninstall(&mut self, cx: &mut Context<Self>) {
        if winsvc::INSTALL_BUSY.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.cfg.save(&self.config_path);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { winsvc::install::uninstall_from_ui() })
                .await;
            winsvc::INSTALL_BUSY.store(false, Ordering::Release);
            this.update(cx, |this, cx| {
                match res {
                    // Si esta UI corría desde Program Files ya no existe: cerrar.
                    Ok(()) if winsvc::running_installed() => std::process::exit(0),
                    Ok(()) => {
                        this.server_status = "AgentDesk se desinstaló de este equipo".into();
                        this.restart_host(cx);
                    }
                    Err(e) => this.server_status = e,
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
