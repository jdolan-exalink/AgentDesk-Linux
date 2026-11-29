//! Puntero del técnico dibujado sobre la pantalla del equipo controlado: una flecha azul
//! de AgentDesk (con halo) que sigue las coordenadas que manda el visor, para que el
//! usuario vea dónde está señalando el técnico aunque el control esté en pausa.

#[cfg(windows)]
mod win_ptr {
    use crate::win::monitor_desktop_rect;
    use std::sync::mpsc;
    use std::thread::JoinHandle;
    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
        AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetSystemMetrics, PostMessageW, PostQuitMessage, RegisterClassW, SetWindowPos, ShowWindow,
        TranslateMessage, UpdateLayeredWindow, HWND_TOPMOST, MSG, SM_CXSCREEN, SM_CYSCREEN,
        SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WM_APP, WM_CLOSE,
        WM_DESTROY, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };

    const WM_PTR_SYNC: u32 = WM_APP + 9;
    /// Lado de la ventana del puntero (px físicos) y posición de la punta dentro de ella.
    const SIDE: i32 = 48;
    const TIP: i32 = 12;
    /// Azul de AgentDesk (acento del cliente).
    const BLUE: (u8, u8, u8) = (0x3B, 0x7B, 0xFF);

    enum Cmd {
        Move(f32, f32),
        Hide,
        Monitor(usize),
        Close,
    }

    pub struct Pointer {
        hwnd: isize,
        tx: mpsc::Sender<Cmd>,
        thread: Option<JoinHandle<()>>,
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// Flecha clásica de puntero, con la punta en (0,0); unidades ≈ px a 100 %.
    const ARROW: [(f32, f32); 7] = [
        (0.0, 0.0),
        (0.0, 23.0),
        (6.0, 17.5),
        (10.0, 26.5),
        (14.0, 24.8),
        (10.2, 16.0),
        (17.5, 16.0),
    ];

    fn inside(poly: &[(f32, f32)], x: f32, y: f32) -> bool {
        let mut c = false;
        let mut j = poly.len() - 1;
        for i in 0..poly.len() {
            let (xi, yi) = poly[i];
            let (xj, yj) = poly[j];
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                c = !c;
            }
            j = i;
        }
        c
    }

    fn edge_dist(poly: &[(f32, f32)], x: f32, y: f32) -> f32 {
        let mut best = f32::MAX;
        let mut j = poly.len() - 1;
        for i in 0..poly.len() {
            let (ax, ay) = poly[j];
            let (bx, by) = poly[i];
            let (dx, dy) = (bx - ax, by - ay);
            let len2 = (dx * dx + dy * dy).max(1e-6);
            let t = (((x - ax) * dx + (y - ay) * dy) / len2).clamp(0.0, 1.0);
            let (px, py) = (ax + dx * t - x, ay + dy * t - y);
            best = best.min((px * px + py * py).sqrt());
            j = i;
        }
        best
    }

    /// BGRA premultiplicado de la flecha con halo, `SIDE`×`SIDE`.
    pub(super) fn render_arrow(scale: f32) -> Vec<u8> {
        let poly: Vec<(f32, f32)> = ARROW.iter().map(|(x, y)| (x * scale, y * scale)).collect();
        let outline = 1.7 * scale.max(1.0);
        let halo_r = 11.0 * scale.max(1.0);
        let mut buf = vec![0u8; (SIDE * SIDE * 4) as usize];
        const SS: i32 = 4;
        for py in 0..SIDE {
            for px in 0..SIDE {
                let (mut r, mut g, mut b, mut a) = (0f32, 0f32, 0f32, 0f32);
                for sy in 0..SS {
                    for sx in 0..SS {
                        let x = px as f32 + (sx as f32 + 0.5) / SS as f32 - TIP as f32;
                        let y = py as f32 + (sy as f32 + 0.5) / SS as f32 - TIP as f32;
                        let (cr, cg, cb, ca) = if inside(&poly, x, y) {
                            if edge_dist(&poly, x, y) < outline {
                                (255.0, 255.0, 255.0, 1.0)
                            } else {
                                (BLUE.0 as f32, BLUE.1 as f32, BLUE.2 as f32, 1.0)
                            }
                        } else if (x * x + y * y).sqrt() < halo_r {
                            (BLUE.0 as f32, BLUE.1 as f32, BLUE.2 as f32, 0.28)
                        } else {
                            (0.0, 0.0, 0.0, 0.0)
                        };
                        r += cr * ca;
                        g += cg * ca;
                        b += cb * ca;
                        a += ca;
                    }
                }
                let n = (SS * SS) as f32;
                let idx = ((py * SIDE + px) * 4) as usize;
                buf[idx] = (b / n).round().min(255.0) as u8;
                buf[idx + 1] = (g / n).round().min(255.0) as u8;
                buf[idx + 2] = (r / n).round().min(255.0) as u8;
                buf[idx + 3] = (a / n * 255.0).round().min(255.0) as u8;
            }
        }
        buf
    }

    unsafe fn paint(hwnd: HWND, pixels: &[u8], x: i32, y: i32) {
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SIDE,
                biHeight: -SIDE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem_dc);
            return;
        };
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
            let old = SelectObject(mem_dc, dib);
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&POINT { x, y }),
                Some(&SIZE { cx: SIDE, cy: SIDE }),
                mem_dc,
                Some(&POINT { x: 0, y: 0 }),
                windows::Win32::Foundation::COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem_dc, old);
        }
        let _ = DeleteObject(dib);
        let _ = DeleteDC(mem_dc);
    }

    fn monitor_rect(index: usize) -> (i32, i32, i32, i32) {
        monitor_desktop_rect(index).unwrap_or_else(|| unsafe {
            (0, 0, GetSystemMetrics(SM_CXSCREEN).max(640), GetSystemMetrics(SM_CYSCREEN).max(480))
        })
    }

    impl Pointer {
        pub fn new() -> Self {
            let (tx, rx) = mpsc::channel::<Cmd>();
            let (hwnd_tx, hwnd_rx) = mpsc::sync_channel::<isize>(1);
            let thread = std::thread::spawn(move || unsafe {
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let cls = w!("AgentDeskRemotePointer");
                let wc = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: hinst.into(), lpszClassName: cls, ..Default::default() };
                let _ = RegisterClassW(&wc);
                let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
                let Ok(hwnd) = CreateWindowExW(ex, cls, w!("AgentDesk Puntero"), WS_POPUP, 0, 0, SIDE, SIDE, None, None, hinst, None) else {
                    let _ = hwnd_tx.send(0);
                    return;
                };
                let _ = hwnd_tx.send(hwnd.0 as isize);
                let pixels = render_arrow(1.25);
                let mut bounds = monitor_rect(0);
                let mut painted = false;
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if msg.message == WM_PTR_SYNC {
                        // Sólo importa la última posición pendiente.
                        let mut target: Option<Option<(f32, f32)>> = None;
                        while let Ok(cmd) = rx.try_recv() {
                            match cmd {
                                Cmd::Move(x, y) => target = Some(Some((x, y))),
                                Cmd::Hide => target = Some(None),
                                Cmd::Monitor(i) => bounds = monitor_rect(i),
                                Cmd::Close => {
                                    let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                                }
                            }
                        }
                        match target {
                            Some(Some((nx, ny))) => {
                                let (vx, vy, vw, vh) = bounds;
                                let x = vx + (nx.clamp(0.0, 1.0) * vw as f32) as i32 - TIP;
                                let y = vy + (ny.clamp(0.0, 1.0) * vh as f32) as i32 - TIP;
                                if painted {
                                    let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW);
                                } else {
                                    paint(hwnd, &pixels, x, y);
                                    let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW);
                                    painted = true;
                                }
                            }
                            Some(None) => {
                                let _ = ShowWindow(hwnd, SW_HIDE);
                            }
                            None => {}
                        }
                    } else {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });
            let hwnd = hwnd_rx.recv().unwrap_or(0);
            Self { hwnd, tx, thread: Some(thread) }
        }

        fn send(&self, cmd: Cmd) {
            if self.tx.send(cmd).is_ok() && self.hwnd != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(self.hwnd as *mut _), WM_PTR_SYNC, WPARAM(0), LPARAM(0));
                }
            }
        }

        pub fn move_to(&self, nx: f32, ny: f32) {
            self.send(Cmd::Move(nx, ny));
        }
        pub fn hide(&self) {
            self.send(Cmd::Hide);
        }
        pub fn set_monitor(&self, idx: usize) {
            self.send(Cmd::Monitor(idx));
        }
    }

    impl Drop for Pointer {
        fn drop(&mut self) {
            self.send(Cmd::Close);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

/// Flecha azul que marca dónde apunta el técnico (coordenadas normalizadas del monitor
/// capturado). Se crea oculta; `move_to` la muestra.
pub struct RemotePointer {
    #[cfg(windows)]
    inner: win_ptr::Pointer,
}

impl Default for RemotePointer {
    fn default() -> Self {
        Self::new()
    }
}

impl RemotePointer {
    pub fn new() -> Self {
        Self {
            #[cfg(windows)]
            inner: win_ptr::Pointer::new(),
        }
    }

    pub fn move_to(&self, nx: f32, ny: f32) {
        #[cfg(windows)]
        self.inner.move_to(nx, ny);
        #[cfg(not(windows))]
        let _ = (nx, ny);
    }

    pub fn hide(&self) {
        #[cfg(windows)]
        self.inner.hide();
    }

    pub fn set_monitor(&self, idx: usize) {
        #[cfg(windows)]
        self.inner.set_monitor(idx);
        #[cfg(not(windows))]
        let _ = idx;
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn arrow_has_opaque_body_and_transparent_corner() {
        let px = win_ptr::render_arrow(1.25);
        let side = 48usize;
        let at = |x: usize, y: usize| px[(y * side + x) * 4 + 3];
        // Cuerpo de la flecha (debajo-derecha de la punta): opaco.
        assert!(at(15, 26) > 240);
        // Esquina lejana: transparente.
        assert_eq!(at(47, 0), 0);
    }

    /// Mueve el puntero en círculo 4 s para mirarlo:
    /// `cargo test -p agentdesk-capture remote_pointer_demo -- --ignored`.
    #[test]
    #[ignore]
    fn remote_pointer_demo() {
        let p = RemotePointer::new();
        for i in 0..200 {
            let t = i as f32 * 0.06;
            p.move_to(0.5 + t.cos() * 0.2, 0.5 + t.sin() * 0.2);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        p.hide();
    }
}
