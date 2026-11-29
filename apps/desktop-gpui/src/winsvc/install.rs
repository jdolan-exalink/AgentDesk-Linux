//! Instalador y desinstalador de AgentDesk en Linux (`/opt/agentdesk` + `systemd` + `.desktop`).

use super::{
    data_dir, install_dir, installed_exe, service_config_path, ServiceConfig, SERVICE_NAME,
    UNIT_PATH,
};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const SYMLINK_PATH: &str = "/usr/local/bin/agentdesk";
const DESKTOP_PATH: &str = "/usr/share/applications/agentdesk.desktop";
const ICON_PATH: &str = "/usr/share/icons/hicolor/256x256/apps/agentdesk.png";
const BRAND_ICON_PNG: &[u8] = include_bytes!("../../../../logos/agentdesk-icono.png");

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

fn run_elevated(args: &[&str]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let status = if is_root() {
        Command::new(&exe)
            .args(args)
            .status()
            .map_err(|e| e.to_string())?
    } else {
        Command::new("pkexec")
            .arg(&exe)
            .args(args)
            .status()
            .map_err(|e| format!("No se pudo lanzar pkexec (Polkit): {e}"))?
    };
    if status.success() {
        Ok(())
    } else {
        Err(match status.code() {
            Some(126) | Some(127) => "Permiso de administrador cancelado".into(),
            Some(c) => format!("La operación falló (código {c})"),
            None => "La operación fue interrumpida".into(),
        })
    }
}

pub fn install_from_ui(server_url: &str, owner_email: &str) -> Result<(), String> {
    run_elevated(&["--install", "--server", server_url, "--owner", owner_email])
}

pub fn uninstall_from_ui() -> Result<(), String> {
    run_elevated(&["--uninstall"])
}

pub fn launch_installed_and_exit() -> ! {
    let exe = installed_exe();
    let _ = Command::new(&exe).spawn();
    std::process::exit(0);
}

fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

pub fn cli_install(args: &[String]) -> i32 {
    let server = arg_val(args, "--server").unwrap_or_else(|| "https://agentdesk.dolan.com.ar".into());
    let owner = arg_val(args, "--owner").unwrap_or_default();
    match do_install(&server, &owner) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Error instalando AgentDesk: {e}");
            1
        }
    }
}

pub fn cli_uninstall(_args: &[String]) -> i32 {
    match do_uninstall() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Error desinstalando AgentDesk: {e}");
            1
        }
    }
}

fn do_install(server_url: &str, owner_email: &str) -> Result<(), String> {
    if !is_root() {
        return Err("Se requieren permisos de root (sudo / pkexec)".into());
    }
    let src_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let idir = install_dir();
    std::fs::create_dir_all(&idir).map_err(|e| e.to_string())?;
    let dst_exe = installed_exe();
    let tmp_exe = idir.join("agentdesk.new");
    std::fs::copy(&src_exe, &tmp_exe).map_err(|e| format!("copiando binario: {e}"))?;
    std::fs::set_permissions(&tmp_exe, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp_exe, &dst_exe).map_err(|e| format!("instalando binario: {e}"))?;

    let _ = std::fs::remove_file(SYMLINK_PATH);
    let _ = std::os::unix::fs::symlink(&dst_exe, SYMLINK_PATH);

    let ddir = data_dir();
    std::fs::create_dir_all(&ddir).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&ddir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    let cfg = ServiceConfig {
        server_url: server_url.to_string(),
        owner_email: owner_email.to_string(),
    };
    let cfg_json = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
    let cfg_path = service_config_path();
    std::fs::write(&cfg_path, cfg_json).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;

    if let Some(p) = Path::new(ICON_PATH).parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _ = std::fs::write(ICON_PATH, BRAND_ICON_PNG);

    let desktop_entry = format!(
        "[Desktop Entry]\nType=Application\nName=AgentDesk\nComment=Escritorio remoto y RMM\nExec={}\nIcon=agentdesk\nTerminal=false\nCategories=Network;RemoteAccess;\nStartupWMClass=agentdesk\n",
        dst_exe.display()
    );
    let _ = std::fs::write(DESKTOP_PATH, desktop_entry);

    let unit = format!(
        "[Unit]\nDescription=AgentDesk (acceso desatendido)\nAfter=network-online.target graphical.target\nWants=network-online.target\n\n[Service]\nType=simple\nExecStart={} --service\nRestart=always\nRestartSec=5\nRuntimeDirectory=agentdesk\nRuntimeDirectoryMode=0755\n\n[Install]\nWantedBy=multi-user.target\n",
        dst_exe.display()
    );
    std::fs::write(UNIT_PATH, unit).map_err(|e| format!("escribiendo unidad systemd: {e}"))?;
    std::fs::set_permissions(UNIT_PATH, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| e.to_string())?;

    let _ = Command::new("systemctl").arg("daemon-reload").status();
    let st = Command::new("systemctl")
        .args(["enable", "--now", SERVICE_NAME])
        .status()
        .map_err(|e| format!("systemctl: {e}"))?;
    if !st.success() {
        return Err("No se pudo habilitar e iniciar agentdesk.service".into());
    }
    Ok(())
}

fn do_uninstall() -> Result<(), String> {
    if !is_root() {
        return Err("Se requieren permisos de root (sudo / pkexec)".into());
    }
    let _ = Command::new("systemctl")
        .args(["disable", "--now", SERVICE_NAME])
        .status();
    let _ = std::fs::remove_file(UNIT_PATH);
    let _ = Command::new("systemctl").arg("daemon-reload").status();
    let _ = std::fs::remove_file(SYMLINK_PATH);
    let _ = std::fs::remove_file(DESKTOP_PATH);
    let _ = std::fs::remove_file(ICON_PATH);
    let _ = std::fs::remove_dir_all(install_dir());
    Ok(())
}
