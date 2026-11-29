//! Dispositivo de entrada virtual Linux (`/dev/uinput`) como respaldo para Wayland/headless.

use super::keymap::vk_to_evdev;
use agentdesk_protocol::{InputEvent, MouseBtn};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::sync::{Mutex, OnceLock};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;

const SYN_REPORT: u16 = 0x00;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const REL_WHEEL: u16 = 0x08;

const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;

const UI_DEV_CREATE: libc::Ioctl = 0x5501;
const UI_DEV_DESTROY: libc::Ioctl = 0x5502;
const UI_SET_EVBIT: libc::Ioctl = 0x4004_5564;
const UI_SET_KEYBIT: libc::Ioctl = 0x4004_5565;
const UI_SET_RELBIT: libc::Ioctl = 0x4004_5566;
const UI_SET_ABSBIT: libc::Ioctl = 0x4004_5567;
const UI_SET_PROPBIT: libc::Ioctl = 0x4004_556e;
const INPUT_PROP_DIRECT: libc::c_int = 0x01;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputUserDev {
    name: [u8; 80],
    id: InputId,
    ff_effects_max: u32,
    absmax: [i32; 64],
    absmin: [i32; 64],
    absfuzz: [i32; 64],
    absflat: [i32; 64],
}

#[repr(C)]
struct InputEventRaw {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
    type_: u16,
    code: u16,
    value: i32,
}

pub struct UinputDevice {
    file: File,
}

impl Drop for UinputDevice {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
        }
    }
}

impl UinputDevice {
    pub fn try_open() -> Option<Self> {
        let mut file = OpenOptions::new().write(true).open("/dev/uinput").ok()?;
        let fd = file.as_raw_fd();
        unsafe {
            if libc::ioctl(fd, UI_SET_EVBIT, EV_SYN as libc::c_int) < 0 {
                return None;
            }
            if libc::ioctl(fd, UI_SET_EVBIT, EV_KEY as libc::c_int) < 0 {
                return None;
            }
            if libc::ioctl(fd, UI_SET_EVBIT, EV_ABS as libc::c_int) < 0 {
                return None;
            }
            if libc::ioctl(fd, UI_SET_EVBIT, EV_REL as libc::c_int) < 0 {
                return None;
            }
            let _ = libc::ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_DIRECT);

            let _ = libc::ioctl(fd, UI_SET_ABSBIT, ABS_X as libc::c_int);
            let _ = libc::ioctl(fd, UI_SET_ABSBIT, ABS_Y as libc::c_int);
            let _ = libc::ioctl(fd, UI_SET_RELBIT, REL_WHEEL as libc::c_int);

            for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
                let _ = libc::ioctl(fd, UI_SET_KEYBIT, btn as libc::c_int);
            }
            for k in 1..=248u16 {
                let _ = libc::ioctl(fd, UI_SET_KEYBIT, k as libc::c_int);
            }
        }

        let mut dev = UinputUserDev {
            name: [0; 80],
            id: InputId {
                bustype: 0x06, // BUS_VIRTUAL
                vendor: 0x1D6B,
                product: 0x0104,
                version: 1,
            },
            ff_effects_max: 0,
            absmax: [0; 64],
            absmin: [0; 64],
            absfuzz: [0; 64],
            absflat: [0; 64],
        };
        let label = b"AgentDesk Virtual Input";
        dev.name[..label.len()].copy_from_slice(label);
        dev.absmin[ABS_X as usize] = 0;
        dev.absmax[ABS_X as usize] = 65535;
        dev.absmin[ABS_Y as usize] = 0;
        dev.absmax[ABS_Y as usize] = 65535;

        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&dev as *const UinputUserDev) as *const u8,
                std::mem::size_of::<UinputUserDev>(),
            )
        };
        file.write_all(bytes).ok()?;
        if unsafe { libc::ioctl(fd, UI_DEV_CREATE) } < 0 {
            return None;
        }
        Some(Self { file })
    }

    fn emit(&mut self, type_: u16, code: u16, value: i32) {
        let ev = InputEventRaw {
            tv_sec: 0,
            tv_usec: 0,
            type_,
            code,
            value,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&ev as *const InputEventRaw) as *const u8,
                std::mem::size_of::<InputEventRaw>(),
            )
        };
        let _ = self.file.write_all(bytes);
    }

    fn syn(&mut self) {
        self.emit(EV_SYN, SYN_REPORT, 0);
    }

    pub fn inject(&mut self, ev: &InputEvent) {
        match ev {
            InputEvent::MouseMoveNorm { x, y } => {
                let ax = (x.clamp(0.0, 1.0) * 65535.0).round() as i32;
                let ay = (y.clamp(0.0, 1.0) * 65535.0).round() as i32;
                self.emit(EV_ABS, ABS_X, ax);
                self.emit(EV_ABS, ABS_Y, ay);
                self.syn();
            }
            InputEvent::MouseButton { button, pressed } => {
                let code = match button {
                    MouseBtn::Left => BTN_LEFT,
                    MouseBtn::Right => BTN_RIGHT,
                    MouseBtn::Middle => BTN_MIDDLE,
                };
                self.emit(EV_KEY, code, i32::from(*pressed));
                self.syn();
            }
            InputEvent::MouseWheel { delta_y } => {
                if *delta_y != 0 {
                    let steps = (*delta_y / 120).clamp(-5, 5);
                    let steps = if steps == 0 {
                        if *delta_y > 0 { 1 } else { -1 }
                    } else {
                        steps
                    };
                    self.emit(EV_REL, REL_WHEEL, steps);
                    self.syn();
                }
            }
            InputEvent::Key { vk, pressed } => {
                if let Some(code) = vk_to_evdev(*vk) {
                    self.emit(EV_KEY, code, i32::from(*pressed));
                    self.syn();
                }
            }
            InputEvent::UnicodeChar { .. } => {}
        }
    }
}

pub fn inject_fallback(ev: &InputEvent) -> bool {
    static DEV: OnceLock<Option<Mutex<UinputDevice>>> = OnceLock::new();
    let Some(lock) = DEV.get_or_init(|| UinputDevice::try_open().map(Mutex::new)).as_ref() else {
        return false;
    };
    if let Ok(mut d) = lock.lock() {
        d.inject(ev);
        true
    } else {
        false
    }
}
