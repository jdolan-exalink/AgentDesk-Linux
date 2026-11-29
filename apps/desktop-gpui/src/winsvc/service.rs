//! Demonio `systemd` (`agentdesk --service`) y servidor de socket Unix `/run/agentdesk/service.sock`.

use super::{installed_exe, PipeRequest, PipeStatus, ServiceConfig, SOCKET_PATH};
use crate::host::{
    generate_access_password, set_current_access_pw, start_embedded_host, HostEvent,
};
use agentdesk_protocol::{RotatePasswordRequest, SetPersonalPasswordRequest};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

struct ServiceRuntimeState {
    status: PipeStatus,
    device_token: String,
}

pub fn dispatch() {
    super::set_service_mode();
    let cfg = ServiceConfig::load().unwrap_or_else(|| ServiceConfig {
        server_url: "https://agentdesk.dolan.com.ar".into(),
        owner_email: String::new(),
    });
    let owner = (!cfg.owner_email.trim().is_empty()).then(|| cfg.owner_email.clone());

    let initial_pw = generate_access_password();
    let state = Arc::new(Mutex::new(ServiceRuntimeState {
        status: PipeStatus {
            password: initial_pw.clone(),
            status: "Iniciando servicio…".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            ..Default::default()
        },
        device_token: String::new(),
    }));

    let (ev_tx, ev_rx) = mpsc::channel::<HostEvent>();
    let server_url = cfg.server_url.trim_end_matches('/').to_string();
    let _host_stop = start_embedded_host(server_url.clone(), initial_pw, owner, ev_tx);

    // Consumir eventos del host y reflejarlos en PipeStatus.
    let st_ev = state.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = ev_rx.recv() {
            let mut g = st_ev.lock().unwrap_or_else(|e| e.into_inner());
            match ev {
                HostEvent::Status(s) => g.status.status = s,
                HostEvent::Registered {
                    device_id,
                    connection_id,
                    device_token,
                    password,
                } => {
                    g.status.device_id = Some(device_id);
                    g.status.connection_id = connection_id;
                    g.status.password = password;
                    if !device_token.is_empty() {
                        g.device_token = device_token;
                    }
                    g.status.status = "Listo".into();
                }
                HostEvent::PasswordRotated(pw) => g.status.password = pw,
                HostEvent::IncomingStarted { .. } => g.status.in_session = true,
                HostEvent::IncomingEnded => g.status.in_session = false,
                _ => {}
            }
        }
    });

    if let Some(parent) = Path::new(SOCKET_PATH).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(SOCKET_PATH);
    let listener = match UnixListener::bind(SOCKET_PATH) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("agentdesk --service: no se pudo abrir {SOCKET_PATH}: {e}");
            return;
        }
    };
    let _ = std::fs::set_permissions(SOCKET_PATH, std::fs::Permissions::from_mode(0o666));

    for conn in listener.incoming() {
        let Ok(mut stream) = conn else { continue };
        let state = state.clone();
        let server_url = server_url.clone();
        std::thread::spawn(move || {
            let mut line = String::new();
            let Ok(mut reader) = stream.try_clone().map(BufReader::new) else {
                return;
            };
            if reader.read_line(&mut line).is_err() {
                return;
            }
            let reply = match serde_json::from_str::<PipeRequest>(line.trim()) {
                Ok(PipeRequest::Status) => {
                    state.lock().unwrap_or_else(|e| e.into_inner()).status.clone()
                }
                Ok(PipeRequest::Rotate) => {
                    let (did, tok, mut st) = {
                        let g = state.lock().unwrap_or_else(|e| e.into_inner());
                        (g.status.device_id, g.device_token.clone(), g.status.clone())
                    };
                    if let (Some(did), false) = (did, tok.is_empty()) {
                        let npw = generate_access_password();
                        match rotate_blocking(&server_url, did, &tok, &npw) {
                            Ok(()) => {
                                set_current_access_pw(&npw);
                                st.password = npw.clone();
                                state.lock().unwrap_or_else(|e| e.into_inner()).status.password = npw;
                            }
                            Err(e) => st.error = Some(e),
                        }
                    } else {
                        st.error = Some("Aún sin registrar en el servidor".into());
                    }
                    st
                }
                Ok(PipeRequest::PersonalPassword { password }) => {
                    let (did, tok, mut st) = {
                        let g = state.lock().unwrap_or_else(|e| e.into_inner());
                        (g.status.device_id, g.device_token.clone(), g.status.clone())
                    };
                    if let (Some(did), false) = (did, tok.is_empty()) {
                        match set_personal_pw_blocking(&server_url, did, &tok, password) {
                            Ok(()) => st.message = Some("Contraseña fija actualizada".into()),
                            Err(e) => st.error = Some(e),
                        }
                    } else {
                        st.error = Some("Aún sin registrar en el servidor".into());
                    }
                    st
                }
                Ok(PipeRequest::Update) => {
                    let mut st = state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .status
                        .clone();
                    match crate::updater::fetch_update(&server_url) {
                        Ok(Some(info)) => {
                            let progress = std::sync::atomic::AtomicU64::new(0);
                            match crate::updater::download_verified(&server_url, &info, &progress) {
                                Ok(new_bin) => {
                                    let exe = installed_exe();
                                    match crate::updater::swap_in(&exe, &new_bin) {
                                        Ok(()) => {
                                            st.message =
                                                Some("Actualizado; reiniciando servicio".into());
                                            let _ = writeln!(
                                                stream,
                                                "{}",
                                                serde_json::to_string(&st).unwrap_or_default()
                                            );
                                            std::process::exit(0);
                                        }
                                        Err(_) => {
                                            st.error = Some(
                                                "No se pudo reemplazar el binario del servicio"
                                                    .into(),
                                            )
                                        }
                                    }
                                }
                                Err(e) => st.error = Some(e),
                            }
                        }
                        Ok(None) => st.message = Some("Ya está actualizado".into()),
                        Err(e) => st.error = Some(e),
                    }
                    st
                }
                Err(e) => PipeStatus {
                    error: Some(format!("Pedido inválido: {e}")),
                    ..Default::default()
                },
            };
            if let Ok(json) = serde_json::to_string(&reply) {
                let _ = writeln!(stream, "{json}");
            }
        });
    }
}

fn rotate_blocking(
    base: &str,
    device_id: Uuid,
    device_token: &str,
    new_password: &str,
) -> Result<(), String> {
    let resp = reqwest::blocking::Client::new()
        .post(format!("{base}/api/v1/clients/password"))
        .header("x-device-token", device_token)
        .json(&RotatePasswordRequest {
            device_id,
            new_password: new_password.to_string(),
        })
        .send()
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    Ok(())
}

fn set_personal_pw_blocking(
    base: &str,
    device_id: Uuid,
    device_token: &str,
    personal_password: Option<String>,
) -> Result<(), String> {
    let resp = reqwest::blocking::Client::new()
        .post(format!("{base}/api/v1/clients/personal-password"))
        .header("x-device-token", device_token)
        .json(&SetPersonalPasswordRequest {
            device_id,
            personal_password,
        })
        .send()
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    Ok(())
}
