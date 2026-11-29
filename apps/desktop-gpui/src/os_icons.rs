//! Iconos de equipo según el sistema operativo: servidores Linux con terminal,
//! y logos propios para escritorios Windows, macOS y Linux. Los SVG propios se
//! sirven desde `AppAssets`, que delega el resto en el catálogo Lucide.

use gpui_kit::assets::{AllAssets, IconName};
use gpui_kit::component::Icon;
use gpui_kit::{AssetSource, Result, SharedString};
use std::borrow::Cow;

const WINDOWS_SVG: &[u8] = include_bytes!("../assets/os/windows.svg");
const MACOS_SVG: &[u8] = include_bytes!("../assets/os/macos.svg");
const LINUX_SVG: &[u8] = include_bytes!("../assets/os/linux.svg");

const P_WINDOWS: &str = "agentdesk/os/windows.svg";
const P_MACOS: &str = "agentdesk/os/macos.svg";
const P_LINUX: &str = "agentdesk/os/linux.svg";

/// Catálogo de assets de la app: SVG propios + todo Lucide.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let own = match path {
            P_WINDOWS => Some(WINDOWS_SVG),
            P_MACOS => Some(MACOS_SVG),
            P_LINUX => Some(LINUX_SVG),
            _ => None,
        };
        match own {
            Some(b) => Ok(Some(Cow::Borrowed(b))),
            None => AllAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        AllAssets.list(path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsFamily {
    Windows,
    MacOs,
    Linux,
}

pub fn os_family(os_name: &str) -> OsFamily {
    let o = os_name.to_ascii_lowercase();
    const LINUX: [&str; 11] = [
        "linux", "ubuntu", "debian", "centos", "fedora", "rhel", "red hat", "alpine", "suse", "rocky", "alma",
    ];
    if o.contains("mac") || o.contains("darwin") || o.contains("os x") {
        OsFamily::MacOs
    } else if LINUX.iter().any(|k| o.contains(k)) {
        OsFamily::Linux
    } else {
        OsFamily::Windows
    }
}

pub fn is_server(icon_kind: &str, os_name: &str, kind: &str) -> bool {
    let ik = icon_kind.trim().to_ascii_lowercase();
    kind.eq_ignore_ascii_case("server") || ik == "server" || os_name.to_ascii_lowercase().contains("server")
}

/// Icono de un equipo. Un icono elegido a mano (portátil, red, cámara…) se
/// respeta; "desktop"/"server" se deciden por sistema operativo.
pub fn device_os_icon(icon_kind: &str, os_name: &str, kind: &str) -> Icon {
    let ik = icon_kind.trim().to_ascii_lowercase();
    match ik.as_str() {
        "laptop" | "notebook" => return Icon::new(IconName::Laptop),
        "network" => return Icon::new(IconName::Network),
        "cloud" => return Icon::new(IconName::Globe),
        "camera" => return Icon::new(IconName::Camera),
        "database" => return Icon::new(IconName::Database),
        _ => {}
    }
    let fam = os_family(os_name);
    if is_server(icon_kind, os_name, kind) {
        return match fam {
            OsFamily::Linux | OsFamily::MacOs => Icon::new(IconName::SquareTerminal),
            OsFamily::Windows => Icon::new(IconName::Server),
        };
    }
    match fam {
        OsFamily::Windows => Icon::empty().path(P_WINDOWS),
        OsFamily::MacOs => Icon::empty().path(P_MACOS),
        OsFamily::Linux => Icon::empty().path(P_LINUX),
    }
}

pub fn os_label_short(os_name: &str) -> &'static str {
    match os_family(os_name) {
        OsFamily::Windows => "Windows",
        OsFamily::MacOs => "macOS",
        OsFamily::Linux => "Linux",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn families() {
        assert_eq!(os_family("Microsoft Windows 11 Pro"), OsFamily::Windows);
        assert_eq!(os_family("Ubuntu 24.04.1 LTS"), OsFamily::Linux);
        assert_eq!(os_family("linux"), OsFamily::Linux);
        assert_eq!(os_family("macOS 15.1"), OsFamily::MacOs);
        assert!(is_server("desktop", "Debian GNU/Linux 12", "server"));
        assert!(is_server("desktop", "Windows Server 2022", "desktop"));
        assert!(!is_server("desktop", "Windows 11", "desktop"));
    }

    #[::core::prelude::v1::test]
    fn own_assets_load() {
        for p in [P_WINDOWS, P_MACOS, P_LINUX] {
            assert!(AppAssets.load(p).unwrap().is_some());
        }
        assert!(AppAssets.load("icons/server.svg").unwrap().is_some());
    }
}
