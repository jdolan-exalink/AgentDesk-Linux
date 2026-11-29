//! Explorador de archivos v2: listado remoto, operaciones básicas y copias en streaming
//! (sin límite de tamaño, con progreso y cancelación) en ambos sentidos.
//!
//! El mismo motor corre en el visor y en los hosts. Quien envía archivos los lee de a
//! `CHUNK` y los pasa por un canal acotado, así el bucle de sesión intercala los bloques con
//! el video y la entrada en lugar de bloquearse hasta terminar la copia.
//!
//! Seguridad: el visor nunca atiende pedidos de listado del host, y solo acepta archivos
//! que él mismo pidió (`pull`) o que van a su portapapeles (carpeta temporal propia).
//! El host atiende todo solo si la sesión tiene control.

use agentdesk_protocol::{
    ControlMessage, DataPacket, FsConflict, FsDest, FsDrive, FsEntry, FsOp, FsReply,
};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use uuid::Uuid;

/// Tamaño de cada bloque de datos (bien por debajo del máximo de paquete).
pub const CHUNK: usize = 64 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_millis(120);
const PART_SUFFIX: &str = ".agentdesk-part";

#[derive(Debug, Clone)]
pub enum FsEvent {
    /// El otro lado habla el protocolo v2.
    Hello(u32),
    Reply { req_id: u64, result: Result<FsReply, String> },
    Started { job: Uuid, incoming: bool, dest: FsDest, total_bytes: u64, total_files: u32, label: String },
    Progress { job: Uuid, incoming: bool, done_bytes: u64, total_bytes: u64, files_done: u32, total_files: u32, current: String },
    /// `top_level`: lo que quedó en disco del lado receptor (para el portapapeles).
    Finished { job: Uuid, incoming: bool, ok: bool, message: String, dest: FsDest, top_level: Vec<PathBuf> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsRole {
    /// Equipo remoto: atiende pedidos y acepta archivos si `allow` (sesión con control).
    Host { allow: bool },
    /// Técnico: solo acepta lo que pidió y lo que va a su portapapeles.
    Viewer,
}

/// Salida del motor: control (respuestas, veredictos) antes que datos.
pub struct FsOutbox {
    ctrl: mpsc::UnboundedReceiver<DataPacket>,
    data: mpsc::Receiver<DataPacket>,
}

impl FsOutbox {
    /// Siguiente paquete a mandar por el túnel. Nunca termina mientras viva el motor.
    pub async fn recv(&mut self) -> Option<DataPacket> {
        tokio::select! {
            biased;
            Some(p) = self.ctrl.recv() => Some(p),
            Some(p) = self.data.recv() => Some(p),
            else => None,
        }
    }
}

struct CurFile {
    file: std::io::BufWriter<std::fs::File>,
    part: PathBuf,
    final_path: PathBuf,
    remaining: u64,
    mtime_ms: i64,
    skip: bool,
}

struct Incoming {
    root: PathBuf,
    dest: FsDest,
    conflict: FsConflict,
    total_bytes: u64,
    total_files: u32,
    done_bytes: u64,
    files_done: u32,
    cur: Option<CurFile>,
    current_name: String,
    top_level: Vec<PathBuf>,
    /// Nombre de primer nivel → nombre real usado (para "mantener ambos").
    top_map: HashMap<String, String>,
    last_emit: Instant,
}

struct Outgoing {
    cancel: Arc<AtomicBool>,
    dest: FsDest,
}

pub struct FsEngine {
    role: FsRole,
    ctrl: mpsc::UnboundedSender<DataPacket>,
    data: mpsc::Sender<DataPacket>,
    ev: mpsc::UnboundedSender<FsEvent>,
    incoming: HashMap<Uuid, Incoming>,
    outgoing: HashMap<Uuid, Outgoing>,
    /// Visor: trabajos pedidos con `pull` → carpeta local de destino.
    expected: HashMap<Uuid, PathBuf>,
    get_reqs: HashMap<u64, Uuid>,
    next_req: u64,
    clip_job: Option<Uuid>,
    /// El otro lado respondió el saludo (visor) o lo pidió (host).
    pub peer_ready: bool,
}

impl FsEngine {
    pub fn new(role: FsRole) -> (Self, FsOutbox, mpsc::UnboundedReceiver<FsEvent>) {
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
        let (data_tx, data_rx) = mpsc::channel(24);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        (
            Self {
                role,
                ctrl: ctrl_tx,
                data: data_tx,
                ev: ev_tx,
                incoming: HashMap::new(),
                outgoing: HashMap::new(),
                expected: HashMap::new(),
                get_reqs: HashMap::new(),
                next_req: 1,
                clip_job: None,
                peer_ready: false,
            },
            FsOutbox { ctrl: ctrl_rx, data: data_rx },
            ev_rx,
        )
    }

    pub fn set_allow(&mut self, allow: bool) {
        if let FsRole::Host { .. } = self.role {
            self.role = FsRole::Host { allow };
        }
    }

    fn send_ctrl(&self, msg: ControlMessage) {
        let _ = self.ctrl.send(DataPacket::Control(msg));
    }

    fn emit(&self, ev: FsEvent) {
        let _ = self.ev.send(ev);
    }

    /// ¿Es un mensaje del explorador v2? (para enrutarlo a `handle`).
    pub fn is_fs_message(msg: &ControlMessage) -> bool {
        matches!(
            msg,
            ControlMessage::FsHello { .. }
                | ControlMessage::FsRequest { .. }
                | ControlMessage::FsResponse { .. }
                | ControlMessage::FsJobStart { .. }
                | ControlMessage::FsItem { .. }
                | ControlMessage::FsData { .. }
                | ControlMessage::FsJobEnd { .. }
                | ControlMessage::FsJobResult { .. }
        )
    }

    /// Host: respuesta al saludo `SessionAction { action: "fs2" }` del visor.
    pub fn accept_hello(&mut self) {
        self.peer_ready = true;
        if matches!(self.role, FsRole::Host { allow: true }) {
            self.send_ctrl(ControlMessage::FsHello { version: agentdesk_protocol::FS_PROTOCOL_VERSION });
        }
    }

    // ------------------------------------------------------------------ iniciadores

    /// Manda una operación al otro lado; la respuesta llega como `FsEvent::Reply`.
    pub fn request(&mut self, op: FsOp) -> u64 {
        let req_id = self.next_req;
        self.next_req += 1;
        if let FsOp::Get { job, .. } = &op {
            self.get_reqs.insert(req_id, *job);
        }
        self.send_ctrl(ControlMessage::FsRequest { req_id, op });
        req_id
    }

    /// Envía archivos locales al otro lado.
    pub fn push(&mut self, job: Uuid, paths: Vec<PathBuf>, dest: FsDest, conflict: FsConflict) {
        if dest == FsDest::Clipboard {
            if let Some(prev) = self.clip_job.replace(job) {
                self.cancel(prev);
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.outgoing.insert(job, Outgoing { cancel: cancel.clone(), dest: dest.clone() });
        let (data, ev) = (self.data.clone(), self.ev.clone());
        tokio::spawn(run_push(job, paths, dest, conflict, data, ev, cancel));
    }

    /// Visor: pide archivos remotos hacia una carpeta local.
    pub fn pull(&mut self, job: Uuid, remote_paths: Vec<String>, local_dest: PathBuf, conflict: FsConflict) {
        let dest = FsDest::Dir(local_dest.to_string_lossy().into_owned());
        self.expected.insert(job, local_dest);
        self.request(FsOp::Get { job, paths: remote_paths, dest, conflict });
    }

    pub fn cancel(&mut self, job: Uuid) {
        if let Some(out) = self.outgoing.remove(&job) {
            out.cancel.store(true, Ordering::Release);
            self.emit(FsEvent::Finished {
                job,
                incoming: false,
                ok: false,
                message: "Cancelado".into(),
                dest: out.dest,
                top_level: Vec::new(),
            });
        }
        if let Some(inc) = self.incoming.remove(&job) {
            self.abort_incoming(job, inc, "Cancelado".into(), true);
        } else if self.expected.remove(&job).is_some() {
            self.send_ctrl(ControlMessage::FsJobResult { job, ok: false, message: "Cancelado".into() });
            self.emit(FsEvent::Finished {
                job,
                incoming: true,
                ok: false,
                message: "Cancelado".into(),
                dest: FsDest::Clipboard,
                top_level: Vec::new(),
            });
        }
    }

    /// Hay copias en curso (para avisar antes de cerrar).
    pub fn busy(&self) -> bool {
        !self.incoming.is_empty() || !self.outgoing.is_empty()
    }

    // ------------------------------------------------------------------ entrada

    /// Procesa un mensaje del explorador v2 que llegó por el túnel.
    pub fn handle(&mut self, msg: ControlMessage) {
        match msg {
            ControlMessage::FsHello { version } => {
                self.peer_ready = true;
                self.emit(FsEvent::Hello(version));
            }
            ControlMessage::FsRequest { req_id, op } => self.on_request(req_id, op),
            ControlMessage::FsResponse { req_id, result } => {
                if let Some(job) = self.get_reqs.remove(&req_id) {
                    if let Err(e) = &result {
                        self.expected.remove(&job);
                        self.emit(FsEvent::Finished {
                            job,
                            incoming: true,
                            ok: false,
                            message: e.clone(),
                            dest: FsDest::Clipboard,
                            top_level: Vec::new(),
                        });
                    }
                }
                self.emit(FsEvent::Reply { req_id, result });
            }
            ControlMessage::FsJobStart { job, dest, conflict, total_bytes, total_files } => {
                self.on_job_start(job, dest, conflict, total_bytes, total_files)
            }
            ControlMessage::FsItem { job, rel_path, size, is_dir, mtime_ms } => {
                if let Some(mut inc) = self.incoming.remove(&job) {
                    match begin_item(&mut inc, &rel_path, size, is_dir, mtime_ms) {
                        Ok(()) => {
                            self.maybe_progress(job, &mut inc, false);
                            self.incoming.insert(job, inc);
                        }
                        Err(e) => self.abort_incoming(job, inc, e, true),
                    }
                }
            }
            ControlMessage::FsData { job, data } => {
                if let Some(mut inc) = self.incoming.remove(&job) {
                    match write_data(&mut inc, &data) {
                        Ok(()) => {
                            self.maybe_progress(job, &mut inc, false);
                            self.incoming.insert(job, inc);
                        }
                        Err(e) => self.abort_incoming(job, inc, e, true),
                    }
                }
            }
            ControlMessage::FsJobEnd { job, ok, message } => {
                if let Some(mut inc) = self.incoming.remove(&job) {
                    if !ok {
                        self.abort_incoming(job, inc, message, false);
                    } else if inc.cur.as_ref().is_some_and(|c| c.remaining > 0) {
                        self.abort_incoming(job, inc, "La copia llegó incompleta".into(), true);
                    } else {
                        if let Some(c) = inc.cur.take() {
                            if let Err(e) = finish_file(c) {
                                self.abort_incoming(job, inc, e, true);
                                return;
                            }
                        }
                        self.maybe_progress(job, &mut inc, true);
                        let n = inc.files_done;
                        let message = format!("{n} archivo(s) recibidos");
                        self.send_ctrl(ControlMessage::FsJobResult { job, ok: true, message: message.clone() });
                        self.emit(FsEvent::Finished {
                            job,
                            incoming: true,
                            ok: true,
                            message,
                            dest: inc.dest.clone(),
                            top_level: inc.top_level.clone(),
                        });
                    }
                }
            }
            ControlMessage::FsJobResult { job, ok, message } => {
                if let Some(out) = self.outgoing.remove(&job) {
                    if !ok {
                        out.cancel.store(true, Ordering::Release);
                    }
                    if self.clip_job == Some(job) {
                        self.clip_job = None;
                    }
                    self.emit(FsEvent::Finished { job, incoming: false, ok, message, dest: out.dest, top_level: Vec::new() });
                }
            }
            _ => {}
        }
    }

    fn on_request(&mut self, req_id: u64, op: FsOp) {
        let allowed = matches!(self.role, FsRole::Host { allow: true });
        if !allowed {
            self.send_ctrl(ControlMessage::FsResponse {
                req_id,
                result: Err("El equipo remoto no permite acceder a sus archivos en esta sesión".into()),
            });
            return;
        }
        if let FsOp::Get { job, paths, dest, conflict } = op {
            self.send_ctrl(ControlMessage::FsResponse { req_id, result: Ok(FsReply::Done) });
            let paths = paths.into_iter().map(PathBuf::from).collect();
            self.push(job, paths, dest, conflict);
            return;
        }
        let ctrl = self.ctrl.clone();
        tokio::task::spawn_blocking(move || {
            let result = run_op(op);
            let _ = ctrl.send(DataPacket::Control(ControlMessage::FsResponse { req_id, result }));
        });
    }

    fn on_job_start(&mut self, job: Uuid, dest: FsDest, conflict: FsConflict, total_bytes: u64, total_files: u32) {
        let root = match (&self.role, &dest) {
            (_, FsDest::Clipboard) => {
                if matches!(self.role, FsRole::Host { allow: false }) {
                    None
                } else {
                    Some(std::env::temp_dir().join("AgentDesk").join("Clipboard").join(job.to_string()))
                }
            }
            (FsRole::Viewer, FsDest::Dir(_)) => self.expected.remove(&job),
            (FsRole::Host { allow: true }, FsDest::Dir(d)) => Some(PathBuf::from(d)),
            (FsRole::Host { allow: false }, FsDest::Dir(_)) => None,
        };
        let Some(root) = root else {
            self.send_ctrl(ControlMessage::FsJobResult {
                job,
                ok: false,
                message: "Transferencia rechazada".into(),
            });
            return;
        };
        if dest == FsDest::Clipboard {
            if let Err(e) = std::fs::create_dir_all(&root) {
                self.send_ctrl(ControlMessage::FsJobResult { job, ok: false, message: e.to_string() });
                return;
            }
        } else if !root.is_dir() {
            self.send_ctrl(ControlMessage::FsJobResult {
                job,
                ok: false,
                message: format!("No existe la carpeta {}", root.display()),
            });
            return;
        }
        self.emit(FsEvent::Started {
            job,
            incoming: true,
            dest: dest.clone(),
            total_bytes,
            total_files,
            label: root.display().to_string(),
        });
        self.incoming.insert(
            job,
            Incoming {
                root,
                dest,
                conflict,
                total_bytes,
                total_files,
                done_bytes: 0,
                files_done: 0,
                cur: None,
                current_name: String::new(),
                top_level: Vec::new(),
                top_map: HashMap::new(),
                last_emit: Instant::now() - PROGRESS_EVERY,
            },
        );
    }

    fn maybe_progress(&self, job: Uuid, inc: &mut Incoming, force: bool) {
        if force || inc.last_emit.elapsed() >= PROGRESS_EVERY {
            inc.last_emit = Instant::now();
            self.emit(FsEvent::Progress {
                job,
                incoming: true,
                done_bytes: inc.done_bytes,
                total_bytes: inc.total_bytes,
                files_done: inc.files_done,
                total_files: inc.total_files,
                current: inc.current_name.clone(),
            });
        }
    }

    fn abort_incoming(&mut self, job: Uuid, mut inc: Incoming, message: String, tell_sender: bool) {
        if let Some(c) = inc.cur.take() {
            drop(c.file);
            let _ = std::fs::remove_file(&c.part);
        }
        if inc.dest == FsDest::Clipboard {
            let _ = std::fs::remove_dir_all(&inc.root);
        }
        if tell_sender {
            self.send_ctrl(ControlMessage::FsJobResult { job, ok: false, message: message.clone() });
        }
        self.emit(FsEvent::Finished { job, incoming: true, ok: false, message, dest: inc.dest, top_level: Vec::new() });
    }
}

// ---------------------------------------------------------------------- recepción

/// Ruta relativa segura: solo componentes normales, sin `..`, raíz ni unidad.
pub fn sanitize_rel(rel: &str) -> Option<Vec<String>> {
    let norm = rel.replace('\\', "/");
    let mut parts = Vec::new();
    for c in Path::new(&norm).components() {
        match c {
            Component::Normal(s) => {
                let s = s.to_string_lossy().into_owned();
                if s.contains(':') || s.trim().is_empty() {
                    return None;
                }
                parts.push(s);
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

/// "nombre (2).ext" libre dentro de `dir`.
fn unique_name(dir: &Path, name: &str) -> String {
    let p = Path::new(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_string());
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for i in 2..10_000 {
        let cand = format!("{stem} ({i}){ext}");
        if !dir.join(&cand).exists() {
            return cand;
        }
    }
    format!("{stem} ({}){ext}", Uuid::new_v4().simple())
}

fn begin_item(inc: &mut Incoming, rel: &str, size: u64, is_dir: bool, mtime_ms: i64) -> Result<(), String> {
    if let Some(c) = inc.cur.take() {
        if c.remaining > 0 {
            let _ = std::fs::remove_file(&c.part);
            return Err("La copia llegó incompleta".into());
        }
        finish_file(c)?;
    }
    let mut parts = sanitize_rel(rel).ok_or_else(|| format!("Ruta no válida: {rel}"))?;
    let top = parts[0].clone();
    let mapped = if let Some(m) = inc.top_map.get(&top) {
        m.clone()
    } else {
        let exists = inc.root.join(&top).exists();
        let m = if exists && inc.conflict == FsConflict::KeepBoth { unique_name(&inc.root, &top) } else { top.clone() };
        inc.top_map.insert(top.clone(), m.clone());
        inc.top_level.push(inc.root.join(&m));
        m
    };
    parts[0] = mapped;
    let target = parts.iter().fold(inc.root.clone(), |acc, p| acc.join(p));
    inc.current_name = parts.last().cloned().unwrap_or_default();
    if is_dir {
        std::fs::create_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let skip = target.exists() && inc.conflict == FsConflict::Skip;
    let part = if skip {
        PathBuf::new()
    } else {
        let mut s = target.clone().into_os_string();
        s.push(PART_SUFFIX);
        PathBuf::from(s)
    };
    let file = if skip {
        // Se descartan los datos: un sumidero que no toca el disco.
        std::fs::OpenOptions::new()
            .write(true)
            .open(if cfg!(windows) { "NUL" } else { "/dev/null" })
            .map_err(|e| e.to_string())?
    } else {
        std::fs::File::create(&part).map_err(|e| format!("{}: {e}", target.display()))?
    };
    let cur = CurFile {
        file: std::io::BufWriter::with_capacity(256 * 1024, file),
        part,
        final_path: target,
        remaining: size,
        mtime_ms,
        skip,
    };
    if size == 0 {
        inc.files_done += 1;
        finish_file(cur)?;
    } else {
        inc.cur = Some(cur);
    }
    Ok(())
}

fn write_data(inc: &mut Incoming, data: &[u8]) -> Result<(), String> {
    let Some(cur) = inc.cur.as_mut() else {
        return Err("Datos sin archivo en curso".into());
    };
    if data.len() as u64 > cur.remaining {
        return Err("El archivo recibido es más grande de lo anunciado".into());
    }
    if !cur.skip {
        cur.file.write_all(data).map_err(|e| format!("{}: {e}", cur.final_path.display()))?;
    }
    cur.remaining -= data.len() as u64;
    inc.done_bytes += data.len() as u64;
    if cur.remaining == 0 {
        inc.files_done += 1;
        let c = inc.cur.take().unwrap();
        finish_file(c)?;
    }
    Ok(())
}

fn finish_file(c: CurFile) -> Result<(), String> {
    if c.skip {
        return Ok(());
    }
    let file = c.file.into_inner().map_err(|e| e.to_string())?;
    if c.mtime_ms > 0 {
        let t = std::time::UNIX_EPOCH + Duration::from_millis(c.mtime_ms as u64);
        let _ = file.set_modified(t);
    }
    drop(file);
    if c.final_path.exists() {
        // Overwrite (Skip ya se descartó, KeepBoth renombró el primer nivel).
        if c.final_path.is_dir() {
            let _ = std::fs::remove_file(&c.part);
            return Err(format!("{} es una carpeta", c.final_path.display()));
        }
        let _ = std::fs::remove_file(&c.final_path);
    }
    std::fs::rename(&c.part, &c.final_path).map_err(|e| {
        let _ = std::fs::remove_file(&c.part);
        format!("{}: {e}", c.final_path.display())
    })
}

// ---------------------------------------------------------------------- envío

struct PlanItem {
    abs: PathBuf,
    rel: String,
    size: u64,
    is_dir: bool,
    mtime_ms: i64,
}

fn mtime_ms(md: &std::fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn plan(paths: &[PathBuf]) -> Result<Vec<PlanItem>, String> {
    let mut out = Vec::new();
    for p in paths {
        let md = std::fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.to_string_lossy().trim_end_matches([':', '\\', '/']).replace(':', ""));
        walk(p, name, &md, &mut out, 0);
    }
    Ok(out)
}

fn walk(abs: &Path, rel: String, md: &std::fs::Metadata, out: &mut Vec<PlanItem>, depth: u32) {
    if md.is_dir() {
        out.push(PlanItem { abs: abs.to_path_buf(), rel: rel.clone(), size: 0, is_dir: true, mtime_ms: mtime_ms(md) });
        if depth > 64 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(abs) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue; // evita ciclos de enlaces/uniones
            }
            let Ok(cmd) = e.metadata() else { continue };
            let child_rel = format!("{rel}/{}", e.file_name().to_string_lossy());
            walk(&e.path(), child_rel, &cmd, out, depth + 1);
        }
    } else {
        out.push(PlanItem { abs: abs.to_path_buf(), rel, size: md.len(), is_dir: false, mtime_ms: mtime_ms(md) });
    }
}

async fn run_push(
    job: Uuid,
    paths: Vec<PathBuf>,
    dest: FsDest,
    conflict: FsConflict,
    data: mpsc::Sender<DataPacket>,
    ev: mpsc::UnboundedSender<FsEvent>,
    cancel: Arc<AtomicBool>,
) {
    let send = |m: ControlMessage| {
        let data = data.clone();
        async move { data.send(DataPacket::Control(m)).await.is_ok() }
    };
    let fail = |message: String| {
        let _ = ev.send(FsEvent::Finished {
            job,
            incoming: false,
            ok: false,
            message,
            dest: dest.clone(),
            top_level: Vec::new(),
        });
    };
    let paths2 = paths.clone();
    let items = match tokio::task::spawn_blocking(move || plan(&paths2)).await {
        Ok(Ok(items)) => items,
        Ok(Err(e)) => {
            let _ = send(ControlMessage::FsJobEnd { job, ok: false, message: e.clone() }).await;
            fail(e);
            return;
        }
        Err(e) => {
            fail(e.to_string());
            return;
        }
    };
    let total_bytes: u64 = items.iter().map(|i| i.size).sum();
    let total_files = items.iter().filter(|i| !i.is_dir).count() as u32;
    let label = match paths.as_slice() {
        [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        many => format!("{} elementos", many.len()),
    };
    let _ = ev.send(FsEvent::Started { job, incoming: false, dest: dest.clone(), total_bytes, total_files, label });
    if !send(ControlMessage::FsJobStart { job, dest: dest.clone(), conflict, total_bytes, total_files }).await {
        return;
    }
    let mut done_bytes = 0u64;
    let mut files_done = 0u32;
    let mut last_emit = Instant::now() - PROGRESS_EVERY;
    let mut buf = vec![0u8; CHUNK];
    for it in items {
        if cancel.load(Ordering::Acquire) {
            let _ = send(ControlMessage::FsJobEnd { job, ok: false, message: "Cancelado".into() }).await;
            return;
        }
        let current = Path::new(&it.rel).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut file = None;
        if !it.is_dir {
            match tokio::fs::File::open(&it.abs).await {
                Ok(f) => file = Some(f),
                Err(e) => {
                    let msg = format!("{}: {e}", it.abs.display());
                    let _ = send(ControlMessage::FsJobEnd { job, ok: false, message: msg.clone() }).await;
                    fail(msg);
                    return;
                }
            }
        }
        if !send(ControlMessage::FsItem { job, rel_path: it.rel.clone(), size: it.size, is_dir: it.is_dir, mtime_ms: it.mtime_ms }).await {
            return;
        }
        if let Some(mut f) = file {
            let mut left = it.size;
            while left > 0 {
                if cancel.load(Ordering::Acquire) {
                    let _ = send(ControlMessage::FsJobEnd { job, ok: false, message: "Cancelado".into() }).await;
                    return;
                }
                let want = (left as usize).min(CHUNK);
                let n = match f.read(&mut buf[..want]).await {
                    Ok(0) => {
                        let msg = format!("{} cambió de tamaño durante la copia", it.abs.display());
                        let _ = send(ControlMessage::FsJobEnd { job, ok: false, message: msg.clone() }).await;
                        fail(msg);
                        return;
                    }
                    Ok(n) => n,
                    Err(e) => {
                        let msg = format!("{}: {e}", it.abs.display());
                        let _ = send(ControlMessage::FsJobEnd { job, ok: false, message: msg.clone() }).await;
                        fail(msg);
                        return;
                    }
                };
                if !send(ControlMessage::FsData { job, data: buf[..n].to_vec() }).await {
                    return;
                }
                left -= n as u64;
                done_bytes += n as u64;
                if last_emit.elapsed() >= PROGRESS_EVERY {
                    last_emit = Instant::now();
                    let _ = ev.send(FsEvent::Progress {
                        job,
                        incoming: false,
                        done_bytes,
                        total_bytes,
                        files_done,
                        total_files,
                        current: current.clone(),
                    });
                }
            }
            files_done += 1;
        }
    }
    let _ = send(ControlMessage::FsJobEnd { job, ok: true, message: String::new() }).await;
    let _ = ev.send(FsEvent::Progress {
        job,
        incoming: false,
        done_bytes,
        total_bytes,
        files_done,
        total_files,
        current: String::new(),
    });
}

// ---------------------------------------------------------------------- operaciones

fn run_op(op: FsOp) -> Result<FsReply, String> {
    match op {
        FsOp::Drives => Ok(FsReply::Drives { drives: list_drives(), places: list_places() }),
        FsOp::List { path } => list_dir(Path::new(&path)).map(|entries| FsReply::Listing { path, entries }),
        FsOp::Mkdir { path } => std::fs::create_dir(&path).map(|_| FsReply::Done).map_err(|e| io_msg(&path, e)),
        FsOp::Delete { paths } => {
            for p in paths {
                let path = Path::new(&p);
                let r = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
                r.map_err(|e| io_msg(&p, e))?;
            }
            Ok(FsReply::Done)
        }
        FsOp::Rename { from, to } => {
            if Path::new(&to).exists() {
                return Err(format!("Ya existe {to}"));
            }
            std::fs::rename(&from, &to).map(|_| FsReply::Done).map_err(|e| io_msg(&from, e))
        }
        FsOp::Get { .. } => Err("operación no válida".into()),
    }
}

/// Ejecuta una operación sobre el disco local (lo usa el panel local del visor).
pub fn run_local_op(op: FsOp) -> Result<FsReply, String> {
    run_op(op)
}

fn io_msg(path: &str, e: std::io::Error) -> String {
    let what = match e.kind() {
        std::io::ErrorKind::PermissionDenied => "acceso denegado".to_string(),
        std::io::ErrorKind::NotFound => "no existe".to_string(),
        std::io::ErrorKind::AlreadyExists => "ya existe".to_string(),
        _ => e.to_string(),
    };
    format!("{path}: {what}")
}

/// Contenido de una carpeta: carpetas primero, orden alfabético sin mayúsculas.
pub fn list_dir(path: &Path) -> Result<Vec<FsEntry>, String> {
    let label = path.display().to_string();
    let rd = std::fs::read_dir(path).map_err(|e| io_msg(&label, e))?;
    let mut entries = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(md) = e.metadata() else {
            entries.push(FsEntry { name, is_dir: false, size: 0, mtime_ms: 0, hidden: true });
            continue;
        };
        #[cfg(windows)]
        let hidden = {
            use std::os::windows::fs::MetadataExt;
            md.file_attributes() & 0x6 != 0 // oculto o sistema
        };
        #[cfg(not(windows))]
        let hidden = name.starts_with('.');
        entries.push(FsEntry { name, is_dir: md.is_dir(), size: if md.is_dir() { 0 } else { md.len() }, mtime_ms: mtime_ms(&md), hidden });
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(entries)
}

/// Accesos rápidos (Escritorio, Documentos, Descargas) del perfil que corre el proceso.
pub fn list_places() -> Vec<FsDrive> {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from) else {
        return Vec::new();
    };
    if home.to_string_lossy().to_lowercase().contains("systemprofile") {
        return Vec::new();
    }
    let mut xdg_dirs: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
    #[cfg(not(windows))]
    {
        let cfg_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        if let Ok(raw) = std::fs::read_to_string(cfg_home.join("user-dirs.dirs")) {
            for line in raw.lines() {
                let line = line.trim();
                if line.starts_with('#') || line.is_empty() {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    let val = v.trim().trim_matches('"');
                    let path = if let Some(rel) = val.strip_prefix("$HOME/") {
                        home.join(rel)
                    } else if val == "$HOME" {
                        home.clone()
                    } else {
                        PathBuf::from(val)
                    };
                    xdg_dirs.insert(k.trim().to_string(), path);
                }
            }
        }
    }

    let candidates = [
        ("Escritorio", "XDG_DESKTOP_DIR", "Desktop"),
        ("Documentos", "XDG_DOCUMENTS_DIR", "Documents"),
        ("Descargas", "XDG_DOWNLOAD_DIR", "Downloads"),
    ];
    let mut out = Vec::new();
    for (label, xdg_key, fallback) in candidates {
        let p = xdg_dirs
            .remove(xdg_key)
            .unwrap_or_else(|| home.join(fallback));
        if p.is_dir() {
            out.push(FsDrive {
                path: p.to_string_lossy().into_owned(),
                label: label.into(),
                total_bytes: 0,
                free_bytes: 0,
                kind: "place".into(),
            });
        }
    }
    out
}

#[cfg(windows)]
pub fn list_drives() -> Vec<FsDrive> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
        let pw = PCWSTR(wide.as_ptr());
        let kind = match unsafe { GetDriveTypeW(pw) } {
            2 => "removable",
            3 => "fixed",
            4 => "network",
            5 => "cdrom",
            6 => "fixed",
            _ => continue,
        };
        let mut label = String::new();
        let (mut total, mut free) = (0u64, 0u64);
        // Red: sin consultas (un recurso caído tarda segundos en responder).
        if kind != "network" {
            let mut name = [0u16; 261];
            if unsafe { GetVolumeInformationW(pw, Some(&mut name), None, None, None, None) }.is_ok() {
                let len = name.iter().position(|&c| c == 0).unwrap_or(0);
                label = String::from_utf16_lossy(&name[..len]);
            }
            let _ = unsafe { GetDiskFreeSpaceExW(pw, Some(&mut free), Some(&mut total), None) };
        }
        if label.is_empty() {
            label = match kind {
                "removable" => "Extraíble",
                "network" => "Red",
                "cdrom" => "CD/DVD",
                _ => "Disco local",
            }
            .into();
        }
        out.push(FsDrive { path: root, label, total_bytes: total, free_bytes: free, kind: kind.into() });
    }
    out
}

#[cfg(not(windows))]
pub fn list_drives() -> Vec<FsDrive> {
    use std::ffi::CString;

    let mut out = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    let mut seen_btrfs_devs = std::collections::HashSet::new();
    let allowed_fs = [
        "ext4", "ext3", "ext2", "btrfs", "xfs", "f2fs", "zfs", "ntfs", "ntfs3", "fuseblk",
        "vfat", "exfat", "nfs", "nfs4", "cifs", "smb3",
    ];

    if let Ok(mounts) = std::fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 3 {
                continue;
            }
            let dev = parts[0];
            let mount = parts[1].replace("\\040", " ");
            let fstype = parts[2];

            if !allowed_fs.contains(&fstype) {
                continue;
            }
            if mount.starts_with("/boot")
                || mount.starts_with("/var/")
                || mount.starts_with("/snap/")
                || mount == "/srv"
                || mount == "/root"
            {
                continue;
            }
            if fstype == "btrfs" && !seen_btrfs_devs.insert(dev.to_string()) && mount != "/" {
                // Evitar duplicados de subvolúmenes Btrfs del mismo dispositivo físico.
                continue;
            }
            if !seen_paths.insert(mount.clone()) {
                continue;
            }

            let kind = if matches!(fstype, "nfs" | "nfs4" | "cifs" | "smb3") {
                "network"
            } else if mount.starts_with("/run/media") || mount.starts_with("/media") || mount.starts_with("/mnt") {
                "removable"
            } else {
                "fixed"
            };

            let (mut total_bytes, mut free_bytes) = (0u64, 0u64);
            if kind != "network" {
                if let Ok(c_path) = CString::new(mount.as_str()) {
                    unsafe {
                        let mut st: libc::statvfs = std::mem::zeroed();
                        if libc::statvfs(c_path.as_ptr(), &mut st) == 0 {
                            let frsize = st.f_frsize as u64;
                            total_bytes = (st.f_blocks as u64).saturating_mul(frsize);
                            free_bytes = (st.f_bavail as u64).saturating_mul(frsize);
                        }
                    }
                }
            }

            let label = if mount == "/" {
                "Sistema (/)".into()
            } else {
                std::path::Path::new(&mount)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&mount)
                    .to_string()
            };

            out.push(FsDrive {
                path: mount,
                label,
                total_bytes,
                free_bytes,
                kind: kind.into(),
            });
        }
    }

    if out.is_empty() {
        out.push(FsDrive {
            path: "/".into(),
            label: "/".into(),
            total_bytes: 0,
            free_bytes: 0,
            kind: "fixed".into(),
        });
    }
    out
}

/// Tamaño legible ("1,2 MB").
pub fn human_size(bytes: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{:.1} {}", v, U[i]).replace('.', ",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_blocks_escapes() {
        assert_eq!(sanitize_rel("a/b.txt"), Some(vec!["a".into(), "b.txt".into()]));
        assert_eq!(sanitize_rel("a\\b.txt"), Some(vec!["a".into(), "b.txt".into()]));
        assert_eq!(sanitize_rel("../x"), None);
        assert_eq!(sanitize_rel("a/../../x"), None);
        assert_eq!(sanitize_rel("C:\\Windows\\x"), None);
        assert_eq!(sanitize_rel("/etc/passwd"), None);
        assert_eq!(sanitize_rel(""), None);
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("agentdesk-fs-test-{name}-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Copia de punta a punta: host envía una carpeta, el visor la recibe donde la pidió.
    #[tokio::test]
    async fn pull_roundtrip_with_conflicts() {
        let src = tmp("src");
        std::fs::create_dir_all(src.join("dir/sub")).unwrap();
        std::fs::create_dir_all(src.join("dir/empty")).unwrap();
        let big: Vec<u8> = (0..(CHUNK * 3 + 17)).map(|i| (i % 251) as u8).collect();
        std::fs::write(src.join("dir/sub/big.bin"), &big).unwrap();
        std::fs::write(src.join("dir/zero.txt"), b"").unwrap();
        std::fs::write(src.join("solo.txt"), b"hola").unwrap();
        let dst = tmp("dst");
        std::fs::write(dst.join("solo.txt"), b"viejo").unwrap();

        let (mut host, mut host_out, _host_ev) = FsEngine::new(FsRole::Host { allow: true });
        let (mut viewer, mut viewer_out, mut viewer_ev) = FsEngine::new(FsRole::Viewer);
        let job = Uuid::new_v4();
        viewer.pull(
            job,
            vec![src.join("dir").to_string_lossy().into(), src.join("solo.txt").to_string_lossy().into()],
            dst.clone(),
            FsConflict::KeepBoth,
        );
        // Bombea mensajes entre ambos motores hasta que el visor termine.
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut finished = None;
        while finished.is_none() && Instant::now() < deadline {
            tokio::select! {
                Some(DataPacket::Control(m)) = viewer_out.recv() => host.handle_or_hello(m),
                Some(DataPacket::Control(m)) = host_out.recv() => viewer.handle(m),
                Some(ev) = viewer_ev.recv() => {
                    if let FsEvent::Finished { ok, message, incoming: true, .. } = ev {
                        finished = Some((ok, message));
                    }
                }
            }
        }
        let (ok, msg) = finished.expect("terminó");
        assert!(ok, "{msg}");
        assert_eq!(std::fs::read(dst.join("dir/sub/big.bin")).unwrap(), big);
        assert_eq!(std::fs::read(dst.join("dir/zero.txt")).unwrap(), b"");
        assert!(dst.join("dir/empty").is_dir());
        assert_eq!(std::fs::read(dst.join("solo.txt")).unwrap(), b"viejo");
        assert_eq!(std::fs::read(dst.join("solo (2).txt")).unwrap(), b"hola");
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
    }

    /// El visor rechaza archivos que no pidió.
    #[tokio::test]
    async fn viewer_rejects_unrequested_dir() {
        let (mut viewer, mut out, _ev) = FsEngine::new(FsRole::Viewer);
        let job = Uuid::new_v4();
        viewer.handle(ControlMessage::FsJobStart {
            job,
            dest: FsDest::Dir("C:\\Windows".into()),
            conflict: FsConflict::Overwrite,
            total_bytes: 1,
            total_files: 1,
        });
        match out.recv().await {
            Some(DataPacket::Control(ControlMessage::FsJobResult { ok: false, .. })) => {}
            other => panic!("esperaba rechazo, llegó {other:?}"),
        }
    }

    impl FsEngine {
        fn handle_or_hello(&mut self, m: ControlMessage) {
            self.handle(m)
        }
    }
}
