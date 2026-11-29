//! Terminal SSH integrada: una pestaña de la ventana de conexiones con un
//! emulador xterm (alacritty_terminal) dibujado por GPUI y un cliente SSH
//! (russh) que viaja por el túnel del relay de AgentDesk hacia el agente del
//! servidor Linux. Copiar al seleccionar, pegar con clic derecho o
//! Ctrl+Shift+V, rueda para el historial y el copiloto IA flotante.

use crate::theme::{Palette, DARK, LIGHT};
use crate::ui::*;
use agentdesk_protocol::SshTunnelResponse;
use alacritty_terminal::event::{Event as TermEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as TPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config as TermConfig, TermMode};
use alacritty_terminal::vte::ansi::{Color as TColor, NamedColor, Processor, Rgb};
use alacritty_terminal::Term;
use futures_util::{SinkExt, StreamExt};
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

const FONT_SIZE: f32 = 14.;
const LINE_H: f32 = 19.;

/// Datos para abrir la pestaña.
#[derive(Clone)]
pub struct SshLaunch {
    pub device_id: Uuid,
    pub hostname: String,
    pub public_code: String,
    pub user: String,
    pub device_password: Option<String>,
    pub server_url: String,
    pub auth_token: String,
    pub dark: bool,
    /// Huella SSH guardada de este servidor (TOFU).
    pub known_fingerprint: Option<String>,
    /// Se guarda la huella la primera vez que se conecta.
    pub on_fingerprint: Arc<dyn Fn(String, String) + Send + Sync>,
    /// Contraseña de la cuenta Linux ya conocida (guardada o escrita en el diálogo).
    pub password: Option<String>,
    /// La contraseña escrita viene marcada para recordarla.
    pub remember: bool,
    /// Se llama con (usuario, contraseña) cuando una contraseña para recordar entra bien.
    pub on_password_ok: Option<Arc<dyn Fn(String, String) + Send + Sync>>,
}

enum Cmd {
    Data(Vec<u8>),
    Resize(u16, u16),
    Close,
}

enum Ev {
    Status(String),
    Connected,
    Data(Vec<u8>),
    Closed(String),
    /// Se cortó el transporte (p. ej. el agente se reinició): reconectar sola.
    Lost(String),
    AuthFailed(String),
}

#[derive(Clone)]
struct Listener(mpsc::UnboundedSender<Cmd>);
impl EventListener for Listener {
    fn send_event(&self, ev: TermEvent) {
        if let TermEvent::PtyWrite(s) = ev {
            let _ = self.0.send(Cmd::Data(s.into_bytes()));
        }
    }
}

struct Size {
    cols: usize,
    rows: usize,
}
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(PartialEq)]
enum Phase {
    Login,
    Connecting,
    Live,
    Ended(String),
}

pub struct SshTerm {
    launch: SshLaunch,
    phase: Phase,
    status: String,
    pw_in: Entity<InputState>,
    term: Term<Listener>,
    parser: Processor,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    /// El canal real hacia la sesión SSH (se crea al conectar).
    live_tx: Option<mpsc::UnboundedSender<Cmd>>,
    pending_rx: Option<mpsc::UnboundedReceiver<Cmd>>,
    cols: usize,
    rows: usize,
    cell_w: f32,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    focus: FocusHandle,
    selecting: bool,
    want_focus: bool,
    /// Para reconectar sola sin volver a pedirla (solo en memoria).
    last_password: Option<String>,
    retries: u8,
    closed: bool,
    /// Recordar la contraseña escrita en la pestaña.
    remember: bool,
    /// Contraseña para guardar cuando la sesión entre.
    pending_save: Option<String>,
    copilot: Option<Entity<crate::ai_copilot::Copilot>>,
}

impl SshTerm {
    pub fn new(launch: SshLaunch, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pw_in = cx.new(|cx| InputState::new(window, cx).placeholder("Contraseña SSH de la cuenta").masked(true));
        cx.subscribe_in(&pw_in, window, |this, _, ev: &gpui_kit::component::input::InputEvent, window, cx| {
            if matches!(ev, gpui_kit::component::input::InputEvent::PressEnter { .. }) {
                this.connect(window, cx);
            }
        })
        .detach();
        pw_in.update(cx, |st, cx| st.focus(window, cx));
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let term = Term::new(TermConfig::default(), &Size { cols: 100, rows: 30 }, Listener(cmd_tx.clone()));
        let focus = cx.focus_handle();
        let mut s = Self {
            launch,
            phase: Phase::Login,
            status: String::new(),
            pw_in,
            term,
            parser: Processor::new(),
            cmd_tx,
            live_tx: None,
            pending_rx: Some(cmd_rx),
            cols: 100,
            rows: 30,
            cell_w: 8.4,
            bounds: Rc::new(Cell::new(Bounds::default())),
            focus,
            selecting: false,
            want_focus: false,
            last_password: None,
            retries: 0,
            closed: false,
            remember: false,
            pending_save: None,
            copilot: None,
        };
        s.remember = s.launch.remember;
        if let Some(pw) = s.launch.password.take() {
            // Contraseña guardada o escrita en el diálogo: conectar directo.
            if s.launch.remember {
                s.pending_save = Some(pw.clone());
            }
            s.start(Some(pw), cx);
        } else if default_key_path().is_some() {
            // Si hay una llave SSH en el equipo, probar directo sin pedir contraseña.
            s.start(None, cx);
        }
        s
    }

    pub fn label(&self) -> String {
        format!("{} (SSH)", self.launch.hostname)
    }
    pub fn is_live(&self) -> bool {
        self.phase == Phase::Live
    }
    pub fn is_closed(&self) -> bool {
        self.closed
    }
    pub fn palette(&self) -> Palette {
        if self.launch.dark { DARK } else { LIGHT }
    }
    pub fn finish(&mut self) {
        if let Some(tx) = &self.live_tx {
            let _ = tx.send(Cmd::Close);
        }
        self.closed = true;
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pw = self.pw_in.read(cx).value().to_string();
        if pw.is_empty() {
            self.status = "Escribí la contraseña SSH de la cuenta.".into();
            cx.notify();
            return;
        }
        self.pw_in.update(cx, |st, cx| st.set_value("", window, cx));
        self.pending_save = if self.remember { Some(pw.clone()) } else { None };
        self.start(Some(pw), cx);
        window.focus(&self.focus, cx);
    }

    fn start(&mut self, password: Option<String>, cx: &mut Context<Self>) {
        if password.is_some() {
            self.last_password = password.clone();
        }
        // Cada intento usa un canal de comandos nuevo.
        let rx = match self.pending_rx.take() {
            Some(rx) => rx,
            None => {
                let (tx, rx) = mpsc::unbounded_channel();
                self.cmd_tx = tx.clone();
                self.term = Term::new(TermConfig::default(), &Size { cols: self.cols, rows: self.rows }, Listener(tx));
                rx
            }
        };
        self.live_tx = Some(self.cmd_tx.clone());
        self.phase = Phase::Connecting;
        self.status = "Abriendo el túnel…".into();
        cx.notify();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Ev>();
        let l = self.launch.clone();
        let (cols, rows) = (self.cols as u32, self.rows as u32);
        crate::host::runtime().spawn(async move {
            let res = run_ssh(l, password, cols, rows, rx, ev_tx.clone()).await;
            let _ = ev_tx.send(match res {
                Ok(()) => Ev::Closed("La sesión SSH terminó.".into()),
                Err(SshErr::Auth(e)) => Ev::AuthFailed(e),
                Err(SshErr::Lost(e)) => Ev::Lost(e),
                Err(SshErr::Other(e)) => Ev::Closed(e),
            });
        });
        cx.spawn(async move |this, cx| {
            while let Some(ev) = ev_rx.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        match ev {
                            Ev::Status(s) => this.status = s,
                            Ev::Connected => {
                                if let (Some(pw), Some(cb)) = (this.pending_save.take(), this.launch.on_password_ok.clone()) {
                                    cb(this.launch.user.clone(), pw);
                                }
                                this.retries = 0;
                                this.phase = Phase::Live;
                                this.want_focus = true;
                                this.status.clear();
                            }
                            Ev::Data(d) => {
                                this.parser.advance(&mut this.term, &d);
                            }
                            Ev::AuthFailed(e) => {
                                this.pending_save = None;
                                this.phase = Phase::Login;
                                this.live_tx = None;
                                this.status = e;
                            }
                            Ev::Lost(e) => {
                                this.live_tx = None;
                                if !this.closed && this.retries < 6 {
                                    this.retries += 1;
                                    this.phase = Phase::Connecting;
                                    this.status = format!("Se cortó la conexión ({e}). Reconectando…");
                                    let pw = this.last_password.clone();
                                    cx.spawn(async move |this, cx| {
                                        cx.background_executor().timer(Duration::from_secs(4)).await;
                                        this.update(cx, |this, cx| {
                                            if !this.closed {
                                                this.start(pw, cx);
                                            }
                                        })
                                        .ok();
                                    })
                                    .detach();
                                } else {
                                    this.phase = Phase::Ended(format!("Se cortó la conexión: {e}"));
                                }
                            }
                            Ev::Closed(e) => {
                                this.live_tx = None;
                                if this.phase != Phase::Login {
                                    this.phase = Phase::Ended(e);
                                }
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn send(&self, bytes: Vec<u8>) {
        if let Some(tx) = &self.live_tx {
            let _ = tx.send(Cmd::Data(bytes));
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else { return };
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            self.send(format!("\x1b[200~{text}\x1b[201~").into_bytes());
        } else {
            self.send(text.into_bytes());
        }
        self.term.scroll_display(Scroll::Bottom);
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(s) = self.term.selection_to_string().filter(|s| !s.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(s));
            return true;
        }
        false
    }

    fn cell_at(&self, pos: Point<Pixels>) -> (TPoint, Side) {
        let b = self.bounds.get();
        let x = (f32::from(pos.x) - f32::from(b.origin.x) - 8.).max(0.);
        let y = (f32::from(pos.y) - f32::from(b.origin.y) - 6.).max(0.);
        let col = ((x / self.cell_w) as usize).min(self.cols.saturating_sub(1));
        let row = ((y / LINE_H) as usize).min(self.rows.saturating_sub(1));
        let side = if (x / self.cell_w).fract() < 0.5 { Side::Left } else { Side::Right };
        let off = self.term.grid().display_offset() as i32;
        (TPoint::new(Line(row as i32 - off), Column(col)), side)
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.phase != Phase::Live {
            return;
        }
        let k = &ev.keystroke;
        let m = &k.modifiers;
        if m.control && m.shift {
            match k.key.as_str() {
                "c" => {
                    self.copy_selection(cx);
                    return;
                }
                "v" => {
                    self.paste(cx);
                    return;
                }
                _ => {}
            }
        }
        if m.shift && k.key == "insert" {
            self.paste(cx);
            return;
        }
        if m.shift && (k.key == "pageup" || k.key == "pagedown") {
            self.term.scroll_display(if k.key == "pageup" { Scroll::PageUp } else { Scroll::PageDown });
            cx.notify();
            return;
        }
        let app = self.term.mode().contains(TermMode::APP_CURSOR);
        let arrow = |c: char| if app { format!("\x1bO{c}") } else { format!("\x1b[{c}") };
        let seq: Option<String> = match k.key.as_str() {
            "enter" => Some("\r".into()),
            "backspace" => Some(if m.control { "\x08".into() } else { "\x7f".into() }),
            "tab" => Some(if m.shift { "\x1b[Z".into() } else { "\t".into() }),
            "escape" => Some("\x1b".into()),
            "up" => Some(arrow('A')),
            "down" => Some(arrow('B')),
            "right" => Some(arrow('C')),
            "left" => Some(arrow('D')),
            "home" => Some(if app { "\x1bOH".into() } else { "\x1b[H".into() }),
            "end" => Some(if app { "\x1bOF".into() } else { "\x1b[F".into() }),
            "pageup" => Some("\x1b[5~".into()),
            "pagedown" => Some("\x1b[6~".into()),
            "delete" => Some("\x1b[3~".into()),
            "insert" => Some("\x1b[2~".into()),
            "f1" => Some("\x1bOP".into()),
            "f2" => Some("\x1bOQ".into()),
            "f3" => Some("\x1bOR".into()),
            "f4" => Some("\x1bOS".into()),
            "f5" => Some("\x1b[15~".into()),
            "f6" => Some("\x1b[17~".into()),
            "f7" => Some("\x1b[18~".into()),
            "f8" => Some("\x1b[19~".into()),
            "f9" => Some("\x1b[20~".into()),
            "f10" => Some("\x1b[21~".into()),
            "f11" => Some("\x1b[23~".into()),
            "f12" => Some("\x1b[24~".into()),
            _ => None,
        };
        let bytes: Option<Vec<u8>> = if let Some(s) = seq {
            Some(s.into_bytes())
        } else if m.control && k.key.len() == 1 {
            let c = k.key.as_bytes()[0].to_ascii_lowercase();
            match c {
                b'a'..=b'z' => Some(vec![c - b'a' + 1]),
                b'[' => Some(vec![0x1b]),
                b'\\' => Some(vec![0x1c]),
                b']' => Some(vec![0x1d]),
                b' ' | b'2' | b'@' => Some(vec![0]),
                _ => None,
            }
        } else if let Some(ch) = k.key_char.as_ref().filter(|s| !s.is_empty()) {
            let mut v = Vec::new();
            if m.alt {
                v.push(0x1b);
            }
            v.extend_from_slice(ch.as_bytes());
            Some(v)
        } else if k.key == "space" {
            Some(vec![b' '])
        } else {
            None
        };
        if let Some(b) = bytes {
            self.term.selection = None;
            self.term.scroll_display(Scroll::Bottom);
            self.send(b);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn toggle_copilot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = &self.copilot {
            c.update(cx, |c, cx| c.toggle(cx));
            return;
        }
        let l = &self.launch;
        let (server, token, label, dark, did) = (
            l.server_url.clone(),
            Some(l.auth_token.clone()),
            format!("{} ({})", l.hostname, l.public_code),
            l.dark,
            l.device_id,
        );
        self.copilot = Some(cx.new(|cx| {
            crate::ai_copilot::Copilot::new(server, token, crate::ai_copilot::CopilotTarget::Device(did), label, true, dark, window, cx)
        }));
        cx.notify();
    }

    /// Ajusta columnas y filas al tamaño de la pestaña.
    fn fit(&mut self) {
        let b = self.bounds.get();
        let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
        if w < 50. || h < 40. {
            return;
        }
        let cols = (((w - 16.) / self.cell_w) as usize).clamp(20, 400);
        let rows = (((h - 12.) / LINE_H) as usize).clamp(5, 200);
        if cols != self.cols || rows != self.rows {
            self.cols = cols;
            self.rows = rows;
            self.term.resize(Size { cols, rows });
            if let Some(tx) = &self.live_tx {
                let _ = tx.send(Cmd::Resize(cols as u16, rows as u16));
            }
        }
    }
}

fn default_key_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    ["id_ed25519", "id_ecdsa", "id_rsa"]
        .iter()
        .map(|n| std::path::Path::new(&home).join(".ssh").join(n))
        .find(|p| p.exists())
}

trait ReadWrite: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> ReadWrite for T {}

enum SshErr {
    Auth(String),
    Lost(String),
    Other(String),
}
impl<E: std::fmt::Display> From<E> for SshErr {
    fn from(e: E) -> Self {
        SshErr::Other(e.to_string())
    }
}

struct Handler {
    known: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
}

impl russh::client::Handler for Handler {
    type Error = russh::Error;
    async fn check_server_key(&mut self, key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let fp = key.public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string();
        *self.seen.lock().unwrap() = Some(fp.clone());
        Ok(self.known.as_ref().is_none_or(|k| *k == fp))
    }
}

fn ws_base(server: &str) -> String {
    if let Some(rest) = server.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = server.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        server.to_string()
    }
}

async fn run_ssh(
    l: SshLaunch,
    password: Option<String>,
    cols: u32,
    rows: u32,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
    ev: mpsc::UnboundedSender<Ev>,
) -> Result<(), SshErr> {
    // 1) Transporte: túnel por el relay de AgentDesk (o TCP directo en la demo).
    type Io = Box<dyn ReadWrite>;
    let (ours, session_id, pump): (Io, Option<Uuid>, Option<tokio::task::JoinHandle<()>>) = if let Some(addr) =
        l.server_url.strip_prefix("tcp://")
    {
        let tcp = tokio::net::TcpStream::connect(addr).await?;
        (Box::new(tcp), None, None)
    } else {
        let r = reqwest::Client::new()
            .post(format!("{}/api/v1/devices/{}/ssh", l.server_url, l.device_id))
            .bearer_auth(&l.auth_token)
            .json(&serde_json::json!({ "device_password": l.device_password }))
            .send()
            .await?;
        if !r.status().is_success() {
            let t = r.text().await.unwrap_or_default();
            let msg = serde_json::from_str::<serde_json::Value>(&t)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                .unwrap_or(t);
            return Err(SshErr::Other(if msg.contains("device_password_required") {
                "Este servidor tiene contraseña de acceso: cerrá la pestaña y volvé a abrir SSH escribiéndola.".into()
            } else {
                format!("No se pudo abrir el túnel: {msg}")
            }));
        }
        let t: SshTunnelResponse = r.json().await?;
        let url = format!("{}{}?role=viewer&token={}", ws_base(&l.server_url), t.relay_path, t.viewer_relay_token);
        let (ws, _) = tokio_tungstenite::connect_async(url.as_str()).await?;
        let (mut wtx, mut wrx) = ws.split();
        let (ours, theirs) = tokio::io::duplex(256 * 1024);
        let (mut tr, mut tw) = tokio::io::split(theirs);
        let session_id = t.session_id;
        let pump = tokio::spawn(async move {
            let up = async {
                let mut buf = vec![0u8; 32 * 1024];
                loop {
                    let n = tr.read(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    wtx.send(Message::Binary(buf[..n].to_vec().into())).await.map_err(std::io::Error::other)?;
                }
                let _ = wtx.send(Message::Close(None)).await;
                Ok::<_, std::io::Error>(())
            };
            let down = async {
                while let Some(Ok(m)) = wrx.next().await {
                    match m {
                        Message::Binary(b) => tw.write_all(&b).await?,
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
                let _ = tw.shutdown().await;
                Ok::<_, std::io::Error>(())
            };
            tokio::select! { _ = up => {}, _ = down => {} }
        });
        (Box::new(ours), Some(session_id), Some(pump))
    };
    let _ = ev.send(Ev::Status("Conectando por SSH…".into()));

    // 2) SSH.
    let seen = Arc::new(Mutex::new(None));
    let config = Arc::new(russh::client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        ..Default::default()
    });
    let mut session = russh::client::connect_stream(
        config,
        ours,
        Handler { known: l.known_fingerprint.clone(), seen: seen.clone() },
    )
    .await
    .map_err(|e| {
        if l.known_fingerprint.is_some() && seen.lock().unwrap().as_ref() != l.known_fingerprint.as_ref() {
            SshErr::Other(format!(
                "¡La huella del servidor cambió! Esperada {}, recibida {}. Si reinstalaste el servidor, borrá la huella guardada.",
                l.known_fingerprint.clone().unwrap_or_default(),
                seen.lock().unwrap().clone().unwrap_or_default()
            ))
        } else {
            SshErr::Other(format!("SSH: {e}"))
        }
    })?;
    if l.known_fingerprint.is_none() {
        if let Some(fp) = seen.lock().unwrap().clone() {
            (l.on_fingerprint)(l.public_code.clone(), fp);
        }
    }
    let ok = match &password {
        Some(pw) => session.authenticate_password(l.user.clone(), pw.clone()).await?.success(),
        None => {
            let mut ok = false;
            if let Some(p) = default_key_path() {
                if let Ok(k) = russh::keys::load_secret_key(&p, None) {
                    let hash = session.best_supported_rsa_hash().await.ok().flatten().flatten();
                    ok = session
                        .authenticate_publickey(l.user.clone(), russh::keys::PrivateKeyWithHashAlg::new(Arc::new(k), hash))
                        .await?
                        .success();
                }
            }
            ok
        }
    };
    if !ok {
        if let Some(p) = &pump {
            p.abort();
        }
        if let Some(sid) = session_id {
            let _ = end_session(&l, sid).await;
        }
        return Err(SshErr::Auth(if password.is_some() {
            "Usuario o contraseña incorrectos.".into()
        } else {
            format!("Ingresá la contraseña de {}.", l.user)
        }));
    }
    let mut ch = session.channel_open_session().await?;
    ch.request_pty(false, "xterm-256color", cols, rows, 0, 0, &[]).await?;
    ch.request_shell(false).await?;
    let _ = ev.send(Ev::Connected);
    let mut exited = false;
    loop {
        tokio::select! {
            msg = ch.wait() => match msg {
                Some(russh::ChannelMsg::Data { data }) => { let _ = ev.send(Ev::Data(data.to_vec())); }
                Some(russh::ChannelMsg::ExtendedData { data, .. }) => { let _ = ev.send(Ev::Data(data.to_vec())); }
                Some(russh::ChannelMsg::ExitStatus { .. }) | Some(russh::ChannelMsg::Eof) | Some(russh::ChannelMsg::Close) => { exited = true; break }
                None => break,
                _ => {}
            },
            c = cmds.recv() => match c {
                Some(Cmd::Data(b)) => { ch.data(&b[..]).await?; }
                Some(Cmd::Resize(c, r)) => { let _ = ch.window_change(c as u32, r as u32, 0, 0).await; }
                Some(Cmd::Close) | None => { exited = true; break }
            }
        }
    }
    let _ = ch.close().await;
    if let Some(p) = &pump {
        p.abort();
    }
    if let Some(sid) = session_id {
        let _ = end_session(&l, sid).await;
    }
    if !exited {
        return Err(SshErr::Lost("el servidor dejó de responder".into()));
    }
    Ok(())
}

async fn end_session(l: &SshLaunch, sid: Uuid) -> Result<(), reqwest::Error> {
    reqwest::Client::new()
        .post(format!("{}/api/v1/sessions/{sid}/terminate", l.server_url))
        .bearer_auth(&l.auth_token)
        .send()
        .await
        .map(|_| ())
}

fn xterm_256(i: u8) -> u32 {
    match i {
        16..=231 => {
            let i = i - 16;
            let lv = |v: u8| if v == 0 { 0 } else { 55 + v as u32 * 40 };
            (lv(i / 36) << 16) | (lv((i / 6) % 6) << 8) | lv(i % 6)
        }
        232..=255 => {
            let g = 8 + (i as u32 - 232) * 10;
            (g << 16) | (g << 8) | g
        }
        _ => ANSI[i as usize],
    }
}

/// Paleta ANSI (tono WezTerm/One Dark).
const ANSI: [u32; 16] = [
    0x1C1F26, 0xE06C75, 0x98C379, 0xE5C07B, 0x61AFEF, 0xC678DD, 0x56B6C2, 0xDCDFE4, 0x5C6370, 0xFF7B86, 0xB5E890,
    0xFFD68A, 0x82C4FF, 0xDA9BF0, 0x7FD6E0, 0xFFFFFF,
];
const FG: u32 = 0xDCDFE4;
const BG: u32 = 0x0D1017;

fn color(c: TColor, fg: bool) -> u32 {
    match c {
        TColor::Spec(Rgb { r, g, b }) => ((r as u32) << 16) | ((g as u32) << 8) | b as u32,
        TColor::Indexed(i) => xterm_256(i),
        TColor::Named(n) => {
            let i = n as usize;
            if i < 16 {
                ANSI[i]
            } else {
                match n {
                    NamedColor::Background => BG,
                    NamedColor::Foreground | NamedColor::BrightForeground => FG,
                    NamedColor::DimForeground => 0x9AA0AA,
                    NamedColor::Cursor => FG,
                    _ => {
                        if fg {
                            0x9AA0AA
                        } else {
                            BG
                        }
                    }
                }
            }
        }
    }
}

impl Render for SshTerm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        if self.want_focus {
            self.want_focus = false;
            window.focus(&self.focus, cx);
        }
        // Ancho real de una celda con la fuente monoespaciada.
        let fid = window.text_system().resolve_font(&font(MONO));
        if let Ok(adv) = window.text_system().advance(fid, px(FONT_SIZE), 'M') {
            self.cell_w = f32::from(adv.width).max(4.);
        }
        self.fit();

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(40.))
            .px(px(12.))
            .bg(rgb(0x0B0E14))
            .border_b_1()
            .border_color(rgb(0x1E2430))
            .text_color(rgb(0xE9ECF2))
            .child(Icon::new(IconName::SquareTerminal).size(px(16.)).text_color(rgb(p.accent)))
            .child(div().text_sm().font_semibold().child(format!("{}@{}", self.launch.user, self.launch.hostname)))
            .child(div().text_xs().text_color(rgb(0x8C95A8)).font_family(MONO).child(self.launch.public_code.clone()))
            .child(div().flex_1())
            .child(div().text_xs().text_color(rgb(0x8C95A8)).child("Seleccionar copia · clic derecho pega · Ctrl+Shift+C/V"))
            .child(icon_btn_sm("ssh-copy", IconName::Copy, "Copiar selección", false, p).on_click(cx.listener(|this, _, _, cx| {
                this.copy_selection(cx);
            })))
            .child(icon_btn_sm("ssh-paste", IconName::ClipboardPaste, "Pegar", false, p).on_click(cx.listener(|this, _, window, cx| {
                this.paste(cx);
                window.focus(&this.focus, cx);
            })))
            .child(
                icon_btn_sm(
                    "ssh-ai",
                    IconName::Bot,
                    "Copiloto IA para este servidor",
                    self.copilot.as_ref().is_some_and(|c| c.read(cx).visible),
                    p,
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle_copilot(window, cx))),
            );

        let body: AnyElement = match &self.phase {
            Phase::Login | Phase::Connecting => {
                let connecting = self.phase == Phase::Connecting;
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(BG))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .w(px(380.))
                            .p(px(20.))
                            .rounded(px(14.))
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.panel))
                            .text_color(rgb(p.text))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(Icon::new(IconName::SquareTerminal).size(px(18.)).text_color(rgb(p.accent)))
                                    .child(div().text_base().font_semibold().child(format!("{}@{}", self.launch.user, self.launch.hostname))),
                            )
                            .when(!connecting, |d| {
                                d.child(Input::new(&self.pw_in).w_full().mask_toggle())
                                    .when(self.launch.on_password_ok.is_some(), |d| {
                                        d.child(
                                            crate::ui::check_row(
                                                "ssh-remember",
                                                "Recordar la contraseña (se guarda cifrada en el servidor, solo para vos)",
                                                self.remember,
                                                p,
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.remember = !this.remember;
                                                cx.notify();
                                            })),
                                        )
                                    })
                                    .child(
                                        primary_btn("ssh-login", Some(IconName::LogIn), "Conectar", p)
                                            .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
                                    )
                            })
                            .when(connecting, |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .text_sm()
                                        .text_color(rgb(p.muted))
                                        .child(Icon::new(IconName::LoaderCircle).size(px(15.)))
                                        .child(if self.status.is_empty() { "Conectando…".to_string() } else { self.status.clone() }),
                                )
                            })
                            .when(!connecting && !self.status.is_empty(), |d| {
                                d.child(div().text_xs().text_color(rgb(p.warning)).child(self.status.clone()))
                            }),
                    )
                    .into_any_element()
            }
            Phase::Ended(msg) => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .bg(rgb(BG))
                .text_color(rgb(0xE9ECF2))
                .child(div().text_sm().child(msg.clone()))
                .child(ghost_btn("ssh-again", Some(IconName::RotateCcw), "Volver a conectar", p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.phase = Phase::Login;
                        this.status.clear();
                        let pw = this.last_password.clone();
                        if pw.is_some() || default_key_path().is_some() {
                            this.start(pw, cx);
                        }
                        cx.notify();
                    },
                )))
                .into_any_element(),
            Phase::Live => {
                let content = self.term.renderable_content();
                let sel = content.selection;
                let cursor = content.cursor.point;
                let off = content.display_offset as i32;
                let mut rows: Vec<Vec<(String, u32, u32, bool, bool)>> = vec![Vec::new(); self.rows];
                for cell in content.display_iter {
                    let row = cell.point.line.0 + off;
                    if row < 0 || row as usize >= self.rows {
                        continue;
                    }
                    if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                        continue;
                    }
                    let mut fg = color(cell.fg, true);
                    let mut bg = color(cell.bg, false);
                    if cell.flags.contains(Flags::INVERSE) {
                        std::mem::swap(&mut fg, &mut bg);
                    }
                    let is_cursor = cell.point == cursor && off == 0;
                    if is_cursor || sel.is_some_and(|s| s.contains(cell.point)) {
                        let (f, b) = if is_cursor { (BG, 0xDCDFE4) } else { (0xFFFFFF, 0x3E5A8A) };
                        fg = f;
                        bg = b;
                    }
                    let ch = if cell.flags.contains(Flags::HIDDEN) || cell.c == '\0' { ' ' } else { cell.c };
                    let bold = cell.flags.contains(Flags::BOLD);
                    let under = cell.flags.intersects(Flags::ALL_UNDERLINES);
                    let runs = &mut rows[row as usize];
                    match runs.last_mut() {
                        Some(r) if r.1 == fg && r.2 == bg && r.3 == bold && r.4 == under => r.0.push(ch),
                        _ => runs.push((ch.to_string(), fg, bg, bold, under)),
                    }
                }
                let cw = self.cell_w;
                let bounds = self.bounds.clone();
                let mut grid = div()
                    .id("ssh-grid")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .pt(px(6.))
                    .pl(px(8.))
                    .bg(rgb(BG))
                    .font_family(MONO)
                    .text_size(px(FONT_SIZE))
                    .line_height(px(LINE_H))
                    .cursor(CursorStyle::IBeam)
                    .child(
                        canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                            .absolute()
                            .inset_0(),
                    );
                for runs in rows {
                    let mut line = div().flex().h(px(LINE_H)).whitespace_nowrap();
                    for (text, fg, bg, bold, under) in runs {
                        let n = text.chars().count() as f32;
                        line = line.child(
                            div()
                                .flex_none()
                                .w(px(n * cw))
                                .overflow_hidden()
                                .text_color(rgb(fg))
                                .when(bg != BG, |d| d.bg(rgb(bg)))
                                .when(bold, |d| d.font_weight(FontWeight::BOLD))
                                .when(under, |d| d.underline())
                                .child(text),
                        );
                    }
                    grid = grid.child(line);
                }
                grid.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                        window.focus(&this.focus, cx);
                        let (pt, side) = this.cell_at(ev.position);
                        let ty = if ev.click_count >= 3 {
                            SelectionType::Lines
                        } else if ev.click_count == 2 {
                            SelectionType::Semantic
                        } else {
                            SelectionType::Simple
                        };
                        this.term.selection = Some(Selection::new(ty, pt, side));
                        this.selecting = true;
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                    if this.selecting && ev.pressed_button == Some(MouseButton::Left) {
                        let (pt, side) = this.cell_at(ev.position);
                        if let Some(s) = this.term.selection.as_mut() {
                            s.update(pt, side);
                        }
                        cx.notify();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.selecting = false;
                        // Copiar al seleccionar (como en las terminales de Linux).
                        this.copy_selection(cx);
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.paste(cx);
                        cx.notify();
                    }),
                )
                .on_scroll(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                    let dy = f32::from(ev.delta.pixel_delta(px(LINE_H)).y);
                    let lines = (dy / LINE_H).round() as i32;
                    if lines != 0 {
                        if this.term.mode().contains(TermMode::ALT_SCREEN) {
                            let key = if lines > 0 { "\x1b[A" } else { "\x1b[B" };
                            this.send(key.repeat(lines.unsigned_abs() as usize).into_bytes());
                        } else {
                            this.term.scroll_display(Scroll::Delta(lines));
                        }
                        cx.notify();
                    }
                }))
                .into_any_element()
            }
        };

        div()
            .id("ssh-term")
            .track_focus(&self.focus)
            .key_context("SshTerminal")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                // Solo cuando el foco está en la terminal (no en el copiloto u otro campo).
                if this.focus.is_focused(window) {
                    this.on_key(ev, cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .child(header)
            .child(body)
            .when_some(self.copilot.clone(), |d, c| d.child(c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Necesita un sshd en 127.0.0.1:2222 (usuario juan / test1234), por ejemplo:
    /// docker run -d -p 2222:2222 -e PASSWORD_ACCESS=true -e USER_PASSWORD=test1234 -e USER_NAME=juan lscr.io/linuxserver/openssh-server
    #[::core::prelude::v1::test]
    #[ignore]
    fn ssh_shell_end_to_end() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let l = SshLaunch {
                device_id: Uuid::nil(),
                hostname: "demo".into(),
                public_code: "DEMO".into(),
                user: "juan".into(),
                device_password: None,
                server_url: "tcp://127.0.0.1:2222".into(),
                auth_token: String::new(),
                dark: true,
                known_fingerprint: None,
                on_fingerprint: Arc::new(|_, fp| println!("huella {fp}")),
                password: None,
                remember: false,
                on_password_ok: None,
            };
            let (tx, rx) = mpsc::unbounded_channel();
            let (etx, mut erx) = mpsc::unbounded_channel();
            let task = tokio::spawn(run_ssh(l, Some("test1234".into()), 80, 24, rx, etx));
            let mut term = Term::new(TermConfig::default(), &Size { cols: 80, rows: 24 }, Listener(tx.clone()));
            let mut parser: Processor = Processor::new();
            let mut connected = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            let mut sent = false;
            loop {
                let ev = tokio::time::timeout_at(deadline, erx.recv()).await.expect("timeout").expect("canal");
                match ev {
                    Ev::Connected => connected = true,
                    Ev::Data(d) => {
                        parser.advance(&mut term, &d);
                        if !sent {
                            sent = true;
                            tx.send(Cmd::Data(b"echo AGENTDESK_$((40+2))\r".to_vec())).unwrap();
                        }
                    }
                    Ev::Closed(e) | Ev::Lost(e) | Ev::AuthFailed(e) => panic!("{e}"),
                    Ev::Status(_) => {}
                }
                let text: String = term
                    .grid()
                    .display_iter()
                    .map(|c| c.c)
                    .collect();
                if text.contains("AGENTDESK_42") {
                    break;
                }
            }
            assert!(connected);
            tx.send(Cmd::Close).unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
        });
    }
}
