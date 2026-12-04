//! gpu-monitor: monitor CPU, memory, GPU, network, disk dan proses secara realtime.
//! Dashboard web bisa dibuka dari browser Android di jaringan yang sama.
//!
//! Endpoint:
//!   GET /           -> dashboard web
//!   GET /ws         -> WebSocket, push JSON setiap 1 detik
//!   GET /api/stats  -> snapshot JSON terbaru (untuk curl / script)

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
    enum_wrappers::device::{Clock, TemperatureSensor},
    Nvml,
};
use serde_json::{json, Value};
use sysinfo::{Disks, Networks, System, MINIMUM_CPU_UPDATE_INTERVAL};
use tokio::sync::broadcast::{self, error::RecvError};

const INDEX_HTML: &str = include_str!("../static/index.html");
const INTERVAL_MS: u64 = 1000;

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

    // Sampler berjalan di thread sendiri (sysinfo & NVML adalah API blocking).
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
            eprintln!("Gagal bind port {port}: {e}");
            return;
        }
    };

    println!("GPU/CPU/Memory monitor berjalan");
    println!("  Di PC ini      : http://localhost:{port}");
    match local_ip() {
        Some(ip) => println!("  Dari Android   : http://{ip}:{port}   (WiFi yang sama)"),
        None => println!("  Dari Android   : http://<IP-PC-kamu>:{port}"),
    }
    println!("Tekan Ctrl+C untuk berhenti.");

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

/// Cari IP LAN dengan "connect" UDP (tidak mengirim paket apa pun).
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

    // NVIDIA lewat NVML (nvml.dll ikut driver NVIDIA).
    let nvml = Nvml::init().ok();
    let nv_count = nvml
        .as_ref()
        .and_then(|n| n.device_count().ok())
        .unwrap_or(0);

    // GPU non-NVIDIA (AMD / Intel): fallback ke Windows performance counter.
    let fallback: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    if nv_count == 0 {
        spawn_gpu_fallback(fallback.clone());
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

        // Jaringan (byte per detik sejak refresh terakhir)
        let (mut rx, mut txb, mut rx_tot, mut tx_tot) = (0u64, 0u64, 0u64, 0u64);
        for (_name, data) in &nets {
            rx += data.received();
            txb += data.transmitted();
            rx_tot += data.total_received();
            tx_tot += data.total_transmitted();
        }

        // Disk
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

        // Proses teratas berdasarkan CPU (nilai sysinfo per-core, jadi dibagi jumlah core)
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
            if let Some(v) = fallback.lock().unwrap().clone() {
                gpus.push(v);
            }
        }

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
            "procs": procs,
        });

        let text = snapshot.to_string();
        *latest.write().unwrap() = text.clone();
        let _ = tx.send(text); // error = belum ada klien, abaikan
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

// ------------------------------------------------ Fallback GPU (AMD / Intel)

#[cfg(windows)]
const PS_SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$vc = Get-CimInstance Win32_VideoController | Select-Object -First 1
$s = (Get-Counter '\GPU Engine(*)\Utilization Percentage').CounterSamples
$util = 0
if ($s) {
  $util = ($s | Group-Object { $_.InstanceName -replace '^.*engtype_','' } |
    ForEach-Object { ($_.Group | Measure-Object CookedValue -Sum).Sum } |
    Measure-Object -Maximum).Maximum
}
$m = (Get-Counter '\GPU Adapter Memory(*)\Dedicated Usage').CounterSamples
$mem = 0
if ($m) { $mem = ($m | Measure-Object CookedValue -Sum).Sum }
[pscustomobject]@{
  name = $vc.Name
  util = [math]::Min(100, [math]::Round($util, 1))
  mem_used = [int64]$mem
  mem_total = [int64]$vc.AdapterRAM
} | ConvertTo-Json -Compress
"#;

#[cfg(windows)]
fn spawn_gpu_fallback(out: Arc<Mutex<Option<Value>>>) {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    std::thread::spawn(move || loop {
        let result = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", PS_SCRIPT])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        if let Ok(o) = result {
            if let Ok(v) = serde_json::from_slice::<Value>(&o.stdout) {
                let name = v["name"].as_str().unwrap_or("GPU").to_string();
                let total = v["mem_total"].as_u64().filter(|t| *t > 0);
                *out.lock().unwrap() = Some(json!({
                    "name": name,
                    "util": v["util"],
                    "mem_used": v["mem_used"],
                    "mem_total": total,
                    "source": "Windows counter",
                }));
            }
        }
        std::thread::sleep(Duration::from_millis(1000));
    });
}

#[cfg(not(windows))]
fn spawn_gpu_fallback(_out: Arc<Mutex<Option<Value>>>) {}
