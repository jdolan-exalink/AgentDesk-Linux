//! Automatización (0.2.0): tareas con campos (desde plantillas o escritas por la
//! IA) firmadas por un admin, ejecución en uno o muchos equipos (por etapas, con
//! freno y cola para los apagados), políticas por grupo, ejecuciones con
//! aprobación y el asistente con el resumen del día.
//!
//! La firma la hace este cliente con una clave local (DPAPI) que nunca sale de
//! la PC: el servidor solo guarda la firma y los equipos la verifican.

use crate::ai_config::{drop_btn, drop_item, drop_list, field_label};
use crate::theme::Palette;
use crate::ui::*;
use crate::Client;
use agentdesk_protocol::{
    AssistantPlan, AssistantRequest, AssistantResponse, DailyBriefDto, EndorseSignerRequest, GenerateScriptRequest,
    MaintenanceWindow, RegisterSignerRequest, RolloutOptions, RunScriptRequest, ScriptDto, ScriptRunDto, ScriptScheduleDto,
    SignTaskRequest, SignerCert, TaskParamDef, TaskPayload, TaskSignature, TaskSignerDto, TaskTemplateDto, UpdateScheduleRequest,
    UpsertScriptRequest,
};
use base64::Engine;
use chrono::{Local, TimeZone};
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptTarget {
    None,
    Device(Uuid),
    Group(Uuid),
}

pub const SHELLS: [(&str, &str); 3] = [("powershell", "PowerShell"), ("cmd", "cmd"), ("bash", "bash (Linux)")];
/// Cuándo: -1 = ahora; 0 = una vez; si no, cada N minutos.
const WHEN: [(i32, &str); 7] =
    [(-1, "Ahora"), (0, "Una vez"), (60, "Cada hora"), (360, "Cada 6 h"), (1440, "Todos los días"), (10080, "Cada semana"), (43200, "Cada mes")];
const WINDOWS: [(Option<(i32, i32)>, &str); 4] =
    [(None, "Sin ventana"), (Some((22 * 60, 6 * 60)), "22:00 a 06:00"), (Some((20 * 60, 7 * 60)), "20:00 a 07:00"), (Some((13 * 60, 14 * 60)), "13:00 a 14:00")];

fn when_label(w: i32) -> &'static str {
    WHEN.iter().find(|(k, _)| *k == w).map(|(_, l)| *l).unwrap_or("Ahora")
}

/// Próxima hora local "HH:MM" (hoy si todavía no pasó; si no, mañana) en UTC.
pub fn next_local_time(hhmm: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let (h, m) = hhmm.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
    if h > 23 || m > 59 {
        return None;
    }
    let now = Local::now();
    let today = now.date_naive().and_hms_opt(h, m, 0)?;
    let mut at = Local.from_local_datetime(&today).single()?;
    if at <= now {
        at += chrono::Duration::days(1);
    }
    Some(at.with_timezone(&chrono::Utc))
}

fn every_label(m: i32) -> String {
    match m {
        0 => "una vez".into(),
        60 => "cada hora".into(),
        1440 => "todos los días".into(),
        10080 => "cada semana".into(),
        43200 => "cada mes".into(),
        m if m % 60 == 0 => format!("cada {} h", m / 60),
        m => format!("cada {m} min"),
    }
}

fn template_icon(icon: &str) -> IconName {
    match icon {
        "package" => IconName::Package,
        "download" => IconName::Download,
        "trash" => IconName::Trash,
        "search" => IconName::ScanSearch,
        "disk" => IconName::HardDrive,
        "broom" => IconName::Eraser,
        "heart" => IconName::Stethoscope,
        "refresh" => IconName::RefreshCw,
        "rotate" => IconName::RotateCcw,
        "printer" => IconName::Printer,
        "power" => IconName::Power,
        "shield" => IconName::ShieldCheck,
        _ => IconName::Zap,
    }
}

fn task_icon(s: &ScriptDto) -> IconName {
    match s.template.as_str() {
        "" => {
            if s.kind == "check" {
                IconName::Gauge
            } else if s.shell == "bash" {
                IconName::SquareTerminal
            } else {
                IconName::FileCode
            }
        }
        "install" => IconName::Package,
        "download" => IconName::Download,
        "uninstall" => IconName::Trash,
        "installed" => IconName::ScanSearch,
        "disk" => IconName::HardDrive,
        "cleanup" => IconName::Eraser,
        "health" => IconName::Stethoscope,
        "updates" => IconName::RefreshCw,
        "service" => IconName::RotateCcw,
        "spooler" => IconName::Printer,
        "reboot" => IconName::Power,
        "security" => IconName::ShieldCheck,
        _ => IconName::Zap,
    }
}

/// Estado de un equipo dentro de una ejecución: (texto, color).
fn result_look(status: &str, p: Palette) -> (&'static str, u32, u32) {
    match status {
        "ok" => ("OK", p.success, p.badge_ok_bg),
        "warning" => ("Aviso", p.warning, p.warn_soft),
        "critical" => ("Crítico", p.danger, p.bad_soft),
        "failed" => ("Error", p.danger, p.bad_soft),
        "blocked" => ("Rechazada", p.warning, p.warn_soft),
        "queued" => ("En cola", p.accent, p.active),
        "running" => ("Ejecutando", p.accent, p.active),
        "pending" | "waiting" => ("Esperando", p.muted, p.canvas),
        "offline" => ("Desconectado", p.muted, p.canvas),
        "expired" => ("No volvió", p.muted, p.canvas),
        "skipped" => ("Omitido", p.muted, p.canvas),
        "cancelled" => ("Cancelada", p.muted, p.canvas),
        _ => ("—", p.muted, p.canvas),
    }
}

pub struct ChatTurn {
    pub ask: String,
    pub reply: String,
    pub plan: Option<AssistantPlan>,
    pub outcome: Option<String>,
}

/// Estado de la página (lo que no estaba antes de 0.2.0).
pub struct AutoState {
    pub tab: &'static str,
    pub templates: Vec<TaskTemplateDto>,
    pub signers: Vec<TaskSignerDto>,
    pub my_pubkey: Option<String>,
    pub kind: &'static str,
    pub dangerous: bool,
    pub params: Vec<TaskParamDef>,
    pub template: String,
    pub version: i32,
    pub values: Vec<(String, Entity<InputState>)>,
    pub every: i32,
    pub window: Option<(i32, i32)>,
    pub pilot: i32,
    pub stop_pct: i32,
    pub parallel: i32,
    pub queue: bool,
    pub remediation: Option<Uuid>,
    pub auto_fix: bool,
    pub signers_open: bool,
    pub assistant_in: Entity<InputState>,
    pub chat: Vec<ChatTurn>,
    pub busy: bool,
    pub brief: Option<DailyBriefDto>,
    pub brief_busy: bool,
    pub security: Option<agentdesk_protocol::SecurityOverviewDto>,
    pub security_busy: bool,
}

pub fn new_auto_state(window: &mut Window, cx: &mut Context<Client>) -> AutoState {
    AutoState {
        tab: "tasks",
        templates: Vec::new(),
        signers: Vec::new(),
        my_pubkey: None,
        kind: "action",
        dangerous: false,
        params: Vec::new(),
        template: String::new(),
        version: 0,
        values: Vec::new(),
        every: -1,
        window: None,
        pilot: 0,
        stop_pct: 20,
        parallel: 25,
        queue: true,
        remediation: None,
        auto_fix: false,
        signers_open: false,
        assistant_in: cx.new(|cx| {
            InputState::new(window, cx).placeholder("Pedile algo al asistente. Ej.: instalá 7-Zip en todo el grupo ALBA")
        }),
        chat: Vec::new(),
        busy: false,
        brief: None,
        brief_busy: false,
        security: None,
        security_busy: false,
    }
}

// ---------------------------------------------------------------------------
// HTTP y clave de firma (se usan en segundo plano)
// ---------------------------------------------------------------------------

fn http() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder().timeout(Duration::from_secs(150)).build().unwrap_or_default()
}

fn api_err(r: reqwest::blocking::Response) -> String {
    let code = r.status();
    let txt = r.text().unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(&txt)
        .ok()
        .and_then(|v| v.get("error").or_else(|| v.get("message")).and_then(|m| m.as_str().map(|s| s.to_string())))
        .unwrap_or_else(|| if txt.is_empty() { code.to_string() } else { txt })
}

fn get_json<R: serde::de::DeserializeOwned>(base: &str, tok: &str, path: &str) -> Result<R, String> {
    let r = http().get(format!("{base}{path}")).bearer_auth(tok).send().map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(api_err(r));
    }
    r.json::<R>().map_err(|e| e.to_string())
}

fn send_json<T: serde::Serialize, R: serde::de::DeserializeOwned>(
    method: reqwest::Method,
    base: &str,
    tok: &str,
    path: &str,
    body: &T,
) -> Result<R, String> {
    let r = http().request(method, format!("{base}{path}")).bearer_auth(tok).json(body).send().map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(api_err(r));
    }
    r.json::<R>().map_err(|e| e.to_string())
}

fn post_json<T: serde::Serialize, R: serde::de::DeserializeOwned>(base: &str, tok: &str, path: &str, body: &T) -> Result<R, String> {
    send_json(reqwest::Method::POST, base, tok, path, body)
}

fn signing_key_path() -> std::path::PathBuf {
    crate::config::DesktopConfig::config_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default()
        .join("task-signing.key")
}

/// La clave de firma de tareas de este usuario en esta PC (la crea la primera vez).
fn signing_identity(create: bool) -> Option<agentdesk_identity::DeviceIdentity> {
    let p = signing_key_path();
    if !create && !p.exists() {
        return None;
    }
    agentdesk_identity::DeviceIdentity::load_or_create(&p).ok()
}

fn pubkey_b64(id: &agentdesk_identity::DeviceIdentity) -> String {
    base64::engine::general_purpose::STANDARD.encode(hex::decode(id.public_key_hex()).unwrap_or_default())
}

fn sign_b64(id: &agentdesk_identity::DeviceIdentity, msg: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(id.sign(msg))
}

fn payload_of(org: Uuid, s: &ScriptDto) -> TaskPayload {
    TaskPayload {
        task_id: s.id,
        org_id: org,
        version: s.version,
        name: s.name.clone(),
        kind: s.kind.clone(),
        shell: s.shell.clone(),
        body: s.body.clone(),
        params: s.params.clone(),
        timeout_secs: s.timeout_secs,
        dangerous: s.dangerous,
    }
}

/// Registra la clave (si hace falta) y firma la tarea. Devuelve la tarea firmada.
fn sign_task_blocking(base: &str, tok: &str, org: Uuid, me: &str, s: &ScriptDto) -> Result<ScriptDto, String> {
    let id = signing_identity(true).ok_or("no se pudo crear la clave de firma en esta PC")?;
    let pk = pubkey_b64(&id);
    let signer: TaskSignerDto = post_json(base, tok, "/api/v1/task-signers", &RegisterSignerRequest { name: me.to_string(), pubkey: pk.clone() })?;
    if !signer.active {
        return Err("tu clave de firma está esperando que otro admin la autorice".into());
    }
    let sig = TaskSignature { signer: pk, signature: sign_b64(&id, &payload_of(org, s).signing_bytes()) };
    post_json(base, tok, &format!("/api/v1/scripts/{}/sign", s.id), &SignTaskRequest { version: s.version, signature: sig })
}

impl Client {
    fn api_ctx(&self, cx: &mut Context<Self>) -> Option<(String, String, Uuid, String)> {
        let a = self.auth.as_ref()?;
        Some((self.base_url(cx), a.token.clone(), a.user.organization_id, a.user.display_name.clone()))
    }

    pub fn load_scripts(&mut self, cx: &mut Context<Self>) {
        let Some((base, tok, _, _)) = self.api_ctx(cx) else { return };
        let need_templates = self.auto.templates.is_empty();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let scripts: Vec<ScriptDto> = get_json(&base, &tok, "/api/v1/scripts").ok()?;
                    let runs: Vec<ScriptRunDto> = get_json(&base, &tok, "/api/v1/script-runs").unwrap_or_default();
                    let sch: Vec<ScriptScheduleDto> = get_json(&base, &tok, "/api/v1/script-schedules").unwrap_or_default();
                    let signers: Vec<TaskSignerDto> = get_json(&base, &tok, "/api/v1/task-signers").unwrap_or_default();
                    let tpl: Vec<TaskTemplateDto> =
                        if need_templates { get_json(&base, &tok, "/api/v1/task-templates").unwrap_or_default() } else { Vec::new() };
                    let me = signing_identity(false).map(|i| pubkey_b64(&i));
                    let sec: Option<agentdesk_protocol::SecurityOverviewDto> = get_json(&base, &tok, "/api/v1/automation/security").ok();
                    Some((scripts, runs, sch, signers, tpl, me, sec))
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some((s, r, sch, signers, tpl, me, sec)) = res {
                    if sec.is_some() {
                        this.auto.security = sec;
                    }
                    let pending = r.iter().any(|x| x.pending > 0);
                    this.scripts = s;
                    this.script_runs = r;
                    this.script_schedules = sch;
                    this.auto.signers = signers;
                    this.auto.my_pubkey = me;
                    if !tpl.is_empty() {
                        this.auto.templates = tpl;
                    }
                    if let Some(open) = this.script_run_open.as_ref().map(|r| r.id) {
                        this.open_script_run(open, cx);
                    }
                    // Mientras haya equipos ejecutando, refrescar cada 3 s.
                    if pending && this.page == crate::Page::Automation {
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_secs(3)).await;
                            this.update(cx, |this, cx| this.load_scripts(cx)).ok();
                        })
                        .detach();
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn open_script_run(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let Some((base, tok, _, _)) = self.api_ctx(cx) else { return };
        cx.spawn(async move |this, cx| {
            let res: Option<ScriptRunDto> =
                cx.background_executor().spawn(async move { get_json(&base, &tok, &format!("/api/v1/script-runs/{id}")).ok() }).await;
            this.update(cx, |this, cx| {
                if let Some(r) = res {
                    this.script_run_open = Some(r);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Campos para completar al ejecutar (uno por cada campo de la tarea).
    fn rebuild_values(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.auto.values = self
            .auto
            .params
            .iter()
            .map(|d| {
                let ph = if d.help.is_empty() { d.label.clone() } else { d.help.clone() };
                let def = d.default.clone();
                (d.name.clone(), cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(def)))
            })
            .collect();
    }

    fn select_script(&mut self, s: Option<ScriptDto>, window: &mut Window, cx: &mut Context<Self>) {
        let (name, body, shell, id) = match &s {
            Some(s) => (s.name.clone(), s.body.clone(), s.shell.clone(), Some(s.id)),
            None => (String::new(), String::new(), "powershell".into(), None),
        };
        self.script_sel = id;
        self.script_shell = SHELLS.iter().find(|(k, _)| *k == shell).map(|(k, _)| *k).unwrap_or("powershell");
        self.script_name_in.update(cx, |st, cx| st.set_value(name, window, cx));
        self.script_body_in.update(cx, |st, cx| st.set_value(body, window, cx));
        self.auto.kind = if s.as_ref().is_some_and(|s| s.kind == "check") { "check" } else { "action" };
        self.auto.dangerous = s.as_ref().is_some_and(|s| s.dangerous);
        self.auto.params = s.as_ref().map(|s| s.params.clone()).unwrap_or_default();
        self.auto.template = s.as_ref().map(|s| s.template.clone()).unwrap_or_default();
        self.auto.version = s.as_ref().map(|s| s.version).unwrap_or(0);
        self.rebuild_values(window, cx);
        self.script_status.clear();
        cx.notify();
    }

    /// Carga un borrador (plantilla o IA) en el editor, sin guardarlo.
    fn load_draft(&mut self, d: &UpsertScriptRequest, window: &mut Window, cx: &mut Context<Self>) {
        self.script_sel = None;
        self.script_shell = SHELLS.iter().find(|(k, _)| *k == d.shell).map(|(k, _)| *k).unwrap_or("powershell");
        self.script_name_in.update(cx, |st, cx| st.set_value(d.name.clone(), window, cx));
        self.script_body_in.update(cx, |st, cx| st.set_value(d.body.clone(), window, cx));
        self.auto.kind = if d.kind.as_deref() == Some("check") { "check" } else { "action" };
        self.auto.dangerous = d.dangerous.unwrap_or(false);
        self.auto.params = d.params.clone().unwrap_or_default();
        self.auto.template = d.template.clone().unwrap_or_default();
        self.auto.version = 0;
        self.rebuild_values(window, cx);
        cx.notify();
    }

    fn use_template(&mut self, t: &TaskTemplateDto, window: &mut Window, cx: &mut Context<Self>) {
        // La variante del sistema del destino elegido (Windows si no hay).
        let linux = match self.script_target {
            ScriptTarget::Device(d) => self
                .devices
                .iter()
                .find(|x| x.id == d)
                .is_some_and(|x| crate::os_icons::os_family(&x.os_name) != crate::os_icons::OsFamily::Windows),
            _ => false,
        };
        let v = t.variants.iter().find(|v| (v.shell == "bash") == linux).or_else(|| t.variants.first()).cloned();
        if let Some(v) = v {
            self.load_draft(&v, window, cx);
            self.script_status = format!("Plantilla «{}»: guardala y firmala para usarla.", t.name);
        }
    }

    /// Cambia entre la variante Windows/Linux de la plantilla del borrador.
    fn switch_variant(&mut self, shell: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.script_shell = shell;
        if self.script_sel.is_none() && !self.auto.template.is_empty() {
            if let Some(t) = self.auto.templates.iter().find(|t| t.id == self.auto.template).cloned() {
                if let Some(v) = t.variants.iter().find(|v| (v.shell == "bash") == (shell == "bash")).cloned() {
                    self.load_draft(&v, window, cx);
                }
            }
        }
        cx.notify();
    }

    /// Abre Automatización con un equipo ya elegido como destino.
    pub fn open_scripts_for_device(&mut self, device_id: Uuid, cx: &mut Context<Self>) {
        self.script_target = ScriptTarget::Device(device_id);
        self.auto.tab = "tasks";
        if let Some(d) = self.devices.iter().find(|d| d.id == device_id) {
            if crate::os_icons::os_family(&d.os_name) != crate::os_icons::OsFamily::Windows && self.script_sel.is_none() {
                self.script_shell = "bash";
            }
        }
        self.go(crate::Page::Automation, cx);
        self.load_scripts(cx);
    }

    fn draft_request(&self, cx: &mut Context<Self>) -> UpsertScriptRequest {
        let timeout = self.scripts.iter().find(|s| Some(s.id) == self.script_sel).map(|s| s.timeout_secs).unwrap_or(900);
        UpsertScriptRequest {
            name: self.script_name_in.read(cx).value().trim().to_string(),
            description: String::new(),
            shell: self.script_shell.to_string(),
            body: self.script_body_in.read(cx).value().to_string(),
            timeout_secs: Some(timeout),
            kind: Some(self.auto.kind.to_string()),
            params: Some(self.auto.params.clone()),
            dangerous: Some(self.auto.dangerous),
            template: Some(self.auto.template.clone()),
        }
    }

    /// Guarda la tarea y, si se pide, la firma con la clave de esta PC.
    fn save_script(&mut self, sign: bool, cx: &mut Context<Self>) {
        let Some((base, tok, org, me)) = self.api_ctx(cx) else { return };
        let req = self.draft_request(cx);
        if req.name.is_empty() || req.body.trim().is_empty() {
            self.script_status = "Poné un nombre y el contenido.".into();
            cx.notify();
            return;
        }
        let sel = self.script_sel;
        // Si no cambió nada y solo hay que firmar, no subir una versión nueva.
        let unchanged = self.scripts.iter().find(|s| Some(s.id) == sel).filter(|s| {
            s.name == req.name && s.body == req.body && s.shell == req.shell && s.kind == self.auto.kind && s.params == self.auto.params
                && s.dangerous == self.auto.dangerous
        });
        let unchanged = unchanged.cloned();
        self.script_status = if sign { "Guardando y firmando…".into() } else { "Guardando…".into() };
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let saved: ScriptDto = match (unchanged, sel) {
                        (Some(s), _) => s,
                        (None, Some(id)) => send_json(reqwest::Method::PUT, &base, &tok, &format!("/api/v1/scripts/{id}"), &req)?,
                        (None, None) => post_json(&base, &tok, "/api/v1/scripts", &req)?,
                    };
                    if sign {
                        return sign_task_blocking(&base, &tok, org, &me, &saved).map(|s| (s, true)).or_else(|e| Ok((saved, false)).and(Err(e)));
                    }
                    Ok::<_, String>((saved, false))
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok((s, signed)) => {
                        this.script_sel = Some(s.id);
                        this.auto.version = s.version;
                        this.script_status = if signed { format!("Guardada y firmada: {}", s.name) } else { format!("Guardada: {}", s.name) };
                    }
                    Err(e) => this.script_status = format!("No se pudo: {e}"),
                }
                this.load_scripts(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn delete_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((base, tok, _, _)), Some(id)) = (self.api_ctx(cx), self.script_sel) else { return };
        self.select_script(None, window, cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    let _ = http().delete(format!("{base}/api/v1/scripts/{id}")).bearer_auth(tok).send();
                })
                .await;
            this.update(cx, |this, cx| {
                this.script_status = "Tarea borrada".into();
                this.load_scripts(cx);
            })
            .ok();
        })
        .detach();
    }

    fn generate_script_with_ai(&mut self, cx: &mut Context<Self>) {
        let Some((base, tok, _, _)) = self.api_ctx(cx) else { return };
        let goal = self.script_goal_in.read(cx).value().trim().to_string();
        if goal.len() < 4 {
            self.script_status = "Escribí qué querés que haga la tarea (ej. \"revisar que el backup de anoche terminó\").".into();
            cx.notify();
            return;
        }
        let shell = self.script_shell.to_string();
        self.script_busy = true;
        self.script_status = "La IA está escribiendo la tarea…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res: Result<UpsertScriptRequest, String> = cx
                .background_executor()
                .spawn(async move { post_json(&base, &tok, "/api/v1/scripts/generate", &GenerateScriptRequest { goal, shell }) })
                .await;
            this.update(cx, |this, cx| {
                this.script_busy = false;
                match res {
                    Ok(g) => {
                        this.script_generated = Some(g);
                        this.script_status = "Listo: revisala antes de guardarla.".into();
                    }
                    Err(e) => this.script_status = format!("La IA no pudo escribirla: {e}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn run_values(&self, cx: &mut Context<Self>) -> BTreeMap<String, String> {
        self.auto
            .values
            .iter()
            .map(|(k, e)| (k.clone(), e.read(cx).value().trim().to_string()))
            .filter(|(_, v)| !v.is_empty())
            .collect()
    }

    fn run_selected_script(&mut self, cx: &mut Context<Self>) {
        let Some((base, tok, _, _)) = self.api_ctx(cx) else { return };
        let (device_ids, group_id) = match self.script_target {
            ScriptTarget::Device(d) => (vec![d], None),
            ScriptTarget::Group(g) => (Vec::new(), Some(g)),
            ScriptTarget::None => {
                self.script_status = "Elegí en qué equipo o grupo ejecutarla.".into();
                cx.notify();
                return;
            }
        };
        let body = self.script_body_in.read(cx).value().to_string();
        if body.trim().is_empty() {
            self.script_status = "La tarea está vacía.".into();
            cx.notify();
            return;
        }
        let every = self.auto.every;
        let schedule_at = if every < 0 {
            None
        } else {
            let Some(at) = next_local_time(&self.script_time_in.read(cx).value()) else {
                self.script_status = "Hora inválida: usá HH:MM (24 h).".into();
                cx.notify();
                return;
            };
            if self.script_sel.is_none() {
                self.script_status = "Para programarla, guardala primero.".into();
                cx.notify();
                return;
            }
            Some(at)
        };
        let tz = Local::now().offset().local_minus_utc() / 60;
        let req = RunScriptRequest {
            script_id: self.script_sel,
            name: Some(self.script_name_in.read(cx).value().trim().to_string()).filter(|s| !s.is_empty()),
            shell: Some(self.script_shell.to_string()),
            body: if self.script_sel.is_some() { None } else { Some(body) },
            device_ids,
            group_id,
            schedule_at,
            every_minutes: schedule_at.map(|_| every.max(0)),
            params: self.run_values(cx),
            rollout: Some(RolloutOptions {
                pilot_count: self.auto.pilot,
                pilot_wait_minutes: if self.auto.pilot > 0 { 10 } else { 0 },
                stop_fail_pct: self.auto.stop_pct,
                parallel: self.auto.parallel,
            }),
            window: self.auto.window.filter(|_| schedule_at.is_some()).map(|(s, e)| MaintenanceWindow { start_min: s, end_min: e, tz_offset_min: tz }),
            remediation_script_id: self.auto.remediation.filter(|_| self.auto.kind == "check"),
            auto_remediate: self.auto.auto_fix && self.auto.kind == "check",
            queue_hours: Some(if self.auto.queue { 48 } else { 0 }),
            all_devices: false,
        };
        self.script_status = if schedule_at.is_some() { "Programando…".into() } else { "Ejecutando…".into() };
        cx.notify();
        self.post_run(base, tok, req, cx);
    }

    fn post_run(&mut self, base: String, tok: String, req: RunScriptRequest, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res: Result<serde_json::Value, String> =
                cx.background_executor().spawn(async move { post_json(&base, &tok, "/api/v1/scripts/run", &req) }).await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(v) => {
                        if v.get("scheduled").and_then(|x| x.as_bool()) == Some(true) {
                            this.script_status = "Programada: la ves en Políticas.".into();
                        } else if v.get("awaiting_approval").and_then(|x| x.as_bool()) == Some(true) {
                            this.script_status = "Espera la aprobación de otro admin (en Ejecuciones).".into();
                        } else {
                            this.script_status = "En marcha: mirá el avance en Ejecuciones.".into();
                        }
                        if let Some(id) = v.get("run_id").and_then(|x| x.as_str()).and_then(|s| Uuid::parse_str(s).ok()) {
                            this.open_script_run(id, cx);
                        }
                        this.load_scripts(cx);
                    }
                    Err(e) => this.script_status = format!("No se pudo: {e}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn run_action(&mut self, id: Uuid, action: &'static str, cx: &mut Context<Self>) {
        let Some((base, tok, _, _)) = self.api_ctx(cx) else { return };
        cx.spawn(async move |this, cx| {
            let res: Result<serde_json::Value, String> = cx
                .background_executor()
                .spawn(async move { post_json(&base, &tok, &format!("/api/v1/script-runs/{id}/{action}"), &serde_json::json!({})) })
                .await;
            this.update(cx, |this, cx| {
                this.script_status = match (&res, action) {
                    (Ok(_), "approve") => "Aprobada: arranca ahora.".into(),
                    (Ok(_), "cancel") => "Cancelada.".into(),
                    (Ok(_), _) => "Reintentando en los equipos que fallaron.".into(),
                    (Err(e), _) => format!("No se pudo: {e}"),
                };
                if let Ok(v) = &res {
                    if let Some(nid) = v.get("run_id").and_then(|x| x.as_str()).and_then(|s| Uuid::parse_str(s).ok()) {
                        this.open_script_run(nid, cx);
                    }
                }
                this.load_scripts(cx);
                this.load_brief(false, cx);
            })
            .ok();
        })
        .detach();
    }

    fn set_schedule_enabled(&mut self, id: Uuid, enabled: bool, cx: &mut Context<Self>) {
        let Some((base, tok, _, _)) = self.api_ctx(cx) else { return };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    let _: Result<serde_json::Value, String> = send_json(
                        reqwest::Method::PATCH,
                        &base,
                        &tok,
                        &format!("/api/v1/script-schedules/{id}"),
                        &UpdateScheduleRequest { enabled: Some(enabled) },
                    );
                })
                .await;
            this.update(cx, |this, cx| this.load_scripts(cx)).ok();
        })
        .detach();
    }

    fn delete_schedule(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let Some((base, tok, _, _)) = self.api_ctx(cx) else { return };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    let _ = http().delete(format!("{base}/api/v1/script-schedules/{id}")).bearer_auth(tok).send();
                })
                .await;
            this.update(cx, |this, cx| this.load_scripts(cx)).ok();
        })
        .detach();
    }

    /// Crea (o registra) la clave de firma de este admin.
    fn create_signing_key(&mut self, cx: &mut Context<Self>) {
        let Some((base, tok, _, me)) = self.api_ctx(cx) else { return };
        cx.spawn(async move |this, cx| {
            let res: Result<TaskSignerDto, String> = cx
                .background_executor()
                .spawn(async move {
                    let id = signing_identity(true).ok_or("no se pudo crear la clave")?;
                    post_json(&base, &tok, "/api/v1/task-signers", &RegisterSignerRequest { name: me, pubkey: pubkey_b64(&id) })
                })
                .await;
            this.update(cx, |this, cx| {
                this.script_status = match res {
                    Ok(s) if s.active => "Tu clave de firma está activa: ya podés firmar tareas.".into(),
                    Ok(_) => "Clave creada: otro admin tiene que autorizarla (en Firmantes).".into(),
                    Err(e) => format!("No se pudo crear la clave: {e}"),
                };
                this.load_scripts(cx);
            })
            .ok();
        })
        .detach();
    }

    fn endorse(&mut self, target: TaskSignerDto, cx: &mut Context<Self>) {
        let Some((base, tok, org, _)) = self.api_ctx(cx) else { return };
        cx.spawn(async move |this, cx| {
            let res: Result<TaskSignerDto, String> = cx
                .background_executor()
                .spawn(async move {
                    let id = signing_identity(false).ok_or("esta PC no tiene tu clave de firma")?;
                    let msg = SignerCert::endorsement_bytes(org, &target.cert.pubkey, &target.cert.name);
                    post_json(
                        &base,
                        &tok,
                        &format!("/api/v1/task-signers/{}/endorse", target.id),
                        &EndorseSignerRequest { endorsed_by: pubkey_b64(&id), endorsement: sign_b64(&id, &msg) },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.script_status = match res {
                    Ok(s) => format!("{} ya puede firmar tareas.", s.cert.name),
                    Err(e) => format!("No se pudo autorizar: {e}"),
                };
                this.load_scripts(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn load_brief(&mut self, with_ai: bool, cx: &mut Context<Self>) {
        let Some((base, tok, _, _)) = self.api_ctx(cx) else { return };
        self.auto.brief_busy = with_ai;
        cx.spawn(async move |this, cx| {
            let res: Result<DailyBriefDto, String> = cx
                .background_executor()
                .spawn(async move {
                    if with_ai {
                        post_json(&base, &tok, "/api/v1/automation/brief/summary", &serde_json::json!({}))
                    } else {
                        get_json(&base, &tok, "/api/v1/automation/brief")
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.auto.brief_busy = false;
                if let Ok(mut b) = res {
                    if !with_ai {
                        b.ai_summary = this.auto.brief.as_ref().map(|x| x.ai_summary.clone()).unwrap_or_default();
                    }
                    this.auto.brief = Some(b);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn ask_assistant(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((base, tok, _, _)) = self.api_ctx(cx) else { return };
        let msg = self.auto.assistant_in.read(cx).value().trim().to_string();
        if msg.is_empty() || self.auto.busy {
            return;
        }
        self.auto.assistant_in.update(cx, |st, cx| st.set_value("", window, cx));
        let history: Vec<(String, String)> = self.auto.chat.iter().map(|t| (t.ask.clone(), t.reply.clone())).collect();
        self.auto.chat.push(ChatTurn { ask: msg.clone(), reply: String::new(), plan: None, outcome: None });
        self.auto.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res: Result<AssistantResponse, String> = cx
                .background_executor()
                .spawn(async move { post_json(&base, &tok, "/api/v1/automation/assistant", &AssistantRequest { message: msg, history }) })
                .await;
            this.update(cx, |this, cx| {
                this.auto.busy = false;
                if let Some(t) = this.auto.chat.last_mut() {
                    match res {
                        Ok(r) => {
                            t.reply = r.reply;
                            t.plan = r.plan;
                        }
                        Err(e) => t.reply = format!("No pude responder: {e}"),
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Aprobar el plan del asistente: crea y firma la tarea si hace falta, y la lanza.
    fn approve_plan(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some((base, tok, org, me)) = self.api_ctx(cx) else { return };
        let Some(plan) = self.auto.chat.get(idx).and_then(|t| t.plan.clone()) else { return };
        let Some(mut run) = plan.run.clone() else { return };
        let admin = self.is_admin();
        if let Some(t) = self.auto.chat.get_mut(idx) {
            t.outcome = Some("Lanzando…".into());
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res: Result<serde_json::Value, String> = cx
                .background_executor()
                .spawn(async move {
                    let mut task: Option<ScriptDto> = None;
                    if let Some(new) = &plan.new_task {
                        if !admin {
                            return Err("hace falta un admin para crear y firmar la tarea".into());
                        }
                        task = Some(post_json(&base, &tok, "/api/v1/scripts", new)?);
                    } else if plan.needs_signature {
                        if let Some(id) = plan.script_id {
                            task = Some(get_json(&base, &tok, "/api/v1/scripts").map(|v: Vec<ScriptDto>| v.into_iter().find(|s| s.id == id))?.ok_or("la tarea ya no existe")?);
                        }
                    }
                    if let Some(t) = task {
                        if admin && t.signature.is_none() {
                            let signed = sign_task_blocking(&base, &tok, org, &me, &t)?;
                            run.script_id = Some(signed.id);
                        } else {
                            run.script_id = Some(t.id);
                        }
                    }
                    post_json(&base, &tok, "/api/v1/scripts/run", &run)
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(t) = this.auto.chat.get_mut(idx) {
                    t.outcome = Some(match &res {
                        Ok(v) if v.get("scheduled").and_then(|x| x.as_bool()) == Some(true) => "Programada ✓ (en Políticas)".into(),
                        Ok(v) if v.get("awaiting_approval").and_then(|x| x.as_bool()) == Some(true) => "Espera la aprobación de otro admin".into(),
                        Ok(_) => "En marcha ✓ (en Ejecuciones)".into(),
                        Err(e) => format!("No se pudo: {e}"),
                    });
                }
                if let Ok(v) = &res {
                    if let Some(id) = v.get("run_id").and_then(|x| x.as_str()).and_then(|s| Uuid::parse_str(s).ok()) {
                        this.open_script_run(id, cx);
                    }
                }
                this.load_scripts(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Botón de arreglo del resumen del día: corre la tarea en esos equipos.
    fn run_fix(&mut self, script_id: Uuid, device_ids: Vec<Uuid>, cx: &mut Context<Self>) {
        let Some((base, tok, _, _)) = self.api_ctx(cx) else { return };
        let req = RunScriptRequest { script_id: Some(script_id), device_ids, queue_hours: Some(48), ..Default::default() };
        self.script_status = "Lanzando el arreglo…".into();
        self.post_run(base, tok, req, cx);
    }

    fn target_label(&self) -> (IconName, String) {
        match self.script_target {
            ScriptTarget::Device(d) => (
                IconName::Monitor,
                self.devices.iter().find(|x| x.id == d).map(|x| x.hostname.clone()).unwrap_or_else(|| "Equipo".into()),
            ),
            ScriptTarget::Group(g) => {
                let n = self.devices.iter().filter(|d| d.group_id == Some(g)).count();
                (
                    IconName::Folder,
                    self.groups.iter().find(|x| x.id == g).map(|x| format!("{} · {n}", x.name)).unwrap_or_else(|| "Grupo".into()),
                )
            }
            ScriptTarget::None => (IconName::Crosshair, "Elegí equipo o grupo".into()),
        }
    }

    fn target_count(&self) -> (usize, usize) {
        let ids: Vec<&agentdesk_protocol::DeviceDto> = match self.script_target {
            ScriptTarget::Device(d) => self.devices.iter().filter(|x| x.id == d).collect(),
            ScriptTarget::Group(g) => self.devices.iter().filter(|x| x.group_id == Some(g)).collect(),
            ScriptTarget::None => Vec::new(),
        };
        let on = ids.iter().filter(|d| d.status.to_lowercase().contains("online")).count();
        (ids.len(), on)
    }

    // -----------------------------------------------------------------------
    // Vistas
    // -----------------------------------------------------------------------

    /// Sección de automatización (página Automatización).
    pub fn render_scripts_section(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let tab = self.auto.tab;
        let approvals = self.script_runs.iter().filter(|r| r.status == "awaiting_approval").count();
        let tabs = seg(p).children([
            ("tasks", IconName::Package, "Tareas"),
            ("policies", IconName::Workflow, "Políticas por grupo"),
            ("runs", IconName::List, "Ejecuciones"),
            ("assistant", IconName::Bot, "Asistente y resumen del día"),
        ]
        .into_iter()
        .map(|(k, icon, label)| {
            seg_btn(SharedString::from(format!("auto-tab-{k}")), icon, label, tab == k, p)
                .when(k == "runs" && approvals > 0, |d| d.child(div().ml(px(-6.)).mt(px(-14.)).child(dot(p.warning))))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.auto.tab = k;
                    if k == "assistant" && this.auto.brief.is_none() {
                        this.load_brief(false, cx);
                    }
                    cx.notify();
                }))
        }));
        let head = div()
            .flex()
            .items_center()
            .gap_3()
            .child(section_head(IconName::Workflow, "Automatización", p))
            .child(tabs)
            .child(div().flex_1())
            .child(self.render_signer_chip(cx));
        let body = match tab {
            "policies" => self.render_policies(cx),
            "runs" => self.render_runs(cx),
            "assistant" => self.render_assistant(cx),
            _ => self.render_tasks(cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(head)
            .when(self.auto.signers_open, |d| d.child(self.render_signers(cx)))
            .child(body)
            .when(!self.script_status.is_empty() && tab != "tasks", |d| {
                d.child(div().text_xs().text_color(rgb(p.muted)).child(self.script_status.clone()))
            })
    }

    fn my_signer(&self) -> Option<&TaskSignerDto> {
        let me = self.auto.my_pubkey.as_ref()?;
        self.auto.signers.iter().find(|s| &s.cert.pubkey == me)
    }

    fn render_signer_chip(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = self.palette();
        let (icon, text, col) = match self.my_signer() {
            Some(s) if s.active => (IconName::ShieldCheck, "Tu firma está activa", p.success),
            Some(_) => (IconName::Clock, "Tu firma espera autorización", p.warning),
            None if self.is_admin() => (IconName::KeyRound, "Crear mi clave de firma", p.accent),
            None => (IconName::ShieldCheck, "Firmantes", p.muted),
        };
        let pending = self.auto.signers.iter().filter(|s| !s.active).count();
        let has_mine = self.my_signer().is_some();
        let admin = self.is_admin();
        div()
            .id("auto-signer")
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(30.))
            .px(px(10.))
            .rounded_full()
            .border_1()
            .border_color(rgb(p.border))
            .cursor_pointer()
            .text_xs()
            .font_medium()
            .text_color(rgb(col))
            .hover(|s| s.bg(rgb(p.raised)))
            .child(Icon::new(icon).size(px(14.)))
            .child(text)
            .when(pending > 0 && admin, |d| d.child(status_pill(format!("{pending}"), p.warning, p.warn_soft)))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !has_mine && admin {
                    this.create_signing_key(cx);
                }
                this.auto.signers_open = !this.auto.signers_open;
                cx.notify();
            }))
    }

    fn render_signers(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let mine_active = self.my_signer().is_some_and(|s| s.active);
        let me = self.auto.my_pubkey.clone();
        let mut c = card(p).flex().flex_col().gap(px(4.)).p(px(12.)).child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(Icon::new(IconName::ShieldCheck).size(px(16.)).text_color(rgb(p.accent)))
                .child(div().text_sm().font_semibold().child("Firmantes de tareas"))
                .child(div().flex_1())
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("Los equipos solo ejecutan tareas firmadas por estas claves. La clave vive en tu PC."),
                ),
        );
        if self.auto.signers.is_empty() {
            c = c.child(div().text_xs().text_color(rgb(p.muted)).child(
                "Todavía nadie firma tareas. El primer admin que crea su clave queda como raíz: los equipos la fijan la primera vez que ven una tarea firmada.",
            ));
        }
        for s in self.auto.signers.clone() {
            let sid = s.id;
            let is_me = me.as_ref() == Some(&s.cert.pubkey);
            let st = s.clone();
            c = c.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(34.))
                    .child(Icon::new(if s.active { IconName::ShieldCheck } else { IconName::Clock }).size(px(15.)).text_color(rgb(
                        if s.active { p.success } else { p.warning },
                    )))
                    .child(div().text_sm().font_medium().child(s.cert.name.clone()))
                    .when(is_me, |d| d.child(tag("vos", p)))
                    .when(s.cert.endorsed_by.is_none() && s.active, |d| d.child(tag("raíz", p)))
                    .child(div().font_family(MONO).text_xs().text_color(rgb(p.faint)).child(s.cert.pubkey.chars().take(12).collect::<String>() + "…"))
                    .child(div().flex_1())
                    .when(!s.active && mine_active && !is_me, |d| {
                        d.child(ghost_btn(SharedString::from(format!("sg-ok-{sid}")), Some(IconName::Check), "Autorizar", p).on_click(
                            cx.listener(move |this, _, _, cx| this.endorse(st.clone(), cx)),
                        ))
                    }),
            );
        }
        c
    }

    fn render_tasks(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let sel = self.script_sel;
        let admin = self.is_admin();

        // --- Plantillas ---
        let tiles = div().flex().flex_wrap().gap(px(8.)).children(self.auto.templates.clone().into_iter().map(|t| {
            let tt = t.clone();
            div()
                .id(SharedString::from(format!("tpl-{}", t.id)))
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(40.))
                .px(px(12.))
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.panel))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.raised)).border_color(rgb(p.accent)))
                .tooltip(tip(t.description.clone()))
                .child(Icon::new(template_icon(&t.icon)).size(px(16.)).text_color(rgb(if t.kind == "check" { p.warning } else { p.accent })))
                .child(div().text_sm().font_medium().child(t.name.clone()))
                .on_click(cx.listener(move |this, _, window, cx| this.use_template(&tt, window, cx)))
        }));

        // --- Biblioteca ---
        let mut lib = card(p).flex().flex_col().gap(px(2.)).p(px(8.)).w(px(260.)).flex_none().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(6.))
                .pb(px(4.))
                .child(div().text_sm().font_semibold().child("Mis tareas"))
                .when(admin, |d| {
                    d.child(icon_btn_sm("scr-new", IconName::Plus, "Tarea nueva en blanco", sel.is_none(), p).on_click(cx.listener(
                        |this, _, window, cx| this.select_script(None, window, cx),
                    )))
                }),
        );
        if self.scripts.is_empty() {
            lib = lib.child(div().px(px(6.)).py_2().text_xs().text_color(rgb(p.muted)).child("Elegí una plantilla de arriba o pedísela a la IA."));
        }
        for s in self.scripts.clone() {
            let on = sel == Some(s.id);
            let sc = s.clone();
            lib = lib.child(
                div()
                    .id(SharedString::from(format!("scr-{}", s.id)))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(34.))
                    .px(px(8.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(p.active)))
                    .hover(|d| d.bg(rgb(p.raised)))
                    .child(Icon::new(task_icon(&s)).size(px(15.)).text_color(rgb(if on { p.accent } else { p.muted })))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(s.name.clone()))
                    .when(s.dangerous, |d| d.child(Icon::new(IconName::TriangleAlert).size(px(13.)).text_color(rgb(p.warning))))
                    .child(
                        Icon::new(if s.signature.is_some() { IconName::ShieldCheck } else { IconName::KeyRound })
                            .size(px(13.))
                            .text_color(rgb(if s.signature.is_some() { p.success } else { p.faint })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.select_script(Some(sc.clone()), window, cx))),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(tiles)
            .child(div().flex().items_start().gap_3().child(lib).child(self.render_editor(cx)))
    }

    fn render_editor(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let sel = self.script_sel;
        let admin = self.is_admin();
        let current = self.scripts.iter().find(|s| Some(s.id) == sel).cloned();
        let signed = current.as_ref().is_some_and(|s| s.signature.is_some());
        let shell_seg = div().flex().gap(px(4.)).p(px(3.)).rounded(px(10.)).bg(rgb(p.raised)).children(SHELLS.iter().map(|(k, l)| {
            let on = self.script_shell == *k;
            let kk: &'static str = k;
            div()
                .id(SharedString::from(format!("scr-sh-{k}")))
                .px(px(10.))
                .h(px(28.))
                .flex()
                .items_center()
                .rounded(px(8.))
                .cursor_pointer()
                .text_xs()
                .font_medium()
                .text_color(rgb(if on { p.text } else { p.muted }))
                .when(on, |d| d.bg(rgb(p.canvas)).shadow_sm())
                .child(*l)
                .on_click(cx.listener(move |this, _, window, cx| this.switch_variant(kk, window, cx)))
        }));
        let kind_seg = seg(p)
            .child(seg_btn("scr-k-action", IconName::Zap, "Acción: hace algo", self.auto.kind == "action", p).on_click(cx.listener(
                |this, _, _, cx| {
                    this.auto.kind = "action";
                    cx.notify();
                },
            )))
            .child(seg_btn("scr-k-check", IconName::Gauge, "Chequeo: mide y avisa (ok / aviso / crítico)", self.auto.kind == "check", p)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.auto.kind = "check";
                    cx.notify();
                })));
        let danger = icon_btn_sm(
            "scr-danger",
            IconName::TriangleAlert,
            if self.auto.dangerous { "Peligrosa: pide la aprobación de otro admin" } else { "Marcar como peligrosa (pide doble aprobación)" },
            self.auto.dangerous,
            p,
        )
        .when(self.auto.dangerous, |d| d.text_color(rgb(p.warning)))
        .on_click(cx.listener(|this, _, _, cx| {
            this.auto.dangerous = !this.auto.dangerous;
            cx.notify();
        }));

        let generated = self.script_generated.clone();
        let params = self.auto.params.clone();
        let mut editor = card(p)
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .p(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Input::new(&self.script_goal_in).flex_1().min_w_0())
                    .child(
                        primary_btn("scr-ai", Some(IconName::Sparkles), if self.script_busy { "Escribiendo…" } else { "Pedírsela a la IA" }, p)
                            .on_click(cx.listener(|this, _, _, cx| this.generate_script_with_ai(cx))),
                    ),
            )
            .when_some(generated, |d, g| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .p(px(10.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(rgb(p.accent))
                        .bg(rgb(p.active))
                        .child(Icon::new(IconName::Sparkles).size(px(15.)).text_color(rgb(p.accent)))
                        .child(div().flex_1().min_w_0().text_xs().child(format!(
                            "La IA propone «{}». {}{}",
                            g.name,
                            g.description,
                            match g.params.as_ref().map(|p| p.len()).unwrap_or(0) {
                                0 => String::new(),
                                n => format!(" ({n} campos)"),
                            }
                        )))
                        .child(ghost_btn("scr-ai-use", Some(IconName::Check), "Usar", p).on_click(cx.listener(move |this, _, window, cx| {
                            let g = g.clone();
                            this.load_draft(&g, window, cx);
                            this.script_generated = None;
                            cx.notify();
                        })))
                        .child(icon_btn_sm("scr-ai-drop", IconName::X, "Descartar", false, p).on_click(cx.listener(|this, _, _, cx| {
                            this.script_generated = None;
                            cx.notify();
                        }))),
                )
            })
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(field_label("Nombre", p))
                            .child(Input::new(&self.script_name_in).w_full()),
                    )
                    .child(div().flex().flex_col().gap(px(5.)).child(field_label("Tipo", p)).child(kind_seg))
                    .child(div().flex().flex_col().gap(px(5.)).child(field_label("Sistema", p)).child(shell_seg))
                    .child(danger),
            );
        if !params.is_empty() {
            editor = editor.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(field_label("Campos", p))
                    .children(params.iter().map(|d| {
                        tag(format!("{} · AD_{}", if d.label.is_empty() { &d.name } else { &d.label }, d.name.to_uppercase()), p)
                    })),
            );
        }
        editor = editor
            .child(div().font_family(MONO).text_xs().child(Textarea::new(&self.script_body_in).h(px(140.))))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(admin, |d| {
                        d.child(ghost_btn("scr-save", Some(IconName::Save), "Guardar", p).on_click(cx.listener(|this, _, _, cx| this.save_script(false, cx))))
                            .child(
                                primary_btn(
                                    "scr-sign",
                                    Some(IconName::ShieldCheck),
                                    if signed { "Firmada ✓" } else { "Guardar y firmar" },
                                    p,
                                )
                                .when(signed, |d| d.opacity(0.6))
                                .on_click(cx.listener(|this, _, _, cx| this.save_script(true, cx))),
                            )
                    })
                    .when(!admin, |d| d.child(div().text_xs().text_color(rgb(p.muted)).child("Solo un admin crea, cambia o firma tareas.")))
                    .when(sel.is_some() && admin, |d| {
                        d.child(icon_btn_sm("scr-del", IconName::Trash, "Borrar tarea", false, p).on_click(cx.listener(
                            |this, _, window, cx| this.delete_script(window, cx),
                        )))
                    })
                    .child(div().flex_1())
                    .when_some(current.as_ref(), |d, s| {
                        d.child(
                            div().text_xs().text_color(rgb(if signed { p.success } else { p.warning })).child(if signed {
                                format!("v{} · firmada por {}", s.version, s.signer_name.clone().unwrap_or_default())
                            } else {
                                format!("v{} · sin firmar: los equipos nuevos la rechazan", s.version)
                            }),
                        )
                    }),
            )
            .child(self.render_launch(cx))
            .when(!self.script_status.is_empty(), |d| d.child(div().text_xs().text_color(rgb(p.muted)).child(self.script_status.clone())));
        editor
    }

    /// Fila de "ejecutar": campos, destino, cuándo y cómo lanzar.
    fn render_launch(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let (t_icon, t_label) = self.target_label();
        let (total, online) = self.target_count();
        let every = self.auto.every;
        let drop = self.script_drop;
        let target_list = drop.filter(|d| *d == "target").map(|_| {
            let mut l = drop_list("scr-target-list", 240., p);
            for g in self.groups.clone() {
                let gid = g.id;
                let n = self.devices.iter().filter(|d| d.group_id == Some(gid)).count();
                l = l.child(
                    drop_item(SharedString::from(format!("scr-tg-{gid}")), format!("Grupo {} · {n} equipos", g.name), self.script_target == ScriptTarget::Group(gid), p)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.script_target = ScriptTarget::Group(gid);
                            this.script_drop = None;
                            cx.notify();
                        })),
                );
            }
            for d in self.devices.clone() {
                let did = d.id;
                l = l.child(
                    drop_item(
                        SharedString::from(format!("scr-td-{did}")),
                        format!("{} · {}", d.hostname, crate::os_icons::os_label_short(&d.os_name)),
                        self.script_target == ScriptTarget::Device(did),
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.script_target = ScriptTarget::Device(did);
                        this.script_drop = None;
                        cx.notify();
                    })),
                );
            }
            l
        });
        let when_list = drop.filter(|d| *d == "when").map(|_| {
            drop_list("scr-when-list", 260., p).children(WHEN.iter().map(|(k, l)| {
                let kk = *k;
                drop_item(SharedString::from(format!("scr-w-{k}")), *l, every == *k, p).on_click(cx.listener(move |this, _, _, cx| {
                    this.auto.every = kk;
                    this.script_drop = None;
                    cx.notify();
                }))
            }))
        });
        let win_label = WINDOWS.iter().find(|(w, _)| *w == self.auto.window).map(|(_, l)| *l).unwrap_or("Sin ventana");
        let win_list = drop.filter(|d| *d == "window").map(|_| {
            drop_list("scr-win-list", 200., p).children(WINDOWS.iter().enumerate().map(|(i, (w, l))| {
                let ww = *w;
                drop_item(SharedString::from(format!("scr-win-{i}")), *l, self.auto.window == *w, p).on_click(cx.listener(move |this, _, _, cx| {
                    this.auto.window = ww;
                    this.script_drop = None;
                    cx.notify();
                }))
            }))
        });
        let fix_label = self
            .auto
            .remediation
            .and_then(|r| self.scripts.iter().find(|s| s.id == r))
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "Sin arreglo".into());
        let fix_list = drop.filter(|d| *d == "fix").map(|_| {
            let mut l = drop_list("scr-fix-list", 220., p).child(
                drop_item("scr-fix-none", "Sin arreglo", self.auto.remediation.is_none(), p).on_click(cx.listener(|this, _, _, cx| {
                    this.auto.remediation = None;
                    this.script_drop = None;
                    cx.notify();
                })),
            );
            for s in self.scripts.clone().into_iter().filter(|s| s.kind == "action") {
                let sid = s.id;
                l = l.child(drop_item(SharedString::from(format!("scr-fix-{sid}")), s.name.clone(), self.auto.remediation == Some(sid), p).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.auto.remediation = Some(sid);
                        this.script_drop = None;
                        cx.notify();
                    }),
                ));
            }
            l
        });
        let stepper = |id: &'static str, icon: IconName, label: String, tipx: &'static str, minus: fn(&mut AutoState), plus: fn(&mut AutoState), cx: &mut Context<Client>| {
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .h(px(32.))
                .px(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(p.border))
                .child(Icon::new(icon).size(px(14.)).text_color(rgb(p.muted)))
                .child(
                    icon_btn_sm(SharedString::from(format!("{id}-m")), IconName::Minus, tipx, false, p)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            minus(&mut this.auto);
                            cx.notify();
                        })),
                )
                .child(div().min_w(px(44.)).text_center().text_xs().font_medium().child(label))
                .child(icon_btn_sm(SharedString::from(format!("{id}-p")), IconName::Plus, tipx, false, p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        plus(&mut this.auto);
                        cx.notify();
                    },
                )))
        };
        let many = total > 1;
        let values = self.auto.values.clone();
        let params = self.auto.params.clone();
        let is_check = self.auto.kind == "check";
        let auto_fix = self.auto.auto_fix;
        let queue = self.auto.queue;
        let stop = self.auto.stop_pct;
        let pilot_lbl = if self.auto.pilot == 0 { "sin piloto".to_string() } else { format!("piloto {}", self.auto.pilot) };
        let par_lbl = format!("{} a la vez", self.auto.parallel);
        let pilot = stepper(
            "scr-pilot",
            IconName::Rocket,
            pilot_lbl,
            "Equipos de prueba antes del resto",
            |a| a.pilot = (a.pilot - 1).max(0),
            |a| a.pilot = (a.pilot + if a.pilot < 5 { 1 } else { 5 }).min(100),
            cx,
        );
        let par = stepper(
            "scr-par",
            IconName::Layers,
            par_lbl,
            "Equipos a la vez",
            |a| a.parallel = (a.parallel - 5).max(5),
            |a| a.parallel = (a.parallel + 5).min(100),
            cx,
        );

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .pt(px(10.))
            .border_t_1()
            .border_color(rgb(p.border))
            .when(!values.is_empty(), |d| {
                d.child(div().flex().flex_wrap().gap_3().children(values.iter().map(|(name, input)| {
                    let def = params.iter().find(|x| &x.name == name);
                    let label = def.map(|d| if d.label.is_empty() { d.name.clone() } else { d.label.clone() }).unwrap_or_else(|| name.clone());
                    let choices = def.map(|d| d.choices.join(" / ")).unwrap_or_default();
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .w(px(230.))
                        .child(div().text_xs().font_medium().text_color(rgb(p.muted)).child(if choices.is_empty() { label } else { format!("{label} ({choices})") }))
                        .child(Input::new(input).w_full())
                })))
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(drop_btn("scr-target", t_icon, t_label, drop == Some("target"), p).w(px(230.)).on_click(cx.listener(|this, _, _, cx| { this.script_drop = if this.script_drop == Some("target") { None } else { Some("target") }; cx.notify(); })))
                    .when(total > 0, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(dot(p.success))
                                .child(format!("{online}"))
                                .child(dot(p.faint))
                                .child(format!("{}", total - online)),
                        )
                    })
                    .child(drop_btn("scr-when", IconName::Clock, when_label(every), drop == Some("when"), p).w(px(160.)).on_click(cx.listener(|this, _, _, cx| { this.script_drop = if this.script_drop == Some("when") { None } else { Some("when") }; cx.notify(); })))
                    .when(every >= 0, |d| {
                        d.child(Input::new(&self.script_time_in).w(px(80.)))
                            .child(drop_btn("scr-window", IconName::Moon, win_label, drop == Some("window"), p).w(px(150.)).on_click(cx.listener(|this, _, _, cx| { this.script_drop = if this.script_drop == Some("window") { None } else { Some("window") }; cx.notify(); })))
                    })
                    .child(div().flex_1())
                    .child(
                        primary_btn(
                            "scr-run",
                            Some(if every < 0 { IconName::Play } else { IconName::CalendarClock }),
                            if every < 0 { "Ejecutar" } else { "Programar" },
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.run_selected_script(cx))),
                    ),
            )
            .when(many || every >= 0, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(pilot)
                        .child(par)
                        .child(
                            seg(p)
                                .child(div().px(px(6.)).child(Icon::new(IconName::Ban).size(px(14.)).text_color(rgb(p.muted))))
                                .children([0, 10, 20, 50].into_iter().map(|v| {
                                    div()
                                        .id(SharedString::from(format!("scr-stop-{v}")))
                                        .px(px(8.))
                                        .h(px(26.))
                                        .flex()
                                        .items_center()
                                        .rounded(px(7.))
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(rgb(if stop == v { p.text } else { p.muted }))
                                        .when(stop == v, |d| d.bg(rgb(p.canvas)).shadow_sm())
                                        .tooltip(tip(if v == 0 { "No frenar" } else { "Frenar si falla más de este %" }))
                                        .child(if v == 0 { "—".to_string() } else { format!("{v}%") })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.auto.stop_pct = v;
                                            cx.notify();
                                        }))
                                })),
                        )
                        .child(
                            icon_btn_sm(
                                "scr-queue",
                                if queue { IconName::Inbox } else { IconName::CircleX },
                                if queue { "Equipos apagados: esperan 48 h en cola" } else { "Equipos apagados: no se ejecuta" },
                                queue,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.auto.queue = !this.auto.queue;
                                cx.notify();
                            })),
                        )
                        .when(is_check, |d| {
                            d.child(drop_btn("scr-fix", IconName::WandSparkles, fix_label, drop == Some("fix"), p).w(px(200.)).on_click(cx.listener(|this, _, _, cx| { this.script_drop = if this.script_drop == Some("fix") { None } else { Some("fix") }; cx.notify(); })))
                                .child(
                                    icon_btn_sm(
                                        "scr-autofix",
                                        IconName::Zap,
                                        if auto_fix { "Arreglo automático (sin preguntar)" } else { "Arreglo con botón en la alerta" },
                                        auto_fix,
                                        p,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.auto.auto_fix = !this.auto.auto_fix;
                                        cx.notify();
                                    })),
                                )
                        }),
                )
            })
            .when_some(target_list, |d, l| d.child(l))
            .when_some(when_list, |d, l| d.child(l))
            .when_some(win_list, |d, l| d.child(l))
            .when_some(fix_list, |d, l| d.child(l))
    }


    /// Crea las tareas de "Actualizaciones de seguridad" (Windows y Linux), las firma y las
    /// programa todos los días a las 07:00 en todos los equipos.
    fn enable_daily_security(&mut self, cx: &mut Context<Self>) {
        let Some((base, tok, org, me)) = self.api_ctx(cx) else { return };
        let Some(tpl) = self.auto.templates.iter().find(|t| t.id == "security").cloned() else {
            self.script_status = "El servidor todavía no tiene la plantilla de seguridad (actualizalo a 0.2.1).".into();
            cx.notify();
            return;
        };
        let existing: Vec<ScriptDto> = self.scripts.iter().filter(|s| s.template == "security").cloned().collect();
        let Some(at) = next_local_time("07:00") else { return };
        self.auto.security_busy = true;
        self.script_status = "Activando el chequeo diario de seguridad…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res: Result<usize, String> = cx
                .background_executor()
                .spawn(async move {
                    let mut n = 0;
                    for v in &tpl.variants {
                        let task = match existing.iter().find(|s| s.shell == v.shell) {
                            Some(s) => s.clone(),
                            None => post_json::<_, ScriptDto>(&base, &tok, "/api/v1/scripts", v)?,
                        };
                        let task = if task.signature.is_none() { sign_task_blocking(&base, &tok, org, &me, &task)? } else { task };
                        let req = RunScriptRequest {
                            script_id: Some(task.id),
                            schedule_at: Some(at),
                            every_minutes: Some(1440),
                            queue_hours: Some(24),
                            all_devices: true,
                            ..Default::default()
                        };
                        let _: serde_json::Value = post_json(&base, &tok, "/api/v1/scripts/run", &req)?;
                        // Y una primera pasada ahora, para no esperar a mañana.
                        let now = RunScriptRequest { script_id: Some(task.id), queue_hours: Some(24), all_devices: true, ..Default::default() };
                        let _: serde_json::Value = post_json(&base, &tok, "/api/v1/scripts/run", &now)?;
                        n += 1;
                    }
                    Ok(n)
                })
                .await;
            this.update(cx, |this, cx| {
                this.auto.security_busy = false;
                this.script_status = match res {
                    Ok(_) => "Chequeo de seguridad activo: corre ahora y todos los días a las 07:00 en todos los equipos.".into(),
                    Err(e) => format!("No se pudo activar: {e}"),
                };
                this.load_scripts(cx);
            })
            .ok();
        })
        .detach();
    }

    fn render_security_card(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let active = self.script_schedules.iter().any(|s| s.template == "security" && s.enabled);
        let admin = self.is_admin();
        let busy = self.auto.security_busy;
        let sec = self.auto.security.clone().unwrap_or_default();
        let at_risk: Vec<agentdesk_protocol::DeviceSecurityDto> =
            sec.devices.iter().filter(|d| !d.kev.is_empty() || d.critical > 0 || d.important > 0).cloned().collect();
        let exploited = sec.devices.iter().filter(|d| !d.kev.is_empty()).count();
        let critical = sec.devices.iter().filter(|d| d.critical > 0).count();
        let checked = sec.devices.len();
        let mut c = card(p).flex().flex_col().gap(px(8.)).p(px(14.)).child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(Icon::new(IconName::ShieldCheck).size(px(18.)).text_color(rgb(if exploited > 0 { p.danger } else if active { p.success } else { p.muted })))
                .child(div().text_sm().font_semibold().child("Actualizaciones de seguridad"))
                .child(div().text_xs().text_color(rgb(p.muted)).child(if active {
                    "todos los días a las 07:00 en todos los equipos".to_string()
                } else {
                    "qué parches críticos faltan, cruzado con las vulnerabilidades que se están explotando".to_string()
                }))
                .child(div().flex_1())
                .when(checked > 0, |d| {
                    d.child(status_pill(format!("{exploited} explotadas"), p.danger, p.bad_soft))
                        .child(status_pill(format!("{critical} con críticas"), p.warning, p.warn_soft))
                        .child(status_pill(format!("{checked} revisados"), p.success, p.badge_ok_bg))
                })
                .when(!active && admin, |d| {
                    d.child(
                        primary_btn("sec-enable", Some(IconName::ShieldCheck), if busy { "Activando…" } else { "Activar chequeo diario" }, p)
                            .on_click(cx.listener(|this, _, _, cx| this.enable_daily_security(cx))),
                    )
                }),
        );
        if sec.kev_entries > 0 {
            c = c.child(div().text_xs().text_color(rgb(p.faint)).child(format!(
                "Catálogo de vulnerabilidades explotadas de CISA (KEV): {} entradas, actualizado {}",
                sec.kev_entries,
                sec.kev_updated_at.map(|t| t.with_timezone(&Local).format("%d/%m %H:%M").to_string()).unwrap_or_default()
            )));
        }
        for d in at_risk.into_iter().take(12) {
            let did = d.device_id;
            let kev = d.kev.iter().map(|k| if k.name.is_empty() { k.cve.clone() } else { format!("{} ({})", k.cve, k.name) }).collect::<Vec<_>>();
            let top: Vec<String> = d
                .updates
                .iter()
                .filter(|u| u.severity == "Critical" || !u.cves.is_empty())
                .take(3)
                .map(|u| if u.kb.is_empty() { u.title.clone() } else { format!("{} {}", u.kb, u.title) })
                .collect();
            let fix = self
                .scripts
                .iter()
                .find(|s| s.template == "updates" && ((s.shell == "bash") == (crate::os_icons::os_family(&d.os_name) != crate::os_icons::OsFamily::Windows)))
                .map(|s| s.id);
            c = c.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .py(px(6.))
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .child(crate::os_icons::device_os_icon("", &d.os_name, "desktop").size(px(15.)).text_color(rgb(p.muted)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().text_sm().font_medium().child(d.hostname.clone()))
                                    .when(!d.kev.is_empty(), |x| x.child(status_pill("explotada", p.danger, p.bad_soft)))
                                    .child(div().text_xs().text_color(rgb(p.muted)).child(format!(
                                        "{} críticas · {} importantes · {} otras",
                                        d.critical, d.important, d.other
                                    ))),
                            )
                            .when(!kev.is_empty(), |x| x.child(div().text_xs().text_color(rgb(p.danger)).truncate().child(kev.join(" · "))))
                            .when(kev.is_empty() && !top.is_empty(), |x| {
                                x.child(div().text_xs().text_color(rgb(p.muted)).truncate().child(top.join(" · ")))
                            }),
                    )
                    .when_some(fix, |x, sid| {
                        x.child(
                            ghost_btn(SharedString::from(format!("sec-fix-{did}")), Some(IconName::Download), "Instalar", p)
                                .on_click(cx.listener(move |this, _, _, cx| this.run_fix(sid, vec![did], cx))),
                        )
                    }),
            );
        }
        c
    }
    fn render_policies(&mut self, cx: &mut Context<Self>) -> Div {
        let sec_card = self.render_security_card(cx);
        div().flex().flex_col().gap_3().child(sec_card).child(self.render_policy_list(cx))
    }

    fn render_policy_list(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let mut c = card(p).flex().flex_col().p(px(8.));
        if self.script_schedules.is_empty() {
            c = c.child(div().p(px(10.)).text_sm().text_color(rgb(p.muted)).child(
                "No hay políticas. En Tareas elegí un grupo y \"Todos los días\" (o cada X horas) y tocá Programar: los equipos nuevos del grupo la heredan.",
            ));
        }
        let mut sched = self.script_schedules.clone();
        sched.sort_by(|a, b| a.target_label.cmp(&b.target_label).then(a.script_name.cmp(&b.script_name)));
        let mut last = String::new();
        for s in sched {
            if s.target_label != last {
                last = s.target_label.clone();
                c = c.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px(px(8.))
                        .pt(px(10.))
                        .pb(px(4.))
                        .child(Icon::new(if s.group_id.is_some() { IconName::Folder } else { IconName::Monitor }).size(px(14.)).text_color(rgb(p.muted)))
                        .child(div().text_xs().font_semibold().text_color(rgb(p.muted)).child(s.target_label.clone())),
                );
            }
            let sid = s.id;
            let en = s.enabled;
            let icon = self.scripts.iter().find(|x| x.id == s.script_id).map(task_icon).unwrap_or(IconName::CalendarClock);
            let mut detail = if en {
                format!("{} · próxima {}", every_label(s.every_minutes), s.next_run_at.with_timezone(&Local).format("%d/%m %H:%M"))
            } else {
                "pausada".into()
            };
            if let Some(w) = &s.window {
                detail.push_str(&format!(" · ventana {:02}:{:02}–{:02}:{:02}", w.start_min / 60, w.start_min % 60, w.end_min / 60, w.end_min % 60));
            }
            if let Some(r) = &s.remediation_name {
                detail.push_str(&format!(" · arreglo: {r}{}", if s.auto_remediate { " (automático)" } else { "" }));
            }
            let vals: Vec<String> = s.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
            if !vals.is_empty() {
                detail.push_str(&format!(" · {}", vals.join(", ")));
            }
            let chips = ["ok", "warning", "critical", "failed", "blocked", "queued"]
                .iter()
                .filter_map(|k| s.counts.get(*k).map(|n| (*k, *n)))
                .map(|(k, n)| {
                    let (_, fg, bg) = result_look(k, p);
                    status_pill(format!("{n}"), fg, bg)
                })
                .collect::<Vec<_>>();
            c = c.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .min_h(px(44.))
                    .px(px(8.))
                    .rounded(px(8.))
                    .hover(|d| d.bg(rgb(p.raised)))
                    .child(Icon::new(icon).size(px(16.)).text_color(rgb(if en { p.accent } else { p.faint })))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_sm().font_medium().truncate().child(s.script_name.clone()))
                            .child(div().text_xs().text_color(rgb(p.muted)).truncate().child(detail)),
                    )
                    .children(chips)
                    .when_some(s.last_run_id, |d, rid| {
                        d.child(icon_btn_sm(SharedString::from(format!("sch-last-{sid}")), IconName::Eye, "Ver la última ejecución", false, p).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.auto.tab = "runs";
                                this.open_script_run(rid, cx);
                            }),
                        ))
                    })
                    .child(
                        icon_btn_sm(SharedString::from(format!("sch-en-{sid}")), if en { IconName::Pause } else { IconName::Play }, if en { "Pausar" } else { "Reanudar" }, false, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.set_schedule_enabled(sid, !en, cx))),
                    )
                    .child(
                        icon_btn_sm(SharedString::from(format!("sch-del-{sid}")), IconName::Trash, "Borrar política", false, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.delete_schedule(sid, cx))),
                    ),
            );
        }
        c
    }

    fn render_runs(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let admin = self.is_admin();
        let mut runs = card(p).flex().flex_col().p(px(8.)).child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(6.))
                .pb(px(4.))
                .child(div().text_sm().font_semibold().child("Ejecuciones"))
                .child(icon_btn_sm("scr-refresh", IconName::RefreshCw, "Actualizar", false, p).on_click(cx.listener(|this, _, _, cx| this.load_scripts(cx)))),
        );
        if self.script_runs.is_empty() {
            runs = runs.child(div().px(px(6.)).py_2().text_xs().text_color(rgb(p.muted)).child("Sin ejecuciones todavía."));
        }
        let open_id = self.script_run_open.as_ref().map(|r| r.id);
        for r in self.script_runs.clone().into_iter().take(30) {
            let rid = r.id;
            let (icon, col) = match r.status.as_str() {
                "awaiting_approval" => (IconName::Hand, p.warning),
                "stopped" => (IconName::CircleStop, p.danger),
                "cancelled" => (IconName::Ban, p.muted),
                _ if r.pending > 0 => (IconName::LoaderCircle, p.accent),
                _ if r.queued > 0 => (IconName::Inbox, p.accent),
                _ if r.failed > 0 => (IconName::CircleAlert, p.warning),
                _ => (IconName::CircleCheck, p.success),
            };
            let total = r.total.max(1);
            let bar = div()
                .flex()
                .w(px(120.))
                .h(px(6.))
                .rounded_full()
                .overflow_hidden()
                .bg(rgb(p.raised))
                .child(div().h_full().w(px(120. * r.ok as f32 / total as f32)).bg(rgb(p.success)))
                .child(div().h_full().w(px(120. * r.warning as f32 / total as f32)).bg(rgb(p.warning)))
                .child(div().h_full().w(px(120. * r.failed as f32 / total as f32)).bg(rgb(p.danger)))
                .child(div().h_full().w(px(120. * r.queued as f32 / total as f32)).bg(rgb(p.accent)));
            let awaiting = r.status == "awaiting_approval";
            let active = matches!(r.status.as_str(), "running" | "awaiting_approval") && (r.pending > 0 || r.queued > 0 || awaiting);
            let can_retry = !active && r.failed > 0;
            runs = runs.child(
                div()
                    .id(SharedString::from(format!("run-{rid}")))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(40.))
                    .px(px(8.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(open_id == Some(rid), |d| d.bg(rgb(p.active)))
                    .hover(|d| d.bg(rgb(p.raised)))
                    .child(Icon::new(icon).size(px(16.)).text_color(rgb(col)))
                    .child(div().w(px(200.)).flex_none().truncate().text_sm().font_medium().child(r.script_name.clone()))
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(rgb(p.muted)).child(if r.stop_reason.is_empty() {
                        r.target_label.clone()
                    } else {
                        format!("{} · {}", r.target_label, r.stop_reason)
                    }))
                    .child(bar)
                    .child(div().w(px(110.)).text_xs().text_color(rgb(p.muted)).child(format!(
                        "{}/{}{}",
                        r.ok,
                        r.total,
                        if r.queued > 0 { format!(" · {} en cola", r.queued) } else { String::new() }
                    )))
                    .when(awaiting && admin, |d| {
                        d.child(ghost_btn(SharedString::from(format!("run-ok-{rid}")), Some(IconName::Check), "Aprobar", p).on_click(cx.listener(
                            move |this, _, _, cx| this.run_action(rid, "approve", cx),
                        )))
                    })
                    .when(active, |d| {
                        d.child(icon_btn_sm(SharedString::from(format!("run-x-{rid}")), IconName::CircleStop, "Cancelar", false, p).on_click(
                            cx.listener(move |this, _, _, cx| this.run_action(rid, "cancel", cx)),
                        ))
                    })
                    .when(can_retry, |d| {
                        d.child(icon_btn_sm(SharedString::from(format!("run-re-{rid}")), IconName::RotateCcw, "Reintentar en los que fallaron", false, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.run_action(rid, "retry", cx))))
                    })
                    .child(
                        div()
                            .w(px(80.))
                            .text_right()
                            .font_family(MONO)
                            .text_xs()
                            .text_color(rgb(p.faint))
                            .child(r.created_at.with_timezone(&Local).format("%d/%m %H:%M").to_string()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.script_run_open.as_ref().map(|x| x.id) == Some(rid) {
                            this.script_run_open = None;
                            cx.notify();
                        } else {
                            this.open_script_run(rid, cx);
                        }
                    })),
            );
            if open_id == Some(rid) {
                if let Some(detail) = self.script_run_open.clone() {
                    let mut box_ = div().flex().flex_col().gap(px(6.)).ml(px(34.)).mb_2().p(px(10.)).rounded(px(10.)).bg(rgb(p.raised));
                    if !detail.created_by_name.is_empty() || !detail.approved_by_name.is_empty() {
                        box_ = box_.child(div().text_xs().text_color(rgb(p.muted)).child(format!(
                            "Lanzada por {}{}",
                            if detail.created_by_name.is_empty() { "una política" } else { &detail.created_by_name },
                            if detail.approved_by_name.is_empty() { String::new() } else { format!(" · aprobada por {}", detail.approved_by_name) }
                        )));
                    }
                    for res in detail.results.into_iter().take(200) {
                        let (label, fg, bg) = result_look(&res.status, p);
                        let mut out = if res.summary.is_empty() {
                            let o = if res.stderr.trim().is_empty() { res.stdout.clone() } else { format!("{}\n{}", res.stdout, res.stderr) };
                            o.trim().chars().take(500).collect::<String>()
                        } else {
                            res.summary.clone()
                        };
                        if res.status == "blocked" && out.is_empty() {
                            out = res.stderr.clone();
                        }
                        box_ = box_.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(div().text_sm().font_medium().child(res.hostname.clone()))
                                        .child(status_pill(label, fg, bg))
                                        .when(res.stage == 1, |d| d.child(tag("piloto", p)))
                                        .when_some(res.exit_code, |d, c| {
                                            d.child(div().font_family(MONO).text_xs().text_color(rgb(p.faint)).child(format!("código {c}")))
                                        })
                                        .when_some(res.duration_ms, |d, ms| {
                                            d.child(div().text_xs().text_color(rgb(p.faint)).child(format!("{:.1} s", ms as f64 / 1000.0)))
                                        }),
                                )
                                .when(!out.is_empty(), |d| d.child(div().font_family(MONO).text_xs().text_color(rgb(p.muted)).child(out))),
                        );
                    }
                    runs = runs.child(box_);
                }
            }
        }
        runs
    }

    fn render_assistant(&mut self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        // --- Conversación ---
        let mut chat = card(p).flex_1().min_w_0().flex().flex_col().gap(px(10.)).p(px(14.)).child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(Icon::new(IconName::Bot).size(px(18.)).text_color(rgb(p.accent)))
                .child(div().text_sm().font_semibold().child("Asistente"))
                .child(div().text_xs().text_color(rgb(p.muted)).child("propone un plan; nada se ejecuta sin tu aprobación")),
        );
        if self.auto.chat.is_empty() {
            chat = chat.child(div().flex().flex_col().gap(px(6.)).children(
                [
                    "Instalá 7-Zip en todo el grupo ALBA",
                    "Revisá el disco de todos los equipos cada 6 horas y avisame",
                    "Actualizá Chrome los domingos a la noche en AXION",
                    "¿Qué equipos no se conectan hace una semana?",
                ]
                .into_iter()
                .enumerate()
                .map(|(i, s)| {
                    div()
                        .id(SharedString::from(format!("as-ex-{i}")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .hover(|d| d.bg(rgb(p.raised)).text_color(rgb(p.text)))
                        .child(Icon::new(IconName::Sparkles).size(px(13.)))
                        .child(s)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.auto.assistant_in.update(cx, |st, cx| st.set_value(s, window, cx));
                            this.ask_assistant(window, cx);
                        }))
                }),
            ));
        }
        let busy = self.auto.busy;
        let n = self.auto.chat.len();
        for (i, t) in self.auto.chat.iter().enumerate() {
            chat = chat.child(
                div()
                    .flex()
                    .justify_end()
                    .child(div().max_w(px(520.)).px(px(12.)).py(px(8.)).rounded(px(12.)).bg(rgb(p.accent)).text_color(rgb(0xFFFFFF)).text_sm().child(t.ask.clone())),
            );
            if t.reply.is_empty() && busy && i + 1 == n {
                chat = chat.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(Icon::new(IconName::LoaderCircle).size(px(14.)))
                        .child("Pensando el plan…"),
                );
                continue;
            }
            chat = chat.child(div().max_w(px(560.)).px(px(12.)).py(px(8.)).rounded(px(12.)).bg(rgb(p.raised)).text_sm().child(t.reply.clone()));
            if let Some(plan) = t.plan.clone() {
                let idx = i;
                let mut card_ = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .max_w(px(560.))
                    .p(px(12.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(rgb(p.accent))
                    .bg(rgb(p.active))
                    .child(div().text_sm().font_semibold().child(plan.summary.clone()))
                    .child(row_icon(IconName::Package, format!("{}{}", plan.script_name, if plan.new_task.is_some() { " (se crea desde la plantilla)" } else { "" }), p))
                    .when(!plan.target_label.is_empty(), |d| {
                        d.child(row_icon(IconName::Users, format!("{} · {} equipos ({} en línea, el resto en cola)", plan.target_label, plan.total, plan.online), p))
                    })
                    .when(!plan.schedule_label.is_empty(), |d| d.child(row_icon(IconName::Clock, plan.schedule_label.clone(), p)))
                    .when_some(plan.run.as_ref().filter(|r| !r.params.is_empty()), |d, r| {
                        d.child(row_icon(IconName::PenLine, r.params.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join(" · "), p))
                    })
                    .when(plan.needs_signature, |d| d.child(row_icon(IconName::ShieldCheck, "Se firma con tu clave al aprobar".to_string(), p)))
                    .when(plan.needs_second_admin, |d| d.child(row_icon(IconName::Hand, "Después la tiene que aprobar otro admin".to_string(), p)));
                match &t.outcome {
                    Some(o) => card_ = card_.child(div().text_xs().font_medium().text_color(rgb(p.accent)).child(o.clone())),
                    None if plan.run.is_some() && plan.total > 0 => {
                        card_ = card_.child(
                            div()
                                .flex()
                                .gap_2()
                                .child(primary_btn(SharedString::from(format!("as-ok-{idx}")), Some(IconName::Check), "Aprobar", p).on_click(
                                    cx.listener(move |this, _, _, cx| this.approve_plan(idx, cx)),
                                ))
                                .child(ghost_btn(SharedString::from(format!("as-no-{idx}")), Some(IconName::X), "Descartar", p).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if let Some(t) = this.auto.chat.get_mut(idx) {
                                            t.outcome = Some("Descartado".into());
                                        }
                                        cx.notify();
                                    },
                                ))),
                        )
                    }
                    None => {}
                }
                chat = chat.child(card_);
            }
        }
        chat = chat.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .pt(px(6.))
                .child(Input::new(&self.auto.assistant_in).flex_1().min_w_0())
                .child(primary_btn("as-send", Some(IconName::SendHorizontal), "Pedir", p).on_click(cx.listener(|this, _, window, cx| this.ask_assistant(window, cx)))),
        );

        // --- Resumen del día ---
        let mut brief = card(p).w(px(380.)).flex_none().flex().flex_col().gap(px(6.)).p(px(14.)).child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(Icon::new(IconName::Sun).size(px(17.)).text_color(rgb(p.warning)))
                .child(div().text_sm().font_semibold().child("Resumen del día"))
                .child(div().flex_1())
                .child(icon_btn_sm("brief-ai", IconName::Sparkles, "Que la IA lo resuma", self.auto.brief_busy, p).on_click(cx.listener(|this, _, _, cx| this.load_brief(true, cx))))
                .child(icon_btn_sm("brief-ref", IconName::RefreshCw, "Actualizar", false, p).on_click(cx.listener(|this, _, _, cx| this.load_brief(false, cx)))),
        );
        match self.auto.brief.clone() {
            None => brief = brief.child(div().text_xs().text_color(rgb(p.muted)).child("Cargando…")),
            Some(b) => {
                if !b.ai_summary.is_empty() {
                    brief = brief.child(div().p(px(10.)).rounded(px(10.)).bg(rgb(p.active)).text_xs().child(b.ai_summary.clone()));
                }
                if b.items.is_empty() {
                    brief = brief.child(row_icon(IconName::CircleCheck, "Todo tranquilo: sin alertas ni tareas con problemas.".into(), p));
                }
                for (i, it) in b.items.into_iter().enumerate() {
                    let (icon, col) = match (it.level.as_str(), it.kind.as_str()) {
                        (_, "approval") => (IconName::Hand, p.warning),
                        (_, "disk") => (IconName::HardDrive, if it.level == "critical" { p.danger } else { p.warning }),
                        (_, "offline") => (IconName::Unlink, p.warning),
                        (_, "queued") => (IconName::Inbox, p.accent),
                        ("critical", "security") => (IconName::ShieldCheck, p.danger),
                        (_, "security") => (IconName::ShieldCheck, p.warning),
                        ("ok", _) => (IconName::CircleCheck, p.success),
                        ("critical", _) => (IconName::CircleAlert, p.danger),
                        _ => (IconName::TriangleAlert, p.warning),
                    };
                    let action: Option<Stateful<Div>> = match (it.kind.as_str(), it.fix_script_id, it.run_id) {
                        ("approval", _, Some(rid)) if self.is_admin() => Some(
                            ghost_btn(SharedString::from(format!("br-ap-{i}")), Some(IconName::Check), "Aprobar", p)
                                .on_click(cx.listener(move |this, _, _, cx| this.run_action(rid, "approve", cx))),
                        ),
                        ("failed_run", _, Some(rid)) => Some(
                            icon_btn_sm(SharedString::from(format!("br-re-{i}")), IconName::RotateCcw, "Reintentar", false, p)
                                .on_click(cx.listener(move |this, _, _, cx| this.run_action(rid, "retry", cx))),
                        ),
                        (_, Some(fix), _) => {
                            let ids = it.device_ids.clone();
                            Some(
                                ghost_btn(SharedString::from(format!("br-fix-{i}")), Some(IconName::WandSparkles), "Arreglar", p)
                                    .on_click(cx.listener(move |this, _, _, cx| this.run_fix(fix, ids.clone(), cx))),
                            )
                        }
                        _ => None,
                    };
                    brief = brief.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .py(px(6.))
                            .border_b_1()
                            .border_color(rgb(p.border))
                            .child(Icon::new(icon).size(px(16.)).text_color(rgb(col)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_sm().child(it.title.clone()))
                                    .when(!it.detail.is_empty(), |d| d.child(div().text_xs().text_color(rgb(p.muted)).truncate().child(it.detail.clone()))),
                            )
                            .when_some(action, |d, a| d.child(a)),
                    );
                }
            }
        }
        div().flex().items_start().gap_3().child(chat).child(brief)
    }
}

impl Client {
    /// Vista previa sin servidor: `AGENTDESK_DEMO_PAGE=auto-tasks|auto-policies|auto-runs|auto-assistant`
    /// (con `AGENTDESK_TREE_DEMO=1`). `AGENTDESK_DEMO_TEMPLATES` = JSON de `/api/v1/task-templates`.
    pub fn apply_auto_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = std::env::var("AGENTDESK_DEMO_PAGE").ok().and_then(|v| v.strip_prefix("auto-").map(|s| s.to_string())) else {
            return;
        };
        let now = chrono::Utc::now();
        if let Some(t) = std::env::var("AGENTDESK_DEMO_TEMPLATES").ok().and_then(|p| std::fs::read_to_string(p).ok()) {
            self.auto.templates = serde_json::from_str(&t).unwrap_or_default();
        }
        let sig = serde_json::json!({ "signer": "AAAA", "signature": "BBBB" });
        let ids: Vec<Uuid> = self.devices.iter().map(|d| d.id).collect();
        let d = |i: usize| ids.get(i).copied().unwrap_or_default();
        let g0 = self.groups.first().map(|g| g.id);
        self.scripts = serde_json::from_value(serde_json::json!([
            {"id": Uuid::from_u128(11), "name": "Instalar programa", "description": "", "shell": "powershell", "body": "& $winget install --id $env:AD_PROGRAMA -e --silent", "timeout_secs": 1800, "updated_at": now, "kind": "action", "template": "install", "version": 2, "signature": sig, "signer_name": "Juan",
             "params": [{"name": "programa", "label": "Programa", "kind": "package", "required": true, "help": "ID de winget (ej. 7zip.7zip)"}]},
            {"id": Uuid::from_u128(12), "name": "Revisar disco", "description": "", "shell": "powershell", "body": "Write-Output \"AGENTDESK_CHECK: ok\"", "timeout_secs": 120, "updated_at": now, "kind": "check", "template": "disk", "version": 1, "signature": sig, "signer_name": "Juan",
             "params": [{"name": "unidad", "label": "Unidad", "kind": "path"}, {"name": "aviso", "label": "Aviso desde (% usado)", "kind": "number", "default": "85", "required": true}, {"name": "critico", "label": "Crítico desde (% usado)", "kind": "number", "default": "95", "required": true}]},
            {"id": Uuid::from_u128(13), "name": "Limpiar temporales", "description": "", "shell": "powershell", "body": "Remove-Item $env:TEMP\\* -Recurse", "timeout_secs": 600, "updated_at": now, "kind": "action", "template": "cleanup", "version": 1, "signature": sig, "signer_name": "Juan", "params": []},
            {"id": Uuid::from_u128(14), "name": "Quitar Java 8", "description": "", "shell": "powershell", "body": "...", "timeout_secs": 600, "updated_at": now, "kind": "action", "template": "uninstall", "version": 1, "dangerous": true, "params": []},
            {"id": Uuid::from_u128(15), "name": "Actualizar paquetes (Linux)", "description": "", "shell": "bash", "body": "apt-get -y upgrade", "timeout_secs": 3600, "updated_at": now, "kind": "action", "template": "updates", "version": 1, "signature": sig, "signer_name": "Juan", "params": []}
        ]))
        .unwrap_or_default();
        self.auto.signers = serde_json::from_value(serde_json::json!([
            {"id": Uuid::from_u128(41), "user_id": null, "user_name": "Juan", "cert": {"name": "Juan", "pubkey": "demo-root-key-AAAAAAAAAAAA"}, "active": true, "created_at": now},
            {"id": Uuid::from_u128(42), "user_id": null, "user_name": "Ana", "cert": {"name": "Ana", "pubkey": "demo-ana-key-BBBBBBBBBBBB"}, "active": false, "created_at": now}
        ]))
        .unwrap_or_default();
        self.auto.my_pubkey = Some("demo-root-key-AAAAAAAAAAAA".into());
        self.script_runs = serde_json::from_value(serde_json::json!([
            {"id": Uuid::from_u128(51), "script_id": Uuid::from_u128(14), "script_name": "Quitar Java 8", "shell": "powershell", "target_label": "grupo ALBA", "created_at": now, "finished_at": null, "total": 212, "ok": 0, "failed": 0, "pending": 212, "status": "awaiting_approval", "created_by_name": "Ana"},
            {"id": Uuid::from_u128(52), "script_id": Uuid::from_u128(11), "script_name": "Instalar programa", "shell": "powershell", "target_label": "grupo AXION", "created_at": now, "finished_at": null, "total": 96, "ok": 61, "failed": 3, "pending": 18, "queued": 14, "status": "running"},
            {"id": Uuid::from_u128(53), "script_id": Uuid::from_u128(12), "script_name": "Revisar disco", "shell": "powershell", "target_label": "grupo ALBA", "created_at": now, "finished_at": now, "total": 212, "ok": 201, "warning": 9, "failed": 2, "pending": 0, "status": "done"},
            {"id": Uuid::from_u128(54), "script_id": Uuid::from_u128(11), "script_name": "Instalar programa", "shell": "powershell", "target_label": "8 equipos", "created_at": now, "finished_at": now, "total": 8, "ok": 0, "failed": 1, "pending": 0, "status": "stopped", "stop_reason": "frenada: falló en 1 de 1 equipos del piloto (más del 20 %)"}
        ]))
        .unwrap_or_default();
        self.script_run_open = serde_json::from_value(serde_json::json!(
            {"id": Uuid::from_u128(52), "script_id": Uuid::from_u128(11), "script_name": "Instalar programa", "shell": "powershell", "target_label": "grupo AXION", "created_at": now, "finished_at": null, "total": 96, "ok": 61, "failed": 3, "pending": 18, "queued": 14, "status": "running", "created_by_name": "Juan",
             "results": [
                {"device_id": d(0), "hostname": "ADM1", "status": "failed", "exit_code": 1, "stdout": "", "stderr": "", "summary": "no se pudo instalar 7zip.7zip (código -1978335212)", "duration_ms": 9000, "stage": 1},
                {"device_id": d(1), "hostname": "ADM2", "status": "ok", "exit_code": 0, "stdout": "", "stderr": "", "summary": "7zip.7zip instalado", "duration_ms": 41000, "stage": 1},
                {"device_id": d(2), "hostname": "ISLA 1", "status": "running", "exit_code": null, "stdout": "", "stderr": "", "duration_ms": null, "stage": 2},
                {"device_id": d(3), "hostname": "ISLA2", "status": "queued", "exit_code": null, "stdout": "", "stderr": "esperando que el equipo se conecte", "duration_ms": null, "stage": 2},
                {"device_id": d(4), "hostname": "SHOP", "status": "blocked", "exit_code": -3, "stdout": "", "stderr": "", "summary": "este equipo solo acepta tareas firmadas de la biblioteca y esta no está firmada", "duration_ms": 0, "stage": 2}
             ]}
        ))
        .ok();
        self.script_schedules = serde_json::from_value(serde_json::json!([
            {"id": Uuid::from_u128(31), "script_id": Uuid::from_u128(12), "script_name": "Revisar disco", "target_label": "grupo ALBA", "next_run_at": now, "every_minutes": 360, "enabled": true, "group_id": g0, "kind": "check",
             "params": {"aviso": "85", "critico": "95"}, "remediation_script_id": Uuid::from_u128(13), "remediation_name": "Limpiar temporales", "auto_remediate": true, "queue_hours": 48, "last_run_id": Uuid::from_u128(53), "counts": {"ok": 201, "warning": 9, "critical": 2}},
            {"id": Uuid::from_u128(32), "script_id": Uuid::from_u128(11), "script_name": "Instalar programa", "target_label": "grupo ALBA", "next_run_at": now, "every_minutes": 10080, "enabled": true, "group_id": g0, "kind": "action",
             "params": {"programa": "Google.Chrome"}, "window": {"start_min": 1380, "end_min": 360, "tz_offset_min": -180}, "queue_hours": 48, "counts": {"ok": 198, "queued": 14}},
            {"id": Uuid::from_u128(33), "script_id": Uuid::from_u128(15), "script_name": "Actualizar paquetes (Linux)", "target_label": "SERVER01", "next_run_at": now, "every_minutes": 1440, "enabled": false, "kind": "action", "queue_hours": 48}
        ]))
        .unwrap_or_default();
        self.auto.security = serde_json::from_value(serde_json::json!({
            "kev_updated_at": now, "kev_entries": 1808,
            "devices": [
                {"device_id": d(0), "hostname": "ADM1", "os_name": "Windows 11 Pro", "checked_at": now, "critical": 2, "important": 3, "other": 1,
                 "kev": [{"cve": "CVE-2024-38063", "name": "Microsoft Windows TCP/IP Remote Code Execution"}],
                 "updates": [{"severity": "Critical", "kb": "KB5044284", "cves": ["CVE-2024-38063"], "title": "Actualización acumulativa 2024-10 para Windows 11"}]},
                {"device_id": d(3), "hostname": "ISLA2", "os_name": "Windows 11 Pro", "checked_at": now, "critical": 1, "important": 0, "other": 2, "kev": [],
                 "updates": [{"severity": "Critical", "kb": "KB5043080", "cves": [], "title": "Actualización de seguridad de .NET"}]},
                {"device_id": d(6), "hostname": "SHOP", "os_name": "Debian GNU/Linux 12", "checked_at": now, "critical": 0, "important": 5, "other": 0, "kev": [],
                 "updates": [{"severity": "Important", "kb": "libssl3", "cves": [], "title": "libssl3"}]}
            ]
        }))
        .ok();
        self.script_schedules.insert(
            0,
            serde_json::from_value(serde_json::json!({"id": Uuid::from_u128(34), "script_id": Uuid::from_u128(16), "script_name": "Actualizaciones de seguridad",
                "target_label": "todos los equipos", "next_run_at": now, "every_minutes": 1440, "enabled": true, "kind": "check", "template": "security",
                "all_devices": true, "queue_hours": 24, "counts": {"ok": 52, "warning": 9, "critical": 3}}))
            .unwrap(),
        );
        self.scripts.push(
            serde_json::from_value(serde_json::json!({"id": Uuid::from_u128(17), "name": "Instalar actualizaciones de Windows", "description": "", "shell": "powershell",
                "body": "...", "timeout_secs": 3600, "updated_at": now, "kind": "action", "template": "updates", "version": 1, "signature": sig, "signer_name": "Juan", "params": []}))
            .unwrap(),
        );
        self.auto.chat = vec![ChatTurn {
            ask: "Instalá 7-Zip en todo ALBA, pero no en servidores".into(),
            reply: "Encontré 212 equipos en ALBA; 2 son servidores Linux y los dejo afuera. Te propongo esto:".into(),
            plan: serde_json::from_value(serde_json::json!({
                "summary": "Instalar 7-Zip en ALBA (Windows)", "script_id": Uuid::from_u128(11), "script_name": "Instalar programa", "target_label": "grupo ALBA",
                "total": 210, "online": 174, "schedule_label": "ahora", "needs_signature": false, "needs_second_admin": true,
                "run": {"script_id": Uuid::from_u128(11), "group_id": g0, "params": {"programa": "7zip.7zip"}}
            }))
            .ok(),
            outcome: None,
        }];
        self.auto.brief = serde_json::from_value(serde_json::json!({
            "generated_at": now,
            "ai_summary": "Lo urgente son los dos discos llenos de ADM1 e ISLA2: limpialos antes de que se traben. Después aprobá la desinstalación de Java que pidió Ana y mirá los 6 equipos que no aparecen hace una semana.",
            "items": [
                {"level": "warning", "kind": "approval", "title": "«Quitar Java 8» espera aprobación", "detail": "grupo ALBA · pedida por Ana", "run_id": Uuid::from_u128(51)},
                {"level": "critical", "kind": "disk", "title": "Revisar disco en 2 equipos", "detail": "ADM1, ISLA2", "device_ids": [d(0), d(3)], "fix_script_id": Uuid::from_u128(13), "fix_label": "Arreglar"},
                {"level": "warning", "kind": "offline", "title": "6 equipos sin conectarse hace más de 7 días", "detail": "PC-SUELTA, NOCHERO, …"},
                {"level": "warning", "kind": "failed_run", "title": "«Instalar programa» falló", "detail": "3 de 96 equipos", "run_id": Uuid::from_u128(52), "fix_label": "Reintentar"},
                {"level": "ok", "kind": "policy", "title": "398 tareas y chequeos salieron bien en las últimas 24 h"}
            ]
        }))
        .ok();
        if tab == "tasks" {
            if let Some(s) = self.scripts.first().cloned() {
                self.select_script(Some(s), window, cx);
                if let Some((_, input)) = self.auto.values.first() {
                    input.update(cx, |st, cx| st.set_value("7zip.7zip", window, cx));
                }
            }
            if let Some(g) = g0 {
                self.script_target = ScriptTarget::Group(g);
            }
            self.auto.pilot = 5;
            self.auto.signers_open = true;
        }
        self.auto.tab = match tab.as_str() {
            "policies" => "policies",
            "runs" => "runs",
            "assistant" => "assistant",
            _ => "tasks",
        };
        self.page = crate::Page::Automation;
    }
}

fn row_icon(icon: IconName, text: String, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .text_xs()
        .child(Icon::new(icon).size(px(14.)).text_color(rgb(p.muted)))
        .child(div().flex_1().min_w_0().child(text))
}

/// Crea los campos de la sección (necesitan ventana).
pub fn new_inputs(window: &mut Window, cx: &mut Context<Client>) -> (Entity<InputState>, Entity<TextareaState>, Entity<InputState>, Entity<InputState>) {
    let name = cx.new(|cx| InputState::new(window, cx).placeholder("Nombre de la tarea"));
    let body = cx.new(|cx| TextareaState::new(window, cx).placeholder("# Escribí el script acá (los campos llegan como $env:AD_NOMBRE)"));
    let goal = cx.new(|cx| InputState::new(window, cx).placeholder("¿Qué querés automatizar? Ej.: revisar que el backup de anoche terminó"));
    let time = cx.new(|cx| InputState::new(window, cx).placeholder("HH:MM").default_value("03:00"));
    (name, body, goal, time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn local_times() {
        assert!(next_local_time("03:00").is_some());
        assert!(next_local_time("24:00").is_none());
        assert!(next_local_time("abc").is_none());
        let t = next_local_time("23:59").unwrap();
        assert!(t > chrono::Utc::now());
        assert_eq!(every_label(1440), "todos los días");
    }

    #[::core::prelude::v1::test]
    fn client_payload_matches_server() {
        // El cliente firma lo mismo que verifica el equipo.
        let org = Uuid::new_v4();
        let s = ScriptDto {
            id: Uuid::new_v4(),
            name: "x".into(),
            description: String::new(),
            shell: "bash".into(),
            body: "echo".into(),
            timeout_secs: 60,
            updated_at: chrono::Utc::now(),
            kind: "action".into(),
            params: vec![],
            dangerous: false,
            template: String::new(),
            version: 3,
            signature: None,
            signer_name: None,
        };
        let key = agentdesk_identity::DeviceIdentity::generate();
        let sig = TaskSignature { signer: pubkey_b64(&key), signature: sign_b64(&key, &payload_of(org, &s).signing_bytes()) };
        let mut trust = agentdesk_rmm::tasks::TaskTrust::default();
        let cert = SignerCert { name: "Juan".into(), pubkey: sig.signer.clone(), endorsed_by: None, endorsement: None };
        assert!(agentdesk_rmm::tasks::authorize(&mut trust, &payload_of(org, &s), Some(&sig), &[cert]).is_ok());
    }
}
