//! Muestra rápida de recursos (kind "live"): CPU, RAM, discos, GPU y red sin
//! lanzar PowerShell. La usan el panel de salud del cliente (cada segundo) y
//! el muestreo preventivo del servidor (cada minuto). El uso de CPU y de red
//! es la media desde la muestra anterior, así que con una muestra por minuto
//! el servidor recibe la media del minuto.

use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use sysinfo::{Disks, Networks, System};

struct LiveState {
    sys: System,
    disks: Disks,
    nets: Networks,
    last: Instant,
    #[cfg(windows)]
    pdh: Option<pdh::Query>,
    #[cfg(target_os = "linux")]
    io_ticks: Option<(u64, Instant)>,
}

fn state() -> &'static Mutex<LiveState> {
    static S: OnceLock<Mutex<LiveState>> = OnceLock::new();
    S.get_or_init(|| {
        let mut sys = System::new();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        Mutex::new(LiveState {
            sys,
            disks: Disks::new_with_refreshed_list(),
            nets: Networks::new_with_refreshed_list(),
            last: Instant::now(),
            #[cfg(windows)]
            pdh: pdh::Query::open(),
            #[cfg(target_os = "linux")]
            io_ticks: None,
        })
    })
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Discos fijos que interesan (sin volúmenes de sistema de solo lectura ni
/// pseudo sistemas de archivos de Linux).
fn keep_disk(mount: &str, fs: &str, removable: bool, total: u64) -> bool {
    if removable || total < 1_000_000_000 {
        return false;
    }
    if cfg!(windows) {
        return true;
    }
    let fs = fs.to_ascii_lowercase();
    if ["squashfs", "overlay", "tmpfs", "devtmpfs", "iso9660", "ramfs"].contains(&fs.as_str()) {
        return false;
    }
    !(mount.starts_with("/snap") || mount.starts_with("/boot/efi") || mount.starts_with("/run") || mount.starts_with("/var/lib/docker"))
}

pub fn collect_live() -> Value {
    let Ok(mut st) = state().lock() else {
        return json!({ "kind": "live", "error": "estado bloqueado" });
    };
    let st = &mut *st;
    st.sys.refresh_cpu_usage();
    st.sys.refresh_memory();
    st.disks.refresh_list();
    st.nets.refresh();
    let secs = st.last.elapsed().as_secs_f64().max(0.2);
    st.last = Instant::now();

    let cpu = round1(st.sys.global_cpu_usage() as f64);
    let total_mb = st.sys.total_memory() as f64 / 1_048_576.0;
    let used_mb = st.sys.used_memory() as f64 / 1_048_576.0;
    let ram_pct = if total_mb > 0.0 { round1(used_mb * 100.0 / total_mb) } else { 0.0 };

    let mut disks = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut c_free: Option<f64> = None;
    let mut min_free: Option<f64> = None;
    for d in st.disks.list() {
        let mount = d.mount_point().to_string_lossy().to_string();
        let fs = d.file_system().to_string_lossy().to_string();
        let total = d.total_space();
        if !keep_disk(&mount, &fs, d.is_removable(), total) || !seen.insert(mount.clone()) {
            continue;
        }
        let free = d.available_space();
        let free_pct = round1(free as f64 * 100.0 / total as f64);
        let mount_label = mount.trim_end_matches('\\').to_string();
        if mount_label.eq_ignore_ascii_case("C:") || (!cfg!(windows) && mount == "/") {
            c_free = Some(free_pct);
        }
        min_free = Some(min_free.map_or(free_pct, |m: f64| m.min(free_pct)));
        disks.push(json!({
            "mount": mount_label,
            "total_gb": round1(total as f64 / 1e9),
            "free_gb": round1(free as f64 / 1e9),
            "free_pct": free_pct,
            "used_pct": round1(100.0 - free_pct),
        }));
    }

    let (mut rx, mut tx) = (0u64, 0u64);
    for (name, n) in st.nets.list() {
        let lname = name.to_ascii_lowercase();
        if lname == "lo" || lname.contains("loopback") {
            continue;
        }
        rx += n.received();
        tx += n.transmitted();
    }

    #[cfg(windows)]
    let (gpu, disk_active) = st.pdh.as_mut().map(|q| q.sample()).unwrap_or((None, None));
    #[cfg(target_os = "linux")]
    let (gpu, disk_active) = (linux_gpu(), linux_disk_active(&mut st.io_ticks));
    #[cfg(not(any(windows, target_os = "linux")))]
    let (gpu, disk_active): (Option<f64>, Option<f64>) = (None, None);

    json!({
        "kind": "live",
        "hostname": System::host_name().unwrap_or_default(),
        "uptime_hours": round1(System::uptime() as f64 / 3600.0),
        "cpu_pct": cpu,
        "cpu_load_pct": cpu,
        "cores": st.sys.cpus().len(),
        "ram_pct": ram_pct,
        "ram_total_mb": total_mb.round(),
        "ram_used_mb": used_mb.round(),
        "ram_free_mb": (total_mb - used_mb).max(0.0).round(),
        "c_drive_free_pct": c_free.or(min_free),
        "disk_min_free_pct": min_free,
        "disk_active_pct": disk_active.map(round1),
        "disks": disks,
        "gpu_pct": gpu.map(round1),
        "net_rx_bps": (rx as f64 / secs).round(),
        "net_tx_bps": (tx as f64 / secs).round(),
    })
}

#[cfg(target_os = "linux")]
fn linux_gpu() -> Option<f64> {
    // AMD (y algunos Intel) publican el uso en sysfs.
    for i in 0..4 {
        if let Ok(s) = std::fs::read_to_string(format!("/sys/class/drm/card{i}/device/gpu_busy_percent")) {
            if let Ok(v) = s.trim().parse::<f64>() {
                return Some(v);
            }
        }
    }
    static HAS_NVSMI: OnceLock<bool> = OnceLock::new();
    if *HAS_NVSMI.get_or_init(|| std::path::Path::new("/usr/bin/nvidia-smi").exists()) {
        let out = std::process::Command::new("/usr/bin/nvidia-smi")
            .args(["--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"])
            .output()
            .ok()?;
        return String::from_utf8_lossy(&out.stdout).lines().next()?.trim().parse::<f64>().ok();
    }
    None
}

/// % del tiempo con el disco ocupado (io_ticks de /proc/diskstats, el más alto).
#[cfg(target_os = "linux")]
fn linux_disk_active(prev: &mut Option<(u64, Instant)>) -> Option<f64> {
    let s = std::fs::read_to_string("/proc/diskstats").ok()?;
    let mut ticks = 0u64;
    for l in s.lines() {
        let c: Vec<&str> = l.split_whitespace().collect();
        if c.len() < 13 {
            continue;
        }
        let name = c[2];
        let whole = (name.starts_with("sd") || name.starts_with("vd") || name.starts_with("xvd")) && !name.chars().last().is_some_and(|ch| ch.is_ascii_digit())
            || (name.starts_with("nvme") && !name.contains('p'));
        if whole {
            ticks = ticks.max(c[12].parse::<u64>().unwrap_or(0));
        }
    }
    let now = Instant::now();
    let out = prev.map(|(t0, i0)| {
        let ms = now.duration_since(i0).as_millis().max(1) as f64;
        (ticks.saturating_sub(t0) as f64 * 100.0 / ms).clamp(0.0, 100.0)
    });
    *prev = Some((ticks, now));
    out
}

#[cfg(windows)]
mod pdh {
    use windows::core::w;
    use windows::Win32::System::Performance::*;

    pub struct Query {
        q: isize,
        gpu: Option<isize>,
        disk_idle: Option<isize>,
    }
    // El handle de PDH se usa siempre bajo el Mutex del estado.
    unsafe impl Send for Query {}

    impl Query {
        pub fn open() -> Option<Self> {
            unsafe {
                let mut q = 0isize;
                if PdhOpenQueryW(None, 0, &mut q) != 0 {
                    return None;
                }
                let mut gpu = 0isize;
                let gpu = (PdhAddEnglishCounterW(q, w!("\\GPU Engine(*engtype_3D)\\Utilization Percentage"), 0, &mut gpu) == 0).then_some(gpu);
                let mut idle = 0isize;
                let disk_idle = (PdhAddEnglishCounterW(q, w!("\\PhysicalDisk(_Total)\\% Idle Time"), 0, &mut idle) == 0).then_some(idle);
                PdhCollectQueryData(q);
                Some(Query { q, gpu, disk_idle })
            }
        }

        pub fn sample(&mut self) -> (Option<f64>, Option<f64>) {
            unsafe {
                if PdhCollectQueryData(self.q) != 0 {
                    return (None, None);
                }
                let gpu = self.gpu.and_then(|c| sum_array(c)).map(|v| v.clamp(0.0, 100.0));
                let disk = self.disk_idle.and_then(|c| {
                    let mut v = PDH_FMT_COUNTERVALUE::default();
                    (PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE, None, &mut v) == 0 && v.CStatus == 0)
                        .then(|| (100.0 - v.Anonymous.doubleValue).clamp(0.0, 100.0))
                });
                (gpu, disk)
            }
        }
    }

    unsafe fn sum_array(c: isize) -> Option<f64> {
        let mut size = 0u32;
        let mut count = 0u32;
        let r = PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, None);
        if r != PDH_MORE_DATA || size == 0 {
            return None;
        }
        let item = std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        // u64 para que el búfer quede alineado a 8 (punteros y doubles).
        let mut buf = vec![0u64; (size as usize + item) / 8 + 1];
        let ptr = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        if PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, Some(ptr)) != 0 {
            return None;
        }
        let items = std::slice::from_raw_parts(ptr, count as usize);
        Some(items.iter().filter(|i| i.FmtValue.CStatus == 0).map(|i| i.FmtValue.Anonymous.doubleValue).sum())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn live_sample_has_cpu_and_ram() {
        let _ = super::collect_live();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let v = super::collect_live();
        println!("{v}");
        assert!(v["ram_total_mb"].as_f64().unwrap_or(0.0) > 0.0);
        assert!(v["disks"].as_array().is_some_and(|d| !d.is_empty()));
    }
}
