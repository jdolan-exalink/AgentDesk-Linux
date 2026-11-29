//! Backend Linux unificado (Wayland Portal+PipeWire y X11 MIT-SHM/XDamage/XTest).

pub mod clipboard;
pub mod keymap;
pub mod uinput;
pub mod wallpaper;
pub mod wayland_portal;
pub mod x11_capture;
pub mod x11_input;

use crate::{CaptureBackend, CaptureError, RawFrame, ScreenCapturer};
use agentdesk_protocol::{CursorShape, InputEvent, MonitorInfo};
pub use clipboard::{
    clipboard_sequence_number, read_clipboard_files, read_clipboard_text, write_clipboard_files,
    write_clipboard_text,
};
pub use wallpaper::WallpaperBlackoutGuard;

pub fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

pub enum WindowsCapturer {
    Wayland(wayland_portal::WaylandCapturer),
    X11(x11_capture::X11Capturer),
}

impl WindowsCapturer {
    pub fn new() -> Self {
        Self::new_for_monitor(0)
    }

    pub fn new_for_monitor(monitor_idx: usize) -> Self {
        if is_wayland() {
            if let Ok(w) = wayland_portal::WaylandCapturer::try_new(monitor_idx) {
                return Self::Wayland(w);
            }
        }
        Self::X11(x11_capture::X11Capturer::new_for_monitor(monitor_idx))
    }

    pub fn switch_monitor(&mut self, monitor_idx: usize) -> bool {
        match self {
            Self::Wayland(w) => w.switch_monitor(monitor_idx),
            Self::X11(x) => x.switch_monitor(monitor_idx),
        }
    }

    pub fn capture_bgra_if_changed(
        &mut self,
        timeout_ms: u32,
        out_bgra: &mut Vec<u8>,
    ) -> Result<Option<(u32, u32)>, CaptureError> {
        match self {
            Self::Wayland(w) => w.capture_bgra_if_changed(timeout_ms, out_bgra),
            Self::X11(x) => x.capture_bgra_if_changed(timeout_ms, out_bgra),
        }
    }

    pub fn capture_cursor_state(&self) -> Option<(f32, f32, bool, CursorShape)> {
        match self {
            Self::Wayland(w) => w.capture_cursor_state(),
            Self::X11(x) => x.capture_cursor_state(),
        }
    }
}

impl ScreenCapturer for WindowsCapturer {
    fn capture_rgba(&mut self) -> Result<RawFrame, CaptureError> {
        match self {
            Self::Wayland(w) => w.capture_rgba(),
            Self::X11(x) => x.capture_rgba(),
        }
    }

    fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Wayland(w) => w.dimensions(),
            Self::X11(x) => x.dimensions(),
        }
    }

    fn backend(&self) -> CaptureBackend {
        match self {
            Self::Wayland(w) => w.backend(),
            Self::X11(x) => x.backend(),
        }
    }
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    if is_wayland() {
        wayland_portal::enumerate_monitors()
    } else {
        x11_capture::enumerate_monitors()
    }
}

pub fn monitor_desktop_rect(index: usize) -> Option<(i32, i32, i32, i32)> {
    if is_wayland() {
        wayland_portal::monitor_desktop_rect(index)
            .or_else(|| x11_capture::monitor_desktop_rect(index))
    } else {
        x11_capture::monitor_desktop_rect(index)
    }
}

pub fn set_input_target_monitor(index: usize) {
    wayland_portal::set_input_target_monitor(index);
    x11_input::set_input_target_monitor(index);
}

pub fn inject_input_event(ev: &InputEvent) {
    if is_wayland() {
        if wayland_portal::inject_input_event(ev) {
            return;
        }
        if uinput::inject_fallback(ev) {
            return;
        }
    }
    x11_input::inject_input_event(ev);
}

pub fn inject_input_event_checked(ev: &InputEvent) -> Option<(i32, i32)> {
    if is_wayland() {
        inject_input_event(ev);
        return None;
    }
    x11_input::inject_input_event_checked(ev)
}

pub fn cursor_is_at(target: (i32, i32)) -> bool {
    if is_wayland() {
        true
    } else {
        x11_input::cursor_is_at(target)
    }
}

pub fn inject_special_combo(combo: &str) {
    if is_wayland() && wayland_portal::inject_special_combo(combo) {
        return;
    }
    x11_input::inject_special_combo(combo);
}

pub fn current_process_private_mb() -> f64 {
    #[cfg(target_os = "linux")]
    if let Ok(raw) = std::fs::read_to_string("/proc/self/status") {
        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<f64>().ok()) {
                    return (kb / 1024.0 * 10.0).round() / 10.0;
                }
            }
        }
    }
    0.0
}

#[cfg(test)]
mod live_tests {
    use super::*;

    #[test]
    #[ignore]
    fn x11_live_capture_and_clipboard_probe() {
        let mons = enumerate_monitors();
        println!("monitors: {mons:?}");
        assert!(!mons.is_empty());
        assert_ne!(mons[0].name, "Stub Monitor");

        let mut cap = WindowsCapturer::new();
        assert_eq!(cap.backend(), crate::CaptureBackend::X11);
        let mut bgra = Vec::new();
        let dims = cap.capture_bgra_if_changed(50, &mut bgra).unwrap().unwrap();
        println!("captured frame: {dims:?}, bytes={}", bgra.len());
        assert!(dims.0 >= 640 && dims.1 >= 360);
        assert_eq!(bgra.len(), (dims.0 * dims.1 * 4) as usize);

        let cur = cap.capture_cursor_state();
        println!("cursor: {cur:?}");
        assert!(cur.is_some());

        let wrote = write_clipboard_text("agentdesk-test-ñ");
        println!("clipboard write={wrote}");
        if wrote {
            let read = read_clipboard_text();
            println!("clipboard read={read:?}");
            assert_eq!(read.as_deref(), Some("agentdesk-test-ñ"));
        }

        let wb = crate::WhiteboardOverlay::new();
        wb.set_visible(true);
        wb.add_stroke(agentdesk_protocol::WhiteboardStroke {
            id: 1,
            tool: agentdesk_protocol::WhiteboardTool::Pen,
            color_rgba: 0x00FF00FF,
            thickness: 8.0,
            points: vec![(0.2, 0.2), (0.4, 0.4)],
        });
        std::thread::sleep(std::time::Duration::from_millis(80));
        wb.clear();
        wb.set_visible(false);

        let ptr = crate::RemotePointer::new();
        ptr.move_to(0.5, 0.5);
        std::thread::sleep(std::time::Duration::from_millis(50));
        ptr.hide();

        println!("idle_secs={:?}", crate::hostdiag::user_idle_secs());
        println!("private_mb={}", current_process_private_mb());
    }
}
