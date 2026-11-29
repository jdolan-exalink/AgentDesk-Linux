//! Captura de pantalla X11 con MIT-SHM + XDamage + XRandR + cursor XFixes.

use crate::{CaptureBackend, CaptureError, RawFrame, ScreenCapturer};
use agentdesk_protocol::{CursorShape, MonitorInfo};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::damage::{self, ConnectionExt as _, ReportLevel};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{self, ConnectionExt as _, ImageFormat};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

#[derive(Debug, Clone, Copy)]
pub struct MonitorGeom {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

fn query_monitors(conn: &RustConnection, root: xproto::Window, sw: u32, sh: u32) -> Vec<(MonitorInfo, MonitorGeom)> {
    let mut out = Vec::new();
    if let Ok(res_cookie) = conn.randr_get_screen_resources_current(root) {
        if let Ok(res) = res_cookie.reply() {
            let primary_out = conn
                .randr_get_output_primary(root)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| r.output)
                .unwrap_or(0);

            for &output in &res.outputs {
                let Some(oi) = conn
                    .randr_get_output_info(output, res.config_timestamp)
                    .ok()
                    .and_then(|c| c.reply().ok())
                else {
                    continue;
                };
                if oi.crtc == 0 || oi.connection != x11rb::protocol::randr::Connection::CONNECTED {
                    continue;
                }
                let Some(ci) = conn
                    .randr_get_crtc_info(oi.crtc, res.config_timestamp)
                    .ok()
                    .and_then(|c| c.reply().ok())
                else {
                    continue;
                };
                if ci.width == 0 || ci.height == 0 {
                    continue;
                }
                let idx = out.len();
                let name = String::from_utf8_lossy(&oi.name).into_owned();
                let is_primary = output == primary_out;
                out.push((
                    MonitorInfo {
                        index: idx,
                        name: if name.is_empty() { format!("Display {}", idx + 1) } else { name },
                        width: ci.width as u32,
                        height: ci.height as u32,
                        is_primary,
                    },
                    MonitorGeom {
                        x: ci.x as i32,
                        y: ci.y as i32,
                        width: ci.width as u32,
                        height: ci.height as u32,
                        is_primary,
                    },
                ));
            }
        }
    }

    if out.is_empty() {
        out.push((
            MonitorInfo {
                index: 0,
                name: "Display 1".into(),
                width: sw.max(1),
                height: sh.max(1),
                is_primary: true,
            },
            MonitorGeom {
                x: 0,
                y: 0,
                width: sw.max(1),
                height: sh.max(1),
                is_primary: true,
            },
        ));
    } else if !out.iter().any(|(m, _)| m.is_primary) {
        out[0].0.is_primary = true;
        out[0].1.is_primary = true;
    }

    // Ordenar para que el monitor primario quede en el índice 0, consistente con Windows.
    out.sort_by(|a, b| b.0.is_primary.cmp(&a.0.is_primary).then(a.1.x.cmp(&b.1.x)));
    for (i, (m, _)) in out.iter_mut().enumerate() {
        m.index = i;
    }
    out
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let Ok((conn, screen_num)) = RustConnection::connect(None) else {
        return vec![MonitorInfo {
            index: 0,
            name: "Stub Monitor".into(),
            width: 640,
            height: 360,
            is_primary: true,
        }];
    };
    let screen = &conn.setup().roots[screen_num];
    query_monitors(
        &conn,
        screen.root,
        screen.width_in_pixels as u32,
        screen.height_in_pixels as u32,
    )
    .into_iter()
    .map(|(m, _)| m)
    .collect()
}

pub fn monitor_desktop_rect(index: usize) -> Option<(i32, i32, i32, i32)> {
    let (conn, screen_num) = RustConnection::connect(None).ok()?;
    let screen = &conn.setup().roots[screen_num];
    let mons = query_monitors(
        &conn,
        screen.root,
        screen.width_in_pixels as u32,
        screen.height_in_pixels as u32,
    );
    let (_, g) = mons.get(index).or_else(|| mons.first())?;
    Some((g.x, g.y, g.width as i32, g.height as i32))
}

struct ShmBuffer {
    seg: shm::Seg,
    addr: *mut u8,
    size: usize,
    width: u32,
    height: u32,
}

unsafe impl Send for ShmBuffer {}

impl ShmBuffer {
    fn alloc(conn: &RustConnection, width: u32, height: u32) -> Option<Self> {
        let size = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if size == 0 {
            return None;
        }
        let shm_id = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
        if shm_id < 0 {
            return None;
        }
        let ptr = unsafe { libc::shmat(shm_id, std::ptr::null(), 0) };
        unsafe { libc::shmctl(shm_id, libc::IPC_RMID, std::ptr::null_mut()) };
        if ptr as isize == -1 {
            return None;
        }
        let Ok(seg) = conn.generate_id() else {
            unsafe { libc::shmdt(ptr) };
            return None;
        };
        if conn
            .shm_attach(seg, shm_id as u32, false)
            .ok()
            .and_then(|c| c.check().ok())
            .is_none()
        {
            unsafe { libc::shmdt(ptr) };
            return None;
        }
        Some(Self {
            seg,
            addr: ptr as *mut u8,
            size,
            width,
            height,
        })
    }

    fn detach(self, conn: &RustConnection) {
        let _ = conn.shm_detach(self.seg);
        let _ = conn.flush();
        unsafe { libc::shmdt(self.addr as *const libc::c_void) };
    }
}

pub struct X11Capturer {
    conn: Option<RustConnection>,
    root: xproto::Window,
    root_w: u32,
    root_h: u32,
    monitor_idx: usize,
    geom: MonitorGeom,
    shm: Option<ShmBuffer>,
    shm_supported: bool,
    damage: Option<damage::Damage>,
    has_initial: bool,
    xfixes_ok: bool,
}

impl Drop for X11Capturer {
    fn drop(&mut self) {
        if let Some(conn) = &self.conn {
            if let Some(d) = self.damage.take() {
                let _ = conn.damage_destroy(d);
            }
            if let Some(shm) = self.shm.take() {
                shm.detach(conn);
            }
            let _ = conn.flush();
        }
    }
}

impl X11Capturer {
    pub fn new() -> Self {
        Self::new_for_monitor(0)
    }

    pub fn new_for_monitor(monitor_idx: usize) -> Self {
        let Ok((conn, screen_num)) = RustConnection::connect(None) else {
            return Self {
                conn: None,
                root: 0,
                root_w: 640,
                root_h: 360,
                monitor_idx: 0,
                geom: MonitorGeom {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 360,
                    is_primary: true,
                },
                shm: None,
                shm_supported: false,
                damage: None,
                has_initial: false,
                xfixes_ok: false,
            };
        };

        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let root_w = screen.width_in_pixels as u32;
        let root_h = screen.height_in_pixels as u32;

        let mons = query_monitors(&conn, root, root_w, root_h);
        let (idx, geom) = mons
            .get(monitor_idx)
            .map(|(_, g)| (monitor_idx, *g))
            .unwrap_or_else(|| (0, mons[0].1));

        let shm_supported = conn
            .shm_query_version()
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();

        let xfixes_ok = conn
            .xfixes_query_version(4, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();

        let damage = if conn
            .damage_query_version(1, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some()
        {
            conn.generate_id().ok().and_then(|did| {
                conn.damage_create(did, root, ReportLevel::NON_EMPTY)
                    .ok()
                    .and_then(|c| c.check().ok())
                    .map(|_| did)
            })
        } else {
            None
        };
        let _ = conn.flush();

        Self {
            conn: Some(conn),
            root,
            root_w,
            root_h,
            monitor_idx: idx,
            geom,
            shm: None,
            shm_supported,
            damage,
            has_initial: false,
            xfixes_ok,
        }
    }

    pub fn switch_monitor(&mut self, monitor_idx: usize) -> bool {
        let Some(conn) = &self.conn else {
            return false;
        };
        let mons = query_monitors(conn, self.root, self.root_w, self.root_h);
        if let Some((_, g)) = mons.get(monitor_idx) {
            self.monitor_idx = monitor_idx;
            self.geom = *g;
            if let Some(old_shm) = self.shm.take() {
                old_shm.detach(conn);
            }
            self.has_initial = false;
            true
        } else {
            false
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.geom.width, self.geom.height)
    }

    pub fn backend(&self) -> CaptureBackend {
        if self.conn.is_some() {
            CaptureBackend::X11
        } else {
            CaptureBackend::Stub
        }
    }

    fn drain_damage_events(conn: &RustConnection) -> bool {
        let mut damaged = false;
        while let Ok(Some(ev)) = conn.poll_for_event() {
            if matches!(ev, Event::DamageNotify(_)) {
                damaged = true;
            }
        }
        damaged
    }

    fn capture_current_bgra(&mut self, out_bgra: &mut Vec<u8>) -> Result<(u32, u32), CaptureError> {
        let Some(conn) = self.conn.as_ref() else {
            out_bgra.resize(640 * 360 * 4, 32);
            return Ok((640, 360));
        };

        let w = self.geom.width.max(2);
        let h = self.geom.height.max(2);
        let x = self.geom.x as i16;
        let y = self.geom.y as i16;

        if self.shm_supported {
            let need_realloc = self
                .shm
                .as_ref()
                .map_or(true, |s| s.width != w || s.height != h);
            if need_realloc {
                if let Some(old) = self.shm.take() {
                    old.detach(conn);
                }
                self.shm = ShmBuffer::alloc(conn, w, h);
                if self.shm.is_none() {
                    self.shm_supported = false;
                }
            }
            if let Some(shm) = &self.shm {
                if let Ok(cookie) =
                    conn.shm_get_image(self.root, x, y, w as u16, h as u16, !0, ImageFormat::Z_PIXMAP.into(), shm.seg, 0)
                {
                    if let Ok(reply) = cookie.reply() {
                        if reply.depth >= 24 {
                            let bytes = (w as usize) * (h as usize) * 4;
                            out_bgra.resize(bytes, 255);
                            unsafe {
                                std::ptr::copy_nonoverlapping(shm.addr, out_bgra.as_mut_ptr(), bytes.min(shm.size));
                            }
                            for px in out_bgra.chunks_exact_mut(4) {
                                px[3] = 255;
                            }
                            return Ok((w, h));
                        }
                    }
                }
                // Si SHM falló en este servidor X (ej. algún proxy), desactivar y usar get_image.
                self.shm_supported = false;
            }
        }

        let reply = conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                x,
                y,
                w as u16,
                h as u16,
                !0,
            )
            .map_err(|e| CaptureError::Backend(e.to_string()))?
            .reply()
            .map_err(|e| CaptureError::Backend(e.to_string()))?;

        let need = (w as usize) * (h as usize) * 4;
        if reply.data.len() >= need {
            out_bgra.resize(need, 255);
            out_bgra.copy_from_slice(&reply.data[..need]);
            for px in out_bgra.chunks_exact_mut(4) {
                px[3] = 255;
            }
            Ok((w, h))
        } else {
            Err(CaptureError::Backend(format!(
                "X11 get_image formato inesperado (depth={}, len={})",
                reply.depth,
                reply.data.len()
            )))
        }
    }

    pub fn capture_bgra_if_changed(
        &mut self,
        timeout_ms: u32,
        out_bgra: &mut Vec<u8>,
    ) -> Result<Option<(u32, u32)>, CaptureError> {
        let Some(conn) = self.conn.as_ref() else {
            out_bgra.resize(640 * 360 * 4, 32);
            return Ok(Some((640, 360)));
        };

        if let (Some(did), true) = (self.damage, self.has_initial) {
            let mut damaged = Self::drain_damage_events(conn);
            if !damaged && timeout_ms > 0 {
                let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
                while Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(4));
                    if Self::drain_damage_events(conn) {
                        damaged = true;
                        break;
                    }
                }
            }
            if !damaged {
                return Ok(None);
            }
            let _ = conn.damage_subtract(did, 0u32, 0u32);
            let _ = conn.flush();
        } else if let Some(did) = self.damage {
            let _ = Self::drain_damage_events(conn);
            let _ = conn.damage_subtract(did, 0u32, 0u32);
            let _ = conn.flush();
        }

        let dims = self.capture_current_bgra(out_bgra)?;
        self.has_initial = true;
        Ok(Some(dims))
    }

    pub fn capture_cursor_state(&self) -> Option<(f32, f32, bool, CursorShape)> {
        let conn = self.conn.as_ref()?;
        let gw = self.geom.width.max(1) as f32;
        let gh = self.geom.height.max(1) as f32;

        if self.xfixes_ok {
            if let Some(reply) = conn
                .xfixes_get_cursor_image_and_name()
                .ok()
                .and_then(|c| c.reply().ok())
            {
                let nx = ((reply.x as i32 - self.geom.x) as f32 / gw).clamp(0.0, 1.0);
                let ny = ((reply.y as i32 - self.geom.y) as f32 / gh).clamp(0.0, 1.0);
                let name = String::from_utf8_lossy(&reply.name).to_ascii_lowercase();
                let shape = if name.contains("xterm") || name.contains("ibeam") || name.contains("text") {
                    CursorShape::IBeam
                } else if name.contains("hand") || name.contains("pointer") {
                    CursorShape::Hand
                } else if name.contains("watch") || name.contains("wait") || name.contains("progress") {
                    CursorShape::Wait
                } else if name.contains("ns") || name.contains("v_double") || name.contains("row-resize") {
                    CursorShape::SizeNS
                } else if name.contains("ew") || name.contains("h_double") || name.contains("col-resize") {
                    CursorShape::SizeWE
                } else if name.contains("fleur") || name.contains("move") || name.contains("all-scroll") {
                    CursorShape::SizeAll
                } else if name.contains("cross") {
                    CursorShape::Cross
                } else {
                    CursorShape::Arrow
                };
                return Some((nx, ny, true, shape));
            }
        }

        let qp = conn.query_pointer(self.root).ok()?.reply().ok()?;
        let nx = ((qp.root_x as i32 - self.geom.x) as f32 / gw).clamp(0.0, 1.0);
        let ny = ((qp.root_y as i32 - self.geom.y) as f32 / gh).clamp(0.0, 1.0);
        Some((nx, ny, true, CursorShape::Arrow))
    }
}

impl ScreenCapturer for X11Capturer {
    fn capture_rgba(&mut self) -> Result<RawFrame, CaptureError> {
        let mut buf = Vec::new();
        let (w, h) = self.capture_current_bgra(&mut buf)?;
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Ok(RawFrame {
            width: w,
            height: h,
            rgba: buf,
            backend: self.backend(),
        })
    }

    fn dimensions(&self) -> (u32, u32) {
        self.dimensions()
    }

    fn backend(&self) -> CaptureBackend {
        self.backend()
    }
}
