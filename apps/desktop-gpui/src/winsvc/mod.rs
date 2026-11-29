//! Acceso desatendido en Linux (`systemd` + socket Unix `/run/agentdesk/service.sock`).
//!
//! Se mantiene el nombre de módulo `winsvc` para conservar compatibilidad 1:1 con las rutas
//! de `main.rs`, `host.rs`, `pages.rs`, `install_ui.rs` y `updater.rs`.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use uuid::Uuid;

pub mod install;
pub mod service;

pub const SERVICE_NAME: &str = "agentdesk.service";
pub const UNIT_PATH: &str = "/etc/systemd/system/agentdesk.service";
pub const SOCKET_PATH: &str = "/run/agentdesk/service.sock";
pub const INSTALLED_BIN_NAME: &str = "agentdesk";

static SERVICE_MODE: AtomicBool = AtomicBool::new(false);

/// Este proceso es el demonio de sistema (`--service`).
pub fn in_service() -> bool {
    SERVICE_MODE.load(Ordering::Relaxed)
}

pub(crate) fn set_service_mode() {
    SERVICE_MODE.store(true, Ordering::Relaxed);
}

/// `/opt/agentdesk`
pub fn install_dir() -> PathBuf {
    PathBuf::from("/opt/agentdesk")
}

pub fn installed_exe() -> PathBuf {
    install_dir().join(INSTALLED_BIN_NAME)
}

/// `/etc/agentdesk`: datos del servicio (identidad con permisos `0600` solo root).
pub fn data_dir() -> PathBuf {
    PathBuf::from("/etc/agentdesk")
}

pub fn service_identity_path() -> PathBuf {
    data_dir().join("device_identity.key")
}

pub fn service_config_path() -> PathBuf {
    data_dir().join("service.json")
}

/// Lo que el servicio necesita saber del usuario que lo instaló.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServiceConfig {
    pub server_url: String,
    #[serde(default)]
    pub owner_email: String,
}

impl ServiceConfig {
    pub fn load() -> Option<Self> {
        let raw = std::fs::read(service_config_path()).ok()?;
        serde_json::from_slice(&raw).ok()
    }
}

/// Este binario corre desde `/opt/agentdesk/agentdesk`.
pub fn running_installed() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let canon_exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let canon_inst = std::fs::canonicalize(installed_exe()).unwrap_or_else(|_| installed_exe());
    canon_exe == canon_inst
}

/// Pedidos de la UI al servicio (una línea JSON por conexión, una respuesta).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum PipeRequest {
    Status,
    /// Nueva contraseña aleatoria.
    Rotate,
    /// Fija (Some) o borra (None) la contraseña personal del equipo.
    PersonalPassword { password: Option<String> },
    /// Buscar, verificar e instalar la versión nueva.
    Update,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PipeStatus {
    pub device_id: Option<Uuid>,
    pub connection_id: String,
    pub password: String,
    pub status: String,
    pub in_session: bool,
    pub version: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

/// Cliente del socket Unix `/run/agentdesk/service.sock`.
pub fn pipe_call(req: &PipeRequest) -> Result<PipeStatus, String> {
    let mut stream = UnixStream::connect(SOCKET_PATH).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut resp = String::new();
    BufReader::new(stream)
        .read_line(&mut resp)
        .map_err(|e| e.to_string())?;
    serde_json::from_str(resp.trim()).map_err(|e| e.to_string())
}

/// El servicio systemd está instalado en este equipo.
pub fn service_installed() -> bool {
    std::path::Path::new(UNIT_PATH).exists()
}

/// La UI no debe abrir su propio host: el servicio es el host del equipo.
pub fn ui_should_use_service() -> bool {
    !in_service() && service_installed()
}

/// Sesión entrante: en Linux corre dentro del proceso (o servicio en fase 4 con session-helper).
pub async fn run_session(
    caller_name: String,
    relay_url: String,
    allow_control: bool,
    local_label: String,
    tx: std::sync::mpsc::Sender<crate::host::HostEvent>,
    stop_rx: tokio::sync::watch::Receiver<bool>,
    chat_rx: tokio::sync::mpsc::UnboundedReceiver<crate::session_panel::PanelCommand>,
) -> anyhow::Result<()> {
    let _ = caller_name;
    crate::host::run_incoming_host_session(
        relay_url,
        allow_control,
        local_label,
        tx,
        stop_rx,
        chat_rx,
    )
    .await
}

/// UI con el servicio instalado: consulta ID, contraseña y estado cada 2 s por socket Unix.
pub fn start_service_poller(
    tx: std::sync::mpsc::Sender<crate::host::HostEvent>,
) -> tokio::sync::watch::Sender<bool> {
    use crate::host::HostEvent;
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    std::thread::spawn(move || {
        let mut last: Option<PipeStatus> = None;
        let mut failures = 0u32;
        while !*stop_rx.borrow() {
            match pipe_call(&PipeRequest::Status) {
                Ok(st) => {
                    failures = 0;
                    if last.as_ref() != Some(&st) {
                        if let Some(did) = st.device_id {
                            let changed_ids = last.as_ref().map_or(true, |l| {
                                l.device_id != st.device_id
                                    || l.connection_id != st.connection_id
                                    || l.password != st.password
                            });
                            if changed_ids && !st.connection_id.is_empty() {
                                let _ = tx.send(HostEvent::Registered {
                                    device_id: did,
                                    connection_id: st.connection_id.clone(),
                                    device_token: String::new(),
                                    password: st.password.clone(),
                                });
                            }
                        }
                        let _ = tx.send(HostEvent::Status(format!("{} · servicio", st.status)));
                        last = Some(st);
                    }
                }
                Err(e) => {
                    failures += 1;
                    if failures == 3 {
                        let _ = tx.send(HostEvent::Status(format!(
                            "El servicio AgentDesk no responde ({e}). Reintentando…"
                        )));
                        last = None;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
    stop_tx
}

/// Instalación en curso desde la UI (botón deshabilitado).
pub static INSTALL_BUSY: AtomicBool = AtomicBool::new(false);

/// `service_installed()` cacheado 3 s (se consulta al dibujar Ajustes).
pub fn service_installed_cached() -> bool {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<(std::time::Instant, bool)>> = Mutex::new(None);
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, v)) = *g {
        if t.elapsed() < std::time::Duration::from_secs(3) {
            return v;
        }
    }
    let v = service_installed();
    *g = Some((std::time::Instant::now(), v));
    v
}

/// Instalar en este equipo (Ajustes). Se puede apagar con AGENTDESK_INSTALLER=0.
pub fn installer_enabled() -> bool {
    !std::env::var("AGENTDESK_INSTALLER").is_ok_and(|v| v == "0")
}
