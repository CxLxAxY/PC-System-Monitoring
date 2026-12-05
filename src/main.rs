//! gpu-monitor: realtime CPU, memory, GPU, disk, network and process monitor.
//! The web dashboard can be opened from an Android browser on the same network.
//!
//! Endpoints:
//!   GET /           -> web dashboard
//!   GET /ws         -> WebSocket, pushes a JSON snapshot every second
//!   GET /api/stats  -> latest JSON snapshot (for curl / scripts)

use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::header,
    response::{Html, IntoResponse},
    routing::get,
    Router,
};
use nvml_wrapper::{
    enum_wrappers::device::{Clock, TemperatureSensor, TemperatureThreshold},
    Nvml,
};
use serde_json::{json, Value};
use sysinfo::{Disks, Networks, System, MINIMUM_CPU_UPDATE_INTERVAL};
use tokio::sync::broadcast::{self, error::RecvError};

const INDEX_HTML: &str = include_str!("../static/index.html");
const INTERVAL_MS: u64 = 1000;

/// Latest JSON value produced by a background helper thread.
type Slot = Arc<Mutex<Option<Value>>>;

#[derive(Clone)]
struct AppState {
    tx: broadcast::Sender<String>,
    latest: Arc<RwLock<String>>,
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);

    let (tx, _rx) = broadcast::channel::<String>(16);
    let latest = Arc::new(RwLock::new(String::from("{}")));

    // The sampler runs on its own thread (sysinfo and NVML are blocking APIs).
    {
        let tx = tx.clone();
        let latest = latest.clone();
        std::thread::spawn(move || sampler_loop(tx, latest));
    }

    let state = AppState { tx, latest };
    let app = Router::new()
        .route("/", get(index))
        .route("/ws", get(ws_handler))
        .route("/api/stats", get(api_stats))
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to bind port {port}: {e}");
            return;
        }
    };

    println!("GPU/CPU/Memory monitor is running");
    println!("  On this PC      : http://localhost:{port}");
    match local_ip() {
        Some(ip) => println!("  From Android    : http://{ip}:{port}   (same WiFi network)"),
        None => println!("  From Android    : http://<your-PC-IP>:{port}"),
    }
    println!("Press Ctrl+C to stop.");

    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("Server error: {e}");
    }
}

// ---------------------------------------------------------------- HTTP / WS

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn api_stats(State(st): State<AppState>) -> impl IntoResponse {
    let body = st.latest.read().unwrap().clone();
    ([(header::CONTENT_TYPE, "application/json")], body)
}

async fn ws_handler(ws: WebSocketUpgrade, State(st): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| client_loop(socket, st))
}

async fn client_loop(mut socket: WebSocket, st: AppState) {
    let mut rx = st.tx.subscribe();

    let first = st.latest.read().unwrap().clone();
    if socket.send(Message::Text(first)).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Ok(text) => {
                    if socket.send(Message::Text(text)).await.is_err() {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            },
            incoming = socket.recv() => match incoming {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                _ => {}
            },
        }
    }
}

/// Find the LAN IP by "connecting" a UDP socket (no packet is actually sent).
fn local_ip() -> Option<std::net::IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip())
}

// ------------------------------------------------------------------ Sampler

fn sampler_loop(tx: broadcast::Sender<String>, latest: Arc<RwLock<String>>) {
    let mut sys = System::new_all();
    let mut disks = Disks::new_with_refreshed_list();
    let mut nets = Networks::new_with_refreshed_list();

    // NVIDIA GPUs through NVML (nvml.dll ships with the NVIDIA driver).
    let nvml = Nvml::init().ok();
    let nv_count = nvml
        .as_ref()
        .and_then(|n| n.device_count().ok())
        .unwrap_or(0);

    // Disk performance (active time, response time, read/write speed) comes from
    // Windows performance counters, streamed by one long-running PowerShell process.
    let disk_perf: Slot = Arc::new(Mutex::new(None));
    spawn_ps_stream([PS_PRELUDE, PS_DISK].join("\n"), disk_perf.clone());

    // Non-NVIDIA GPUs (AMD / Intel): fall back to Windows performance counters.
    let gpu_raw: Slot = Arc::new(Mutex::new(None));
    if nv_count == 0 {
        spawn_ps_stream([PS_PRELUDE, PS_GPU].join("\n"), gpu_raw.clone());
    }

    let host = json!({
        "name": System::host_name().unwrap_or_default(),
        "os": System::long_os_version().unwrap_or_default(),
    });

    std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
    sys.refresh_all();
    let mut last = Instant::now();

    loop {
        std::thread::sleep(Duration::from_millis(INTERVAL_MS));
        let dt = last.elapsed().as_secs_f64().max(0.001);
        last = Instant::now();

        sys.refresh_all();
        nets.refresh();
        disks.refresh();

        let ncpu = sys.cpus().len().max(1) as f32;

        // CPU
        let cores: Vec<Value> = sys
            .cpus()
            .iter()
            .map(|c| json!({ "usage": c.cpu_usage(), "freq": c.frequency() }))
            .collect();
        let brand = sys
            .cpus()
            .first()
            .map(|c| c.brand().to_string())
            .unwrap_or_default();

        // Network (bytes since the previous refresh, converted to bytes per second)
        let (mut rx, mut txb, mut rx_tot, mut tx_tot) = (0u64, 0u64, 0u64, 0u64);
        for (_name, data) in &nets {
            rx += data.received();
            txb += data.transmitted();
            rx_tot += data.total_received();
            tx_tot += data.total_transmitted();
        }

        // Storage capacity per volume
        let disk_list: Vec<Value> = disks
            .list()
            .iter()
            .filter(|d| d.total_space() > 0)
            .map(|d| {
                json!({
                    "mount": d.mount_point().to_string_lossy(),
                    "name": d.name().to_string_lossy(),
                    "fs": d.file_system().to_string_lossy(),
                    "total": d.total_space(),
                    "available": d.available_space(),
                })
            })
            .collect();

        // Top processes by CPU (sysinfo reports per-core usage, so divide by the thread count)
        let mut procs: Vec<(u32, String, f32, u64)> = sys
            .processes()
            .iter()
            .filter(|(pid, _)| pid.as_u32() != 0)
            .map(|(pid, p)| {
                (
                    pid.as_u32(),
                    p.name().to_string_lossy().to_string(),
                    p.cpu_usage() / ncpu,
                    p.memory(),
                )
            })
            .collect();
        procs.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
        let procs: Vec<Value> = procs
            .into_iter()
            .take(8)
            .map(|(pid, name, cpu, mem)| json!({ "pid": pid, "name": name, "cpu": cpu, "mem": mem }))
            .collect();

        // GPU
        let mut gpus: Vec<Value> = nvml.as_ref().map(read_nvml).unwrap_or_default();
        if gpus.is_empty() {
            if let Some(v) = gpu_raw.lock().unwrap().clone() {
                gpus.push(json!({
                    "name": v["name"].as_str().unwrap_or("GPU"),
                    "util": v["util"],
                    "mem_used": v["mem_used"],
                    // Win32_VideoController.AdapterRAM is capped at 4 GB and is 0 when unknown.
                    "mem_total": v["mem_total"].as_u64().filter(|t| *t > 0),
                    "temp": Value::Null,
                    "source": "Windows counters",
                }));
            }
        }

        let disk_perf_now = disk_perf
            .lock()
            .unwrap()
            .clone()
            .filter(|v| v.is_array())
            .unwrap_or_else(|| json!([]));

        let snapshot = json!({
            "ts": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            "host": {
                "name": host["name"],
                "os": host["os"],
                "uptime": System::uptime(),
                "cpu_brand": brand,
                "threads": sys.cpus().len(),
                "physical_cores": sys.physical_core_count(),
            },
            "cpu": { "total": sys.global_cpu_usage(), "cores": cores },
            "mem": {
                "total": sys.total_memory(),
                "used": sys.used_memory(),
                "available": sys.available_memory(),
                "swap_total": sys.total_swap(),
                "swap_used": sys.used_swap(),
            },
            "gpus": gpus,
            "net": {
                "rx_rate": rx as f64 / dt,
                "tx_rate": txb as f64 / dt,
                "rx_total": rx_tot,
                "tx_total": tx_tot,
            },
            "disks": disk_list,
            "disk_perf": disk_perf_now,
            "procs": procs,
        });

        let text = snapshot.to_string();
        *latest.write().unwrap() = text.clone();
        let _ = tx.send(text); // an error only means no client is connected; ignore it
    }
}

fn read_nvml(nvml: &Nvml) -> Vec<Value> {
    let n = nvml.device_count().unwrap_or(0);
    (0..n)
        .filter_map(|i| {
            let d = nvml.device_by_index(i).ok()?;
            let util = d.utilization_rates().ok();
            let mem = d.memory_info().ok();
            Some(json!({
                "name": d.name().unwrap_or_else(|_| format!("NVIDIA GPU {i}")),
                "util": util.as_ref().map(|u| u.gpu),
                "mem_util": util.as_ref().map(|u| u.memory),
                "mem_used": mem.as_ref().map(|m| m.used),
                "mem_total": mem.as_ref().map(|m| m.total),
                "temp": d.temperature(TemperatureSensor::Gpu).ok(),
                "temp_slowdown": d.temperature_threshold(TemperatureThreshold::Slowdown).ok(),
                "fan": d.fan_speed(0).ok(),
                "power": d.power_usage().ok().map(|p| p as f64 / 1000.0),
                "power_limit": d.enforced_power_limit().ok().map(|p| p as f64 / 1000.0),
                "clock_gfx": d.clock_info(Clock::Graphics).ok(),
                "clock_mem": d.clock_info(Clock::Memory).ok(),
                "source": "NVML",
            }))
        })
        .collect()
}

// ------------------------------------- Windows performance counters (PowerShell)
//
// Each script loops forever, takes one counter sample per iteration (about one
// second) and prints one JSON line. Rust reads the lines and keeps the latest one.
// Counter names are translated from English to the Windows display language
// through the Perflib registry tables, so this also works on non-English Windows.

const PS_PRELUDE: &str = r##"
$ErrorActionPreference = 'SilentlyContinue'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
$script:idx = @{}
$script:loc = @{}
function Load-Names {
  try {
    $k = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Perflib'
    $en = (Get-ItemProperty -Path "$k\009" -Name Counter).Counter
    $lo = (Get-ItemProperty -Path "$k\CurrentLanguage" -Name Counter).Counter
    for ($i = 0; $i -lt $en.Length - 1; $i += 2) { $script:idx[$en[$i+1].ToLower()] = $en[$i] }
    for ($i = 0; $i -lt $lo.Length - 1; $i += 2) { $script:loc[$lo[$i]] = $lo[$i+1] }
  } catch { }
}
function L([string]$name) {
  $i = $script:idx[$name.ToLower()]
  if ($i -and $script:loc[$i]) { return $script:loc[$i] }
  return $name
}
function P([string]$cat, [string]$ctr) { '\' + (L $cat) + '(*)\' + (L $ctr) }
Load-Names
"##;

const PS_DISK: &str = r##"
$nIdle  = (L '% Idle Time').ToLower()
$nResp  = (L 'Avg. Disk sec/Transfer').ToLower()
$nRead  = (L 'Disk Read Bytes/sec').ToLower()
$nWrite = (L 'Disk Write Bytes/sec').ToLower()
$paths = @(
  (P 'PhysicalDisk' '% Idle Time'),
  (P 'PhysicalDisk' 'Avg. Disk sec/Transfer'),
  (P 'PhysicalDisk' 'Disk Read Bytes/sec'),
  (P 'PhysicalDisk' 'Disk Write Bytes/sec')
)
while ($true) {
  $res = @()
  try {
    $r = Get-Counter -Counter $paths -ErrorAction Stop
    $res = @($r.CounterSamples | Where-Object { $_.InstanceName -ne '_total' } | Group-Object InstanceName | ForEach-Object {
      $o = @{ idle = 100.0; resp = 0.0; read = 0.0; write = 0.0 }
      foreach ($s in $_.Group) {
        $p = $s.Path.ToLower()
        if     ($p.EndsWith('\' + $nIdle))  { $o.idle  = $s.CookedValue }
        elseif ($p.EndsWith('\' + $nResp))  { $o.resp  = $s.CookedValue }
        elseif ($p.EndsWith('\' + $nRead))  { $o.read  = $s.CookedValue }
        elseif ($p.EndsWith('\' + $nWrite)) { $o.write = $s.CookedValue }
      }
      [pscustomobject]@{
        name    = $_.Name
        active  = [math]::Round([math]::Min(100, [math]::Max(0, 100 - $o.idle)), 1)
        resp_ms = [math]::Round($o.resp * 1000, 2)
        read    = [int64]$o.read
        write   = [int64]$o.write
      }
    })
  } catch { Start-Sleep -Seconds 1 }
  [Console]::Out.WriteLine((ConvertTo-Json -InputObject @($res) -Compress))
  [Console]::Out.Flush()
}
"##;

const PS_GPU: &str = r##"
$vc = Get-CimInstance Win32_VideoController | Sort-Object AdapterRAM -Descending | Select-Object -First 1
$nUtil = (L 'Utilization Percentage').ToLower()
$nMem  = (L 'Dedicated Usage').ToLower()
$paths = @(
  (P 'GPU Engine' 'Utilization Percentage'),
  (P 'GPU Adapter Memory' 'Dedicated Usage')
)
while ($true) {
  $util = 0.0
  $mem = 0.0
  try {
    $r = Get-Counter -Counter $paths -ErrorAction Stop
    $by = @{}
    foreach ($s in $r.CounterSamples) {
      $p = $s.Path.ToLower()
      if ($p.EndsWith('\' + $nUtil)) {
        $k = $s.InstanceName -replace '^.*engtype_', ''
        $by[$k] = [double]$by[$k] + $s.CookedValue
      } elseif ($p.EndsWith('\' + $nMem)) {
        $mem += $s.CookedValue
      }
    }
    if ($by.Count -gt 0) { $util = ($by.Values | Measure-Object -Maximum).Maximum }
  } catch { Start-Sleep -Seconds 1 }
  $o = [pscustomobject]@{
    name      = $vc.Name
    util      = [math]::Round([math]::Min(100, $util), 1)
    mem_used  = [int64]$mem
    mem_total = [int64]$vc.AdapterRAM
  }
  [Console]::Out.WriteLine(($o | ConvertTo-Json -Compress))
  [Console]::Out.Flush()
}
"##;

/// Base64 (needed for PowerShell's -EncodedCommand, which avoids all quoting problems).
fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn encode_powershell(script: &str) -> String {
    let utf16le: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64(&utf16le)
}

/// Runs a PowerShell script that prints one JSON document per line and keeps the
/// newest parsed line in `out`. The process is restarted if it ever exits.
#[cfg(windows)]
fn spawn_ps_stream(script: String, out: Slot) {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    std::thread::spawn(move || {
        let encoded = encode_powershell(&script);
        loop {
            let child = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();

            if let Ok(mut child) = child {
                if let Some(stdout) = child.stdout.take() {
                    let mut reader = BufReader::new(stdout);
                    let mut buf = Vec::new();
                    loop {
                        buf.clear();
                        match reader.read_until(b'\n', &mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let line = String::from_utf8_lossy(&buf);
                                let line = line.trim_start_matches('\u{feff}').trim();
                                if line.is_empty() {
                                    continue;
                                }
                                if let Ok(v) = serde_json::from_str::<Value>(line) {
                                    *out.lock().unwrap() = Some(v);
                                }
                            }
                        }
                    }
                }
                let _ = child.wait();
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    });
}

/// Windows performance counters do not exist elsewhere; this project targets Windows.
#[cfg(not(windows))]
fn spawn_ps_stream(_script: String, _out: Slot) {}
