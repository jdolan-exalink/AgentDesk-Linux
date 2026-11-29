//! Ocultamiento temporal de fondo de pantalla durante sesión remota (GNOME / Cinnamon) con
//! recuperación tras cierre inesperado (`restore_leftover`).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct WallpaperBackup {
    schema: String,
    picture_uri: Option<String>,
    picture_uri_dark: Option<String>,
    primary_color: Option<String>,
    picture_options: Option<String>,
}

fn backup_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("state"))
        })
        .unwrap_or_else(std::env::temp_dir);
    base.join("agentdesk").join("wallpaper-backup.json")
}

fn gsettings_get(schema: &str, key: &str) -> Option<String> {
    let out = Command::new("gsettings")
        .args(["get", schema, key])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn gsettings_set(schema: &str, key: &str, val: &str) {
    let _ = Command::new("gsettings")
        .args(["set", schema, key, val])
        .status();
}

fn active_gsettings_schema() -> Option<&'static str> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if desktop.contains("cinnamon") {
        Some("org.cinnamon.desktop.background")
    } else if desktop.contains("gnome") || desktop.contains("ubuntu") || desktop.contains("budgie") {
        Some("org.gnome.desktop.background")
    } else {
        None
    }
}

fn restore_from_backup(b: &WallpaperBackup) {
    if let Some(v) = &b.picture_uri {
        gsettings_set(&b.schema, "picture-uri", v);
    }
    if let Some(v) = &b.picture_uri_dark {
        gsettings_set(&b.schema, "picture-uri-dark", v);
    }
    if let Some(v) = &b.primary_color {
        gsettings_set(&b.schema, "primary-color", v);
    }
    if let Some(v) = &b.picture_options {
        gsettings_set(&b.schema, "picture-options", v);
    }
}

pub struct WallpaperBlackoutGuard {
    backup: Option<WallpaperBackup>,
}

impl WallpaperBlackoutGuard {
    pub fn activate() -> Self {
        let Some(schema) = active_gsettings_schema() else {
            return Self { backup: None };
        };
        let picture_uri = gsettings_get(schema, "picture-uri");
        if picture_uri.is_none() {
            return Self { backup: None };
        }
        let backup = WallpaperBackup {
            schema: schema.to_string(),
            picture_uri,
            picture_uri_dark: gsettings_get(schema, "picture-uri-dark"),
            primary_color: gsettings_get(schema, "primary-color"),
            picture_options: gsettings_get(schema, "picture-options"),
        };
        let path = backup_path();
        if let Some(p) = path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if let Ok(json) = serde_json::to_string(&backup) {
            let _ = std::fs::write(&path, json);
        }

        gsettings_set(schema, "picture-options", "'none'");
        gsettings_set(schema, "picture-uri", "''");
        if backup.picture_uri_dark.is_some() {
            gsettings_set(schema, "picture-uri-dark", "''");
        }
        gsettings_set(schema, "primary-color", "'#000000'");

        Self {
            backup: Some(backup),
        }
    }

    pub fn activate_in_background() -> crate::BackgroundWallpaperGuard {
        crate::BackgroundWallpaperGuard::start()
    }

    pub fn restore_leftover() {
        let path = backup_path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return;
        };
        if let Ok(b) = serde_json::from_str::<WallpaperBackup>(&raw) {
            restore_from_backup(&b);
        }
        let _ = std::fs::remove_file(&path);
    }
}

impl Drop for WallpaperBlackoutGuard {
    fn drop(&mut self) {
        if let Some(b) = self.backup.take() {
            restore_from_backup(&b);
            let _ = std::fs::remove_file(backup_path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_backup_roundtrip() {
        let b = WallpaperBackup {
            schema: "org.gnome.desktop.background".into(),
            picture_uri: Some("'file:///usr/share/backgrounds/warty-final-ubuntu.png'".into()),
            picture_uri_dark: Some("'file:///usr/share/backgrounds/dark.png'".into()),
            primary_color: Some("'#223344'".into()),
            picture_options: Some("'zoom'".into()),
        };
        let s = serde_json::to_string(&b).unwrap();
        let parsed: WallpaperBackup = serde_json::from_str(&s).unwrap();
        assert_eq!(parsed, b);
    }
}
