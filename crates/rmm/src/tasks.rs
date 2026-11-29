//! Tareas de automatización del lado del equipo: política local, firmantes de
//! confianza, validación de los campos y ejecución desde un archivo temporal.
//!
//! La política vive en `task-trust.json` junto a la configuración del agente y
//! solo se cambia en el equipo (instalador o `--script-policy`), nunca desde el
//! servidor:
//! - `signed` (por defecto): solo tareas de la biblioteca firmadas por un admin.
//! - `all`: cualquier tarea que mande el servidor (como antes de 0.2.0).
//! - `off`: ninguna tarea automática.
//!
//! Firmantes: el primero que el equipo ve queda fijado (raíz). Los siguientes
//! solo se aceptan con la autorización (firma) de uno que ya es de confianza,
//! así un servidor comprometido no puede presentar una clave propia.

use crate::{execute_script_file, CommandExecResult};
use agentdesk_protocol::{AgentToServerMessage, SignerCert, TaskParamDef, TaskPayload, TaskSignature};
use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const POLICY_SIGNED: &str = "signed";
pub const POLICY_ALL: &str = "all";
pub const POLICY_OFF: &str = "off";

/// Código de salida de una tarea que el equipo no quiso ejecutar.
pub const EXIT_REJECTED: i32 = -3;

pub fn normalize_policy(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "signed" | "firmadas" | "library" | "biblioteca" => Some(POLICY_SIGNED),
        "all" | "todas" | "siempre" | "always" => Some(POLICY_ALL),
        "off" | "none" | "nunca" | "never" | "apagado" => Some(POLICY_OFF),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrustedSigner {
    pub name: String,
    pub pubkey: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskTrust {
    pub policy: String,
    #[serde(default)]
    pub org_id: Option<Uuid>,
    #[serde(default)]
    pub signers: Vec<TrustedSigner>,
}

impl Default for TaskTrust {
    fn default() -> Self {
        Self { policy: POLICY_SIGNED.into(), org_id: None, signers: Vec::new() }
    }
}

impl TaskTrust {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("task-trust.json")
    }

    /// Lee la política; si no existe la crea con `signed`.
    pub fn load(dir: &Path) -> Self {
        let p = Self::path(dir);
        match std::fs::read_to_string(&p).ok().and_then(|raw| serde_json::from_str::<TaskTrust>(&raw).ok()) {
            Some(mut t) => {
                t.policy = normalize_policy(&t.policy).unwrap_or(POLICY_SIGNED).to_string();
                t
            }
            None => {
                let t = TaskTrust::default();
                let _ = t.save(dir);
                t
            }
        }
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let p = Self::path(dir);
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &p)
    }

    /// Cambia la política (desde el instalador o la línea de comandos).
    pub fn set_policy(dir: &Path, raw: &str) -> Result<&'static str, String> {
        let pol = normalize_policy(raw).ok_or_else(|| format!("política desconocida: {raw} (signed | all | off)"))?;
        let mut t = Self::load(dir);
        t.policy = pol.to_string();
        t.save(dir).map_err(|e| e.to_string())?;
        Ok(pol)
    }

    /// Olvida los firmantes (si se perdió la clave raíz): el próximo firmante queda fijado.
    pub fn reset_signers(dir: &Path) -> std::io::Result<()> {
        let mut t = Self::load(dir);
        t.signers.clear();
        t.org_id = None;
        t.save(dir)
    }

    pub fn trusts(&self, pubkey: &str) -> bool {
        self.signers.iter().any(|s| s.pubkey == pubkey)
    }

    pub fn signer_keys(&self) -> Vec<String> {
        self.signers.iter().map(|s| s.pubkey.clone()).collect()
    }
}

fn b64(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(s.trim()).ok()
}

/// Verifica una firma ed25519 (clave y firma en base64).
pub fn verify_sig(pubkey_b64: &str, msg: &[u8], sig_b64: &str) -> bool {
    let (Some(pk), Some(sig)) = (b64(pubkey_b64), b64(sig_b64)) else { return false };
    let (Ok(pk), Ok(sig)) = (<[u8; 32]>::try_from(pk.as_slice()), <[u8; 64]>::try_from(sig.as_slice())) else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(&pk) else { return false };
    vk.verify(msg, &Signature::from_bytes(&sig)).is_ok()
}

/// ¿Se puede ejecutar? Puede sumar firmantes de confianza (devuelve `true` si cambió).
pub fn authorize(
    trust: &mut TaskTrust,
    payload: &TaskPayload,
    signature: Option<&TaskSignature>,
    chain: &[SignerCert],
) -> Result<bool, String> {
    match trust.policy.as_str() {
        POLICY_OFF => return Err("este equipo no acepta tareas automáticas (política: apagado)".into()),
        POLICY_ALL => return Ok(false),
        _ => {}
    }
    let sig = signature.ok_or("este equipo solo acepta tareas firmadas de la biblioteca y esta no está firmada")?;
    if !verify_sig(&sig.signer, &payload.signing_bytes(), &sig.signature) {
        return Err("la firma de la tarea no es válida (¿la modificaron después de firmarla?)".into());
    }
    if let Some(org) = trust.org_id {
        if org != payload.org_id {
            return Err("la tarea es de otra organización".into());
        }
    }
    if trust.trusts(&sig.signer) {
        return Ok(false);
    }
    // Subir por la cadena de autorizaciones hasta un firmante conocido o la raíz.
    let mut path: Vec<&SignerCert> = Vec::new();
    let mut key = sig.signer.as_str();
    let anchored = loop {
        if trust.trusts(key) {
            break true;
        }
        if path.len() >= 8 {
            return Err("cadena de firmantes demasiado larga".into());
        }
        let cert = chain
            .iter()
            .find(|c| c.pubkey == key)
            .ok_or("el firmante de la tarea no es de confianza en este equipo")?;
        path.push(cert);
        match (&cert.endorsed_by, &cert.endorsement) {
            (Some(by), Some(e)) => {
                let msg = SignerCert::endorsement_bytes(payload.org_id, &cert.pubkey, &cert.name);
                if !verify_sig(by, &msg, e) {
                    return Err(format!("la autorización del firmante «{}» no es válida", cert.name));
                }
                key = by.as_str();
            }
            _ => break false,
        }
    };
    if !anchored {
        // Llegamos a una raíz que no conocemos: solo se acepta si todavía no hay ninguna.
        if !trust.signers.is_empty() {
            return Err("el firmante de la tarea no es de confianza en este equipo (otra raíz)".into());
        }
        trust.org_id = Some(payload.org_id);
    }
    for c in path.into_iter().rev() {
        if !trust.trusts(&c.pubkey) {
            trust.signers.push(TrustedSigner { name: c.name.clone(), pubkey: c.pubkey.clone() });
        }
    }
    Ok(true)
}

fn bad(name: &str, why: &str) -> String {
    format!("el campo «{name}» {why}")
}

/// Valida los valores contra los campos firmados y arma las variables `AD_<NOMBRE>`.
pub fn validate_params(defs: &[TaskParamDef], values: &BTreeMap<String, String>) -> Result<Vec<(String, String)>, String> {
    for k in values.keys() {
        if !defs.iter().any(|d| &d.name == k) {
            return Err(format!("la tarea no tiene un campo «{k}»"));
        }
    }
    let mut env = Vec::new();
    for d in defs {
        let v = values.get(&d.name).cloned().unwrap_or_else(|| d.default.clone());
        let v = v.trim().to_string();
        if v.is_empty() {
            if d.required {
                return Err(bad(&d.label_or_name(), "es obligatorio"));
            }
        } else {
            check_value(d, &v)?;
        }
        let var: String = d
            .name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
            .collect();
        env.push((format!("AD_{var}"), v));
    }
    Ok(env)
}

trait LabelOrName {
    fn label_or_name(&self) -> String;
}
impl LabelOrName for TaskParamDef {
    fn label_or_name(&self) -> String {
        if self.label.trim().is_empty() {
            self.name.clone()
        } else {
            self.label.clone()
        }
    }
}

fn check_value(d: &TaskParamDef, v: &str) -> Result<(), String> {
    let n = d.label_or_name();
    if v.chars().any(|c| c.is_control()) {
        return Err(bad(&n, "tiene caracteres no permitidos"));
    }
    match d.kind.as_str() {
        "package" => {
            if v.len() > 160 || !v.chars().all(|c| c.is_ascii_alphanumeric() || "._+-:@/ ".contains(c)) {
                return Err(bad(&n, "debe ser un nombre de programa (letras, números y . _ + - : @ /)"));
            }
        }
        "number" => {
            v.replace(',', ".").parse::<f64>().map_err(|_| bad(&n, "debe ser un número"))?;
        }
        "url" => {
            let ok = (v.starts_with("https://") || v.starts_with("http://"))
                && v.len() <= 2000
                && !v.chars().any(|c| c.is_whitespace() || "\"'`<>".contains(c));
            if !ok {
                return Err(bad(&n, "debe ser una dirección http(s) sin espacios ni comillas"));
            }
        }
        "sha256" => {
            if v.len() != 64 || !v.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(bad(&n, "debe ser un hash SHA-256 (64 caracteres hexadecimales)"));
            }
        }
        "choice" => {
            if !d.choices.iter().any(|c| c == v) {
                return Err(bad(&n, &format!("debe ser una de: {}", d.choices.join(", "))));
            }
        }
        _ => {
            if v.len() > 1000 || v.contains('"') && d.kind == "path" {
                return Err(bad(&n, "es demasiado largo o tiene comillas"));
            }
        }
    }
    Ok(())
}

fn rejected(msg: String) -> CommandExecResult {
    CommandExecResult { ok: false, exit_code: EXIT_REJECTED, stdout: String::new(), stderr: msg, duration_ms: 0 }
}

/// Aplica la política del equipo y, si corresponde, ejecuta la tarea.
pub fn run_task(
    dir: &Path,
    payload: &TaskPayload,
    signature: Option<&TaskSignature>,
    chain: &[SignerCert],
    params: &BTreeMap<String, String>,
    timeout_secs: u64,
) -> CommandExecResult {
    let mut trust = TaskTrust::load(dir);
    match authorize(&mut trust, payload, signature, chain) {
        Ok(changed) => {
            if changed {
                let _ = trust.save(dir);
            }
        }
        Err(e) => return rejected(e),
    }
    let env = match validate_params(&payload.params, params) {
        Ok(e) => e,
        Err(e) => return rejected(e),
    };
    let secs = timeout_secs.min(payload.timeout_secs.max(10) as u64).max(10);
    execute_script_file(&payload.shell, &payload.body, secs, &env)
}

/// Carpeta de la política para un agente de equipo completo: en Windows
/// `%ProgramData%\AgentDesk` (igual para el servicio y para un admin que la cambia).
pub fn machine_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var("ProgramData").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(r"C:\ProgramData")).join("AgentDesk")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/etc/agentdesk")
    }
}

/// Deja el archivo de la política solo para SYSTEM y Administradores (servicio de Windows).
pub fn harden(dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let p = TaskTrust::path(dir);
        if p.exists() {
            let _ = std::process::Command::new("icacls.exe")
                .arg(&p)
                .args(["/inheritance:r", "/grant:r", "*S-1-5-18:F", "*S-1-5-32-544:F"])
                .creation_flags(0x0800_0000)
                .output();
        }
    }
    #[cfg(not(windows))]
    let _ = dir;
}

/// Mensaje para avisarle al servidor la política al conectarse.
pub fn policy_report(dir: Option<&Path>) -> AgentToServerMessage {
    match dir {
        Some(d) => {
            let t = TaskTrust::load(d);
            AgentToServerMessage::TaskPolicy { signers: t.signer_keys(), policy: t.policy }
        }
        None => AgentToServerMessage::TaskPolicy { policy: POLICY_OFF.into(), signers: Vec::new() },
    }
}

/// Atiende un `RunTask` y arma la respuesta. `dir = None`: este programa no ejecuta tareas.
#[allow(clippy::too_many_arguments)]
pub fn handle_run_task(
    dir: Option<&Path>,
    request_id: Uuid,
    payload: &TaskPayload,
    signature: Option<&TaskSignature>,
    chain: &[SignerCert],
    params: &BTreeMap<String, String>,
    timeout_secs: u64,
) -> AgentToServerMessage {
    let r = match dir {
        Some(d) => run_task(d, payload, signature, chain, params, timeout_secs),
        None => rejected("este programa no ejecuta tareas automáticas".into()),
    };
    AgentToServerMessage::CommandResult {
        request_id,
        ok: r.ok,
        exit_code: r.exit_code,
        stdout: r.stdout,
        stderr: r.stderr,
        duration_ms: r.duration_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn key(seed: u8) -> (SigningKey, String) {
        let sk = SigningKey::from_bytes(&[seed; 32]);
        let pk = base64::engine::general_purpose::STANDARD.encode(sk.verifying_key().to_bytes());
        (sk, pk)
    }

    fn sign(sk: &SigningKey, msg: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(sk.sign(msg).to_bytes())
    }

    fn payload(org: Uuid) -> TaskPayload {
        TaskPayload {
            task_id: Uuid::nil(),
            org_id: org,
            version: 1,
            name: "Revisar disco".into(),
            kind: "check".into(),
            shell: "bash".into(),
            body: "df -h".into(),
            params: vec![TaskParamDef { name: "umbral".into(), kind: "number".into(), default: "85".into(), ..Default::default() }],
            timeout_secs: 60,
            dangerous: false,
        }
    }

    #[test]
    fn tofu_then_chain() {
        let org = Uuid::new_v4();
        let (root, root_pk) = key(1);
        let (b, b_pk) = key(2);
        let (_, evil_pk) = key(3);
        let p = payload(org);
        let mut t = TaskTrust::default();
        // Sin firma: rechazada en modo signed.
        assert!(authorize(&mut t, &p, None, &[]).is_err());
        // Primera raíz: queda fijada.
        let s = TaskSignature { signer: root_pk.clone(), signature: sign(&root, &p.signing_bytes()) };
        let root_cert = SignerCert { name: "Juan".into(), pubkey: root_pk.clone(), endorsed_by: None, endorsement: None };
        assert_eq!(authorize(&mut t, &p, Some(&s), &[root_cert.clone()]), Ok(true));
        assert!(t.trusts(&root_pk));
        // Firma alterada.
        let mut p2 = p.clone();
        p2.body = "rm -rf /".into();
        assert!(authorize(&mut t, &p2, Some(&s), &[]).is_err());
        // Segundo firmante autorizado por la raíz.
        let b_cert = SignerCert {
            name: "Ana".into(),
            pubkey: b_pk.clone(),
            endorsed_by: Some(root_pk.clone()),
            endorsement: Some(sign(&root, &SignerCert::endorsement_bytes(org, &b_pk, "Ana"))),
        };
        let sb = TaskSignature { signer: b_pk.clone(), signature: sign(&b, &p.signing_bytes()) };
        assert_eq!(authorize(&mut t, &p, Some(&sb), &[b_cert, root_cert]), Ok(true));
        assert!(t.trusts(&b_pk));
        // Otra raíz (servidor comprometido): rechazada.
        let (e, _) = key(3);
        let se = TaskSignature { signer: evil_pk.clone(), signature: sign(&e, &p.signing_bytes()) };
        let evil = SignerCert { name: "x".into(), pubkey: evil_pk, endorsed_by: None, endorsement: None };
        assert!(authorize(&mut t, &p, Some(&se), &[evil]).is_err());
        // Otra organización.
        let mut p3 = p.clone();
        p3.org_id = Uuid::new_v4();
        let s3 = TaskSignature { signer: root_pk.clone(), signature: sign(&root, &p3.signing_bytes()) };
        assert!(authorize(&mut t, &p3, Some(&s3), &[]).is_err());
        // Política apagada.
        t.policy = POLICY_OFF.into();
        assert!(authorize(&mut t, &p, Some(&s), &[]).is_err());
    }

    #[test]
    fn runs_from_file_with_env() {
        let (shell, body) = if cfg!(windows) {
            ("powershell", "Write-Output \"hola $env:AD_PROGRAMA ñandú\"\nexit 3")
        } else {
            ("bash", "echo \"hola $AD_PROGRAMA ñandú\"\nexit 3")
        };
        let r = crate::execute_script_file(shell, body, 60, &[("AD_PROGRAMA".into(), "7zip".into())]);
        assert_eq!(r.exit_code, 3, "{r:?}");
        assert!(r.stdout.contains("hola 7zip ñandú"), "{r:?}");
    }

    #[test]
    fn params() {
        let defs = vec![
            TaskParamDef { name: "programa".into(), kind: "package".into(), required: true, ..Default::default() },
            TaskParamDef { name: "url".into(), kind: "url".into(), ..Default::default() },
            TaskParamDef { name: "modo".into(), kind: "choice".into(), choices: vec!["a".into(), "b".into()], default: "a".into(), ..Default::default() },
        ];
        let mut v = BTreeMap::new();
        assert!(validate_params(&defs, &v).is_err());
        v.insert("programa".into(), "7zip.7zip".into());
        let env = validate_params(&defs, &v).unwrap();
        assert_eq!(env[0], ("AD_PROGRAMA".into(), "7zip.7zip".into()));
        assert_eq!(env[2], ("AD_MODO".into(), "a".into()));
        v.insert("programa".into(), "x; rm -rf /".into());
        assert!(validate_params(&defs, &v).is_err());
        v.insert("programa".into(), "git".into());
        v.insert("url".into(), "https://x/y z".into());
        assert!(validate_params(&defs, &v).is_err());
        v.remove("url");
        v.insert("otro".into(), "1".into());
        assert!(validate_params(&defs, &v).is_err());
    }
}
