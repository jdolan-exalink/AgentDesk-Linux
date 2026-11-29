//! Señales preventivas (kind "preventive") que no salen de las muestras de
//! CPU/RAM: estado SMART de los discos, pantallazos azules / kernel panic,
//! apagados inesperados, errores de hardware (WHEA/MCE), errores de E/S de
//! disco y falta de memoria, todo de las últimas 24 h. Mismo formato en
//! Windows y Linux. El servidor lo pide cada 15 minutos.

use serde_json::{json, Value};

#[cfg(windows)]
pub fn collect_preventive() -> Value {
    let ps = r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'
function Short($m) { $t = ("$m" -replace '\s+', ' ').Trim(); if ($t.Length -gt 200) { $t.Substring(0,200) } else { $t } }
$since = (Get-Date).AddDays(-1)
$smart = @()
$smartOk = $false
$pred = @{}
foreach ($f in (Get-CimInstance -Namespace root\wmi -ClassName MSStorageDriver_FailurePredictStatus)) {
  $smartOk = $true
  $pred[($f.InstanceName -replace '_0$','')] = [bool]$f.PredictFailure
}
foreach ($d in (Get-PhysicalDisk)) {
  $smartOk = $true
  $rc = $d | Get-StorageReliabilityCounter
  $predict = $false
  foreach ($k in $pred.Keys) { if ($pred[$k] -and $d.SerialNumber -and $k -match [regex]::Escape(($d.SerialNumber).Trim())) { $predict = $true } }
  $smart += [ordered]@{
    disk = "Disco $($d.DeviceId)"; model = "$($d.FriendlyName)".Trim(); media = "$($d.MediaType)"
    health = "$($d.HealthStatus)"; operational = "$($d.OperationalStatus)"
    predict_failure = $predict
    temperature_c = if ($rc.Temperature) { [double]$rc.Temperature } else { $null }
    wear_pct = if ($rc.Wear -ne $null) { [double]$rc.Wear } else { $null }
    read_errors_uncorrected = if ($rc.ReadErrorsUncorrected -ne $null) { [double]$rc.ReadErrorsUncorrected } else { $null }
    write_errors_uncorrected = if ($rc.WriteErrorsUncorrected -ne $null) { [double]$rc.WriteErrorsUncorrected } else { $null }
  }
}
if ($smart.Count -eq 0) {
  foreach ($k in $pred.Keys) { $smart += [ordered]@{ disk = $k; model = ''; health = if ($pred[$k]) { 'Warning' } else { 'Healthy' }; predict_failure = $pred[$k] } }
}
function Ev($ids, $providers) {
  $flt = @{ LogName = 'System'; StartTime = $since }
  if ($ids) { $flt.Id = $ids }
  if ($providers) { $flt.ProviderName = $providers }
  @(Get-WinEvent -FilterHashtable $flt -MaxEvents 50)
}
function Pack($evs) {
  # Una función que devuelve una lista vacía da $null y @($null).Count es 1: filtrar nulos.
  $evs = @($evs | Where-Object { $_ -ne $null -and $_.Level -le 3 })
  $f = $evs | Select-Object -First 1
  [ordered]@{ count = $evs.Count; last = if ($f) { $f.TimeCreated.ToUniversalTime().ToString('o') } else { $null }; message = if ($f) { Short $f.Message } else { '' } }
}
$bsod = @(Get-WinEvent -FilterHashtable @{ LogName = 'System'; Id = 1001; ProviderName = 'Microsoft-Windows-WER-SystemErrorReporting'; StartTime = $since } -MaxEvents 20)
$bsod += @(Get-WinEvent -FilterHashtable @{ LogName = 'System'; Id = 1001; ProviderName = 'BugCheck'; StartTime = $since } -MaxEvents 20)
$crashes = @($bsod | Where-Object { $_ -ne $null } | Sort-Object TimeCreated -Descending | Select-Object -First 5 | ForEach-Object {
  $code = if ($_.Message -match '(0x[0-9a-fA-F]{8})') { $Matches[1] } else { '' }
  [ordered]@{ time = $_.TimeCreated.ToUniversalTime().ToString('o'); kind = 'bsod'; code = $code; message = Short $_.Message }
})
$shut = Ev @(41, 6008) @('Microsoft-Windows-Kernel-Power', 'EventLog')
$whea = Ev $null @('Microsoft-Windows-WHEA-Logger')
$disk = Ev @(7, 11, 51, 153, 55) @('disk', 'Ntfs', 'stornvme', 'storahci', 'Microsoft-Windows-Ntfs')
$oom = Ev @(2004) @('Microsoft-Windows-Resource-Exhaustion-Detector')
$os = Get-CimInstance Win32_OperatingSystem
$pending = (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired') -or (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending')
[ordered]@{
  kind = 'preventive'; os_family = 'windows'
  smart_available = $smartOk
  smart = @($smart)
  crashes = @($crashes)
  unexpected_shutdowns = (Pack $shut)
  hardware_errors = (Pack $whea)
  disk_errors = (Pack $disk)
  out_of_memory = (Pack $oom)
  pending_reboot = [bool]$pending
  uptime_days = [math]::Round(((Get-Date) - $os.LastBootUpTime).TotalDays, 1)
} | ConvertTo-Json -Depth 5 -Compress
"#;
    let res = crate::execute_shell_command("powershell", ps, 90);
    let v = if res.ok {
        serde_json::from_str::<Value>(res.stdout.trim()).unwrap_or_else(|_| json!({ "kind": "preventive", "error": "salida no válida" }))
    } else {
        json!({ "kind": "preventive", "error": res.stderr, "exit_code": res.exit_code })
    };
    crate::redact_json(v)
}

#[cfg(target_os = "linux")]
pub fn collect_preventive() -> Value {
    let sh = |c: &str| crate::execute_shell_command("sh", c, 30).stdout;
    // SMART con smartctl si está instalado.
    let mut smart = Vec::new();
    let has_smartctl = !sh("command -v smartctl 2>/dev/null").trim().is_empty();
    if has_smartctl {
        for line in sh("smartctl --scan 2>/dev/null").lines() {
            let Some(dev) = line.split_whitespace().next() else { continue };
            if !dev.starts_with("/dev/") || dev.contains('\'') {
                continue;
            }
            let out = sh(&format!("smartctl -H -A -i '{dev}' 2>/dev/null"));
            let lower = out.to_lowercase();
            let failed = lower.contains("failed!") || lower.contains("result: failed") || lower.contains("failing_now");
            let model = out
                .lines()
                .find(|l| l.starts_with("Device Model:") || l.starts_with("Model Number:"))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_default();
            let attr = |name: &str| -> Option<f64> {
                out.lines()
                    .find(|l| l.contains(name))
                    .and_then(|l| l.split_whitespace().nth(9).or_else(|| l.split(':').nth(1)))
                    .and_then(|v| v.trim().split_whitespace().next())
                    .and_then(|v| v.replace(',', "").parse::<f64>().ok())
            };
            let realloc = attr("Reallocated_Sector_Ct");
            let pending = attr("Current_Pending_Sector");
            let media_err = attr("Media and Data Integrity Errors");
            let temp = attr("Temperature_Celsius").or_else(|| attr("Temperature:"));
            let wear = attr("Percentage Used");
            let bad = realloc.unwrap_or(0.0) > 0.0 || pending.unwrap_or(0.0) > 0.0 || media_err.unwrap_or(0.0) > 0.0;
            smart.push(json!({
                "disk": dev, "model": model,
                "health": if failed { "Unhealthy" } else if bad { "Warning" } else { "Healthy" },
                "predict_failure": failed,
                "temperature_c": temp, "wear_pct": wear,
                "read_errors_uncorrected": media_err.or(pending),
                "reallocated_sectors": realloc,
            }));
        }
    }
    let pack = |pattern: &str| -> Value {
        let out = sh(&format!(
            "journalctl -k --since '24 hours ago' --no-pager -o short-iso 2>/dev/null | grep -iE '{pattern}' | tail -50"
        ));
        let lines: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
        let last = lines.last().copied().unwrap_or("");
        json!({
            "count": lines.len(),
            "last": last.split_whitespace().next(),
            "message": last.chars().take(200).collect::<String>(),
        })
    };
    // Kernel panic del arranque anterior (si fue en las últimas 24 h) o restos en pstore.
    let mut crashes = Vec::new();
    let prev = sh("journalctl -k -b -1 --since '24 hours ago' --no-pager -o short-iso 2>/dev/null | grep -iE 'kernel panic|oops:|BUG: unable|general protection fault' | tail -3");
    for l in prev.lines().filter(|l| !l.trim().is_empty()) {
        crashes.push(json!({ "time": l.split_whitespace().next(), "kind": "kernel_panic", "code": "", "message": l.chars().take(200).collect::<String>() }));
    }
    let pstore = sh("find /sys/fs/pstore /var/lib/systemd/pstore -type f -mmin -1440 2>/dev/null | head -3");
    if crashes.is_empty() && !pstore.trim().is_empty() {
        crashes.push(json!({ "time": null, "kind": "kernel_panic", "code": "", "message": format!("Registro de pánico en pstore: {}", pstore.lines().next().unwrap_or("")) }));
    }
    let uptime_days = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
        .map(|s| (s / 8640.0).round() / 10.0)
        .unwrap_or(0.0);
    json!({
        "kind": "preventive", "os_family": "linux",
        "smart_available": has_smartctl,
        "smart": smart,
        "crashes": crashes,
        "unexpected_shutdowns": json!({ "count": 0, "last": null, "message": "" }),
        "hardware_errors": pack("mce: \\[hardware error\\]|machine check|EDAC .*error|PCIe Bus Error"),
        "disk_errors": pack("I/O error|EXT4-fs error|XFS .*error|btrfs .*error|blk_update_request|medium error"),
        "out_of_memory": pack("out of memory: killed process|oom-kill"),
        "pending_reboot": std::path::Path::new("/var/run/reboot-required").exists(),
        "uptime_days": uptime_days,
    })
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn collect_preventive() -> Value {
    json!({ "kind": "preventive", "error": "no soportado en este sistema" })
}
