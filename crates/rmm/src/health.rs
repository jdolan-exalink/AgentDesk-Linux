//! Diagnóstico de salud para la IA y los medidores del cliente (kind "health"):
//! CPU, RAM, discos, red (bytes/s medidos en 1 s), las 10 apps y los 10
//! servicios que más consumen, eventos críticos/errores de las últimas 24 h y
//! servicios automáticos caídos. Mismo formato en Windows y Linux.

use serde_json::{json, Value};

#[cfg(windows)]
pub fn collect_health() -> Value {
    let ps = r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'
$os = Get-CimInstance Win32_OperatingSystem
$cores = (Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors
if (-not $cores) { $cores = 1 }
$p1 = @{}; foreach ($p in Get-Process) { $p1[$p.Id] = $p.CPU }
$n1 = Get-CimInstance Win32_PerfRawData_Tcpip_NetworkInterface | Select-Object Name, BytesReceivedPersec, BytesSentPersec
$t1 = Get-Date
Start-Sleep -Milliseconds 1000
$t2 = Get-Date
$secs = ($t2 - $t1).TotalSeconds
$n2 = Get-CimInstance Win32_PerfRawData_Tcpip_NetworkInterface | Select-Object Name, BytesReceivedPersec, BytesSentPersec
$cpuLoad = (Get-CimInstance Win32_Processor | Measure-Object -Property LoadPercentage -Average).Average
$procs = foreach ($p in Get-Process) {
  $c0 = $p1[$p.Id]
  $d = if ($c0 -ne $null -and $p.CPU -ne $null) { $p.CPU - $c0 } else { 0 }
  [pscustomobject]@{ pid = $p.Id; name = $p.ProcessName; cpu = [math]::Round($d * 100 / $cores / $secs, 1); ram = [math]::Round($p.WorkingSet64 / 1MB, 1) }
}
$apps = $procs | Where-Object { $_.name -ne 'Idle' } | Group-Object name | ForEach-Object {
  [pscustomobject]@{ name = $_.Name; count = $_.Count;
    cpu_pct = [math]::Round(($_.Group | Measure-Object cpu -Sum).Sum, 1);
    ram_mb = [math]::Round(($_.Group | Measure-Object ram -Sum).Sum, 1) }
} | Sort-Object { $_.cpu_pct * 20 + $_.ram_mb / 50 } -Descending | Select-Object -First 10
$pm = @{}; foreach ($p in $procs) { $pm[[int]$p.pid] = $p }
$svcAll = Get-CimInstance Win32_Service
$shared = $svcAll | Where-Object { $_.ProcessId -gt 0 } | Group-Object ProcessId | Where-Object { $_.Count -gt 1 } | ForEach-Object { [int]$_.Name }
$svcs = $svcAll | Where-Object { $_.State -eq 'Running' -and $_.ProcessId -gt 0 } | ForEach-Object {
  $p = $pm[[int]$_.ProcessId]
  [pscustomobject]@{ name = $_.Name; display = $_.DisplayName; pid = $_.ProcessId;
    cpu_pct = if ($p) { $p.cpu } else { 0 }; ram_mb = if ($p) { $p.ram } else { 0 };
    shared = ($shared -contains [int]$_.ProcessId) }
} | Sort-Object { $_.cpu_pct * 20 + $_.ram_mb / 50 } -Descending | Select-Object -First 10
$stopped = $svcAll | Where-Object { $_.StartMode -eq 'Auto' -and $_.State -ne 'Running' -and $_.Name -notmatch 'sppsvc|gupdate|edgeupdate|MapsBroker|RemoteRegistry|TrustedInstaller|tiledatamodelsvc|WbioSrvc|clr_optimization|sppsvc' } |
  Select-Object -First 10 | ForEach-Object { [ordered]@{ name = $_.Name; display = $_.DisplayName; exit_code = $_.ExitCode } }
$net = foreach ($b in $n2) {
  $a = $n1 | Where-Object { $_.Name -eq $b.Name } | Select-Object -First 1
  if ($a) { [ordered]@{ name = $b.Name; rx_bps = [math]::Round(($b.BytesReceivedPersec - $a.BytesReceivedPersec) / $secs); tx_bps = [math]::Round(($b.BytesSentPersec - $a.BytesSentPersec) / $secs) } }
}
$disks = Get-CimInstance Win32_LogicalDisk -Filter "DriveType=3" | ForEach-Object {
  [ordered]@{ mount = $_.DeviceID; total_gb = [math]::Round($_.Size / 1GB, 1); free_gb = [math]::Round($_.FreeSpace / 1GB, 1);
    used_pct = if ($_.Size) { [math]::Round(100 - $_.FreeSpace / $_.Size * 100, 1) } else { 0 } }
}
function Short($m) { $t = ($m -replace '\s+', ' ').Trim(); if ($t.Length -gt 220) { $t.Substring(0,220) } else { $t } }
$ev = Get-WinEvent -FilterHashtable @{ LogName = 'System','Application'; Level = 1,2; StartTime = (Get-Date).AddDays(-1) } -MaxEvents 300
$evTop = $ev | Group-Object { "$($_.ProviderName)|$($_.Id)" } | Sort-Object Count -Descending | Select-Object -First 8 | ForEach-Object {
  $f = $_.Group | Select-Object -First 1
  [ordered]@{ source = $f.ProviderName; id = $f.Id; level = $f.LevelDisplayName; count = $_.Count; last = $f.TimeCreated.ToString('s'); message = (Short $f.Message) }
}
$totalMb = [math]::Round($os.TotalVisibleMemorySize / 1024)
$freeMb = [math]::Round($os.FreePhysicalMemory / 1024)
[ordered]@{
  kind = 'health'; os_family = 'windows'; os = "$($os.Caption) $($os.Version)"; hostname = $env:COMPUTERNAME
  uptime_hours = [math]::Round(((Get-Date) - $os.LastBootUpTime).TotalHours, 1)
  cpu = [ordered]@{ used_pct = [math]::Round($cpuLoad, 1); cores = $cores }
  ram = [ordered]@{ total_mb = $totalMb; used_mb = $totalMb - $freeMb; used_pct = if ($totalMb) { [math]::Round(($totalMb - $freeMb) / $totalMb * 100, 1) } else { 0 } }
  disks = @($disks)
  network = @($net | Sort-Object { $_.rx_bps + $_.tx_bps } -Descending | Select-Object -First 4)
  top_apps = @($apps)
  top_services = @($svcs)
  stopped_auto_services = @($stopped)
  events_24h = [ordered]@{ errors = @($ev).Count; top = @($evTop) }
} | ConvertTo-Json -Depth 5 -Compress
"#;
    let res = crate::execute_shell_command("powershell", ps, 60);
    let v = if res.ok {
        serde_json::from_str::<Value>(res.stdout.trim()).unwrap_or_else(|_| json!({ "kind": "health", "raw": res.stdout.trim() }))
    } else {
        json!({ "kind": "health", "error": res.stderr, "exit_code": res.exit_code })
    };
    crate::redact_json(v)
}

#[cfg(not(windows))]
pub fn collect_health() -> Value {
    #[cfg(target_os = "linux")]
    {
        crate::redact_json(linux::collect())
    }
    #[cfg(not(target_os = "linux"))]
    {
        json!({ "kind": "health", "os_family": std::env::consts::OS, "error": "diagnóstico no disponible en este sistema" })
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    fn sh(c: &str) -> String {
        crate::execute_shell_command("sh", c, 20).stdout
    }

    fn cpu_times() -> (u64, u64) {
        let s = std::fs::read_to_string("/proc/stat").unwrap_or_default();
        let l = s.lines().next().unwrap_or_default();
        let v: Vec<u64> = l.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
        let idle = v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0);
        (v.iter().sum(), idle)
    }

    fn proc_ticks() -> HashMap<u32, (String, u64, u64)> {
        let mut m = HashMap::new();
        let Ok(rd) = std::fs::read_dir("/proc") else { return m };
        for e in rd.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
            let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else { continue };
            let (Some(l), Some(r)) = (stat.find('('), stat.rfind(')')) else { continue };
            let name = stat[l + 1..r].to_string();
            let rest: Vec<&str> = stat[r + 2..].split_whitespace().collect();
            let ut: u64 = rest.get(11).and_then(|x| x.parse().ok()).unwrap_or(0);
            let st: u64 = rest.get(12).and_then(|x| x.parse().ok()).unwrap_or(0);
            let rss_pages: u64 = rest.get(21).and_then(|x| x.parse().ok()).unwrap_or(0);
            m.insert(pid, (name, ut + st, rss_pages * 4096));
        }
        m
    }

    fn net() -> HashMap<String, (u64, u64)> {
        let s = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
        s.lines()
            .skip(2)
            .filter_map(|l| {
                let (name, rest) = l.split_once(':')?;
                let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                Some((name.trim().to_string(), (*v.first()?, *v.get(8)?)))
            })
            .filter(|(n, _)| n != "lo" && !n.starts_with("veth") && !n.starts_with("docker") && !n.starts_with("br-"))
            .collect()
    }

    fn svc_usage() -> HashMap<String, (u64, u64)> {
        let out = sh("systemctl show $(systemctl list-units --type=service --state=running --no-legend --plain 2>/dev/null | awk '{print $1}') -p Id -p MemoryCurrent -p CPUUsageNSec 2>/dev/null");
        let mut m = HashMap::new();
        for block in out.split("\n\n") {
            let mut id = String::new();
            let (mut mem, mut cpu) = (0u64, 0u64);
            for l in block.lines() {
                if let Some(v) = l.strip_prefix("Id=") {
                    id = v.to_string();
                } else if let Some(v) = l.strip_prefix("MemoryCurrent=") {
                    mem = v.parse().unwrap_or(0);
                } else if let Some(v) = l.strip_prefix("CPUUsageNSec=") {
                    cpu = v.parse().unwrap_or(0);
                }
            }
            if !id.is_empty() {
                m.insert(id, (cpu, mem));
            }
        }
        m
    }

    pub fn collect() -> Value {
        let cores = std::fs::read_to_string("/proc/cpuinfo")
            .map(|c| c.lines().filter(|l| l.starts_with("processor")).count().max(1))
            .unwrap_or(1) as f64;
        let (c0, i0) = cpu_times();
        let p0 = proc_ticks();
        let n0 = net();
        let s0 = svc_usage();
        let t0 = Instant::now();
        std::thread::sleep(Duration::from_millis(1000));
        let secs = t0.elapsed().as_secs_f64();
        let (c1, i1) = cpu_times();
        let p1 = proc_ticks();
        let n1 = net();
        let s1 = svc_usage();
        let tot = (c1.saturating_sub(c0)) as f64;
        let cpu_pct = if tot > 0. { (1. - (i1.saturating_sub(i0)) as f64 / tot) * 100. } else { 0. };
        let hz = 100.0;
        // Apps: agrupar procesos por nombre.
        let mut apps: HashMap<String, (f64, f64, u32)> = HashMap::new();
        for (pid, (name, t1, rss)) in &p1 {
            let d = p0.get(pid).map(|x| t1.saturating_sub(x.1)).unwrap_or(0) as f64;
            let e = apps.entry(name.clone()).or_insert((0., 0., 0));
            e.0 += d / hz / secs / cores * 100.;
            e.1 += *rss as f64 / 1_048_576.;
            e.2 += 1;
        }
        let mut apps: Vec<_> = apps.into_iter().collect();
        apps.sort_by(|a, b| (b.1 .0 * 20. + b.1 .1 / 50.).total_cmp(&(a.1 .0 * 20. + a.1 .1 / 50.)));
        let top_apps: Vec<Value> = apps
            .into_iter()
            .take(10)
            .map(|(n, (c, r, k))| json!({ "name": n, "count": k, "cpu_pct": (c * 10.).round() / 10., "ram_mb": (r * 10.).round() / 10. }))
            .collect();
        let mut svcs: Vec<(String, f64, f64)> = s1
            .iter()
            .map(|(id, (cpu1, mem))| {
                let d = s0.get(id).map(|x| cpu1.saturating_sub(x.0)).unwrap_or(0) as f64;
                (id.trim_end_matches(".service").to_string(), d / 1e9 / secs / cores * 100., *mem as f64 / 1_048_576.)
            })
            .collect();
        svcs.sort_by(|a, b| (b.1 * 20. + b.2 / 50.).total_cmp(&(a.1 * 20. + a.2 / 50.)));
        let top_services: Vec<Value> = svcs
            .into_iter()
            .take(10)
            .map(|(n, c, m)| json!({ "name": n, "display": n, "cpu_pct": (c * 10.).round() / 10., "ram_mb": (m * 10.).round() / 10. }))
            .collect();
        let mut network: Vec<Value> = n1
            .iter()
            .map(|(n, (rx, tx))| {
                let (r0, t0) = n0.get(n).copied().unwrap_or((*rx, *tx));
                json!({ "name": n, "rx_bps": (rx.saturating_sub(r0) as f64 / secs).round(), "tx_bps": (tx.saturating_sub(t0) as f64 / secs).round() })
            })
            .collect();
        network.sort_by(|a, b| {
            let s = |v: &Value| v["rx_bps"].as_f64().unwrap_or(0.) + v["tx_bps"].as_f64().unwrap_or(0.);
            s(b).total_cmp(&s(a))
        });
        network.truncate(4);
        let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let kb = |k: &str| {
            meminfo
                .lines()
                .find(|l| l.starts_with(k) && l[k.len()..].starts_with(':'))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.)
        };
        let (total, avail) = (kb("MemTotal") / 1024., kb("MemAvailable") / 1024.);
        let disks: Vec<Value> = sh("df -BM -P -x tmpfs -x devtmpfs -x squashfs -x overlay 2>/dev/null | tail -n +2")
            .lines()
            .filter_map(|l| {
                let c: Vec<&str> = l.split_whitespace().collect();
                if c.len() < 6 {
                    return None;
                }
                let t = c[1].trim_end_matches('M').parse::<f64>().ok()? / 1024.;
                let f = c[3].trim_end_matches('M').parse::<f64>().ok()? / 1024.;
                Some(json!({ "mount": c[5], "total_gb": (t * 10.).round() / 10., "free_gb": (f * 10.).round() / 10.,
                    "used_pct": c[4].trim_end_matches('%').parse::<f64>().unwrap_or(0.) }))
            })
            .collect();
        let errs = sh("journalctl -p err --since '24 hours ago' -o short-iso --no-pager 2>/dev/null | grep -v '^-- ' | tail -n 400");
        let err_lines: Vec<&str> = errs.lines().collect();
        let mut groups: HashMap<String, (u32, String)> = HashMap::new();
        for l in &err_lines {
            let parts: Vec<&str> = l.splitn(4, ' ').collect();
            let src = parts.get(2).map(|s| s.split('[').next().unwrap_or(s).trim_end_matches(':').to_string()).unwrap_or_default();
            let e = groups.entry(src).or_insert((0, String::new()));
            e.0 += 1;
            e.1 = l.chars().take(220).collect();
        }
        let mut top: Vec<_> = groups.into_iter().collect();
        top.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
        let top: Vec<Value> = top
            .into_iter()
            .take(8)
            .map(|(s, (n, last))| json!({ "source": s, "count": n, "level": "Error", "message": last }))
            .collect();
        let failed: Vec<Value> = sh("systemctl --failed --no-legend --plain --no-pager 2>/dev/null")
            .lines()
            .filter_map(|l| l.split_whitespace().next().map(|n| json!({ "name": n, "display": n })))
            .take(10)
            .collect();
        let uptime_h = std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
            .map(|s| (s / 360.).round() / 10.)
            .unwrap_or(0.);
        json!({
            "kind": "health",
            "os_family": "linux",
            "os": sh(". /etc/os-release 2>/dev/null && echo \"$PRETTY_NAME\"").trim(),
            "hostname": hostname::get().ok().and_then(|s| s.into_string().ok()).unwrap_or_default(),
            "uptime_hours": uptime_h,
            "cpu": { "used_pct": (cpu_pct * 10.).round() / 10., "cores": cores, "load_avg": std::fs::read_to_string("/proc/loadavg").unwrap_or_default().split_whitespace().take(3).collect::<Vec<_>>().join(" ") },
            "ram": { "total_mb": total.round(), "used_mb": (total - avail).round(), "used_pct": if total > 0. { ((total - avail) / total * 1000.).round() / 10. } else { 0. } },
            "disks": disks,
            "network": network,
            "top_apps": top_apps,
            "top_services": top_services,
            "stopped_auto_services": failed,
            "events_24h": { "errors": err_lines.len(), "top": top },
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore]
    fn health_runs() {
        let v = super::collect_health();
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
        assert_eq!(v["kind"], "health");
        assert!(v.get("cpu").is_some(), "{v}");
    }
}
