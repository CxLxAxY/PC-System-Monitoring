//! PC System Monitoring: realtime CPU, memory, GPU, disk, network and process monitor.
//! The web dashboard can be opened from an Android browser on the same network.
//!
//! Endpoints:
//!   GET  /              -> web dashboard
//!   GET  /ws            -> WebSocket, pushes a JSON snapshot every second
//!   GET  /api/stats     -> latest JSON snapshot (for curl / scripts)
//!   POST /api/shutdown  -> quit (this PC only; used by `--stop` and by a newer instance)
//!
//! Lifetime: closing the console window or pressing Ctrl+C ends the program, and starting
//! a new instance replaces an older one. The program starts no helper processes.

use std::io::{Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse},
    routing::{get, post},
    Router,
};
use nvml_wrapper::{
    enum_wrappers::device::{Clock, TemperatureSensor, TemperatureThreshold},
    Nvml,
};
use serde_json::{json, Value};
use sysinfo::{Disks, Networks, System, MINIMUM_CPU_UPDATE_INTERVAL};
use tokio::sync::broadcast::{self, error::RecvError};

const APP_NAME: &str = "PC System Monitoring";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const BIN_NAME: &str = env!("CARGO_PKG_NAME");

const INDEX_HTML: &str = include_str!("../static/index.html");
const INTERVAL_MS: u64 = 1000;

/// Latest JSON value produced by a background thread.
type Slot = Arc<Mutex<Option<Value>>>;

/// Last problem reported by a background thread (None while everything works).
type Note = Arc<Mutex<Option<String>>>;

#[derive(Clone)]
struct AppState {
    tx: broadcast::Sender<String>,
    latest: Arc<RwLock<String>>,
}

#[derive(Clone, Copy)]
enum Action {
    Run,
    Stop,
    Help,
    Version,
    Diagnose,
}

struct Cli {
    port: u16,
    action: Action,
}

fn parse_args() -> Result<Cli, String> {
    let mut port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);
    let mut action = Action::Run;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--stop" => action = Action::Stop,
            "--diagnose" => action = Action::Diagnose,
            "-h" | "--help" => action = Action::Help,
            "-V" | "--version" => action = Action::Version,
            "-p" | "--port" => {
                let v = args.next().ok_or("--port needs a value")?;
                port = v.parse().map_err(|_| format!("invalid port: {v}"))?;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Cli { port, action })
}

fn print_usage() {
    println!("{APP_NAME} {APP_VERSION}");
    println!();
    println!("USAGE:");
    println!("    {BIN_NAME} [--port <PORT>] [--stop] [--diagnose] [--help] [--version]");
    println!();
    println!("OPTIONS:");
    println!("    -p, --port <PORT>   Port of the web dashboard (default 8080, or the PORT variable)");
    println!("        --stop          Stop the instance running on that port, then exit");
    println!("        --diagnose      Check NVML and the Windows performance counters, then exit");
    println!("    -h, --help          Show this help");
    println!("    -V, --version       Show the version");
}

#[tokio::main]
async fn main() {
    let cli = match parse_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}\n");
            print_usage();
            std::process::exit(2);
        }
    };
    let port = cli.port;

    match cli.action {
        Action::Help => return print_usage(),
        Action::Version => return println!("{APP_NAME} {APP_VERSION}"),
        Action::Diagnose => return diagnose(),
        Action::Stop => {
            if stop_running_instance(port) {
                println!("Stopped the {APP_NAME} instance running on port {port}.");
            } else {
                println!("No {APP_NAME} instance is running on port {port}.");
            }
            return;
        }
        Action::Run => {}
    }

    // Sets the console title and makes closing the window / Ctrl+C end the program.
    winproc::init(APP_NAME);

    let (tx, _rx) = broadcast::channel::<String>(16);
    let latest = Arc::new(RwLock::new(String::from("{}")));

    // Bind first, so a second instance knows whether it can run before it starts sampling.
    // An older instance on the same port is asked to quit.
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let Some(listener) = bind_with_takeover(addr, port).await else {
        return;
    };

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
        .route("/api/shutdown", post(shutdown))
        .with_state(state);

    println!("{APP_NAME} v{APP_VERSION}");
    println!("  On this PC      : http://localhost:{port}");
    match local_ip() {
        Some(ip) => println!("  From Android    : http://{ip}:{port}   (same WiFi network)"),
        None => println!("  From Android    : http://<your-PC-IP>:{port}"),
    }
    println!("Close this window or press Ctrl+C to stop.");

    if let Err(e) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    {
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

/// POST /api/shutdown: lets `--stop`, or a newer instance, ask this one to quit.
/// Only accepted from this PC and only with the custom header. Web pages on other origins
/// cannot send a custom header without a CORS preflight, which this server never answers.
async fn shutdown(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> (StatusCode, &'static str) {
    let header_ok = headers
        .get("x-pcsm-action")
        .and_then(|v| v.to_str().ok())
        == Some("shutdown");
    if !peer.ip().is_loopback() || !header_ok {
        return (StatusCode::FORBIDDEN, "forbidden\n");
    }
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        std::process::exit(0);
    });
    (StatusCode::OK, "pc-system-monitoring: shutting down\n")
}

/// Asks the instance listening on 127.0.0.1:`port` to quit. Returns true only if it
/// answered and identified itself as this program.
fn stop_running_instance(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let request = format!(
        "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-PCSM-Action: shutdown\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let response = String::from_utf8_lossy(&raw);
    response.starts_with("HTTP/1.1 200") && response.contains(BIN_NAME)
}

/// Binds the port. If it is taken by an older instance of this program, asks that instance
/// to quit and takes over; if another program owns the port, explains how to continue.
async fn bind_with_takeover(addr: SocketAddr, port: u16) -> Option<tokio::net::TcpListener> {
    match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => return Some(l),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {}
        Err(e) => {
            eprintln!("Failed to bind port {port}: {e}");
            return None;
        }
    }

    println!("Port {port} is already in use. Checking for an older {APP_NAME} instance...");
    if !stop_running_instance(port) {
        eprintln!("Port {port} is used by another program, or by an older version that cannot be");
        eprintln!("stopped remotely (for example gpu-monitor.exe). Run stop.bat once, or end that");
        eprintln!("program in Task Manager, or pick another port: {BIN_NAME} --port 9000");
        return None;
    }

    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Ok(l) = tokio::net::TcpListener::bind(addr).await {
            println!("Replaced the previous instance.");
            return Some(l);
        }
    }
    eprintln!("The previous instance did not release port {port} in time. Try again in a moment.");
    None
}

/// Find the LAN IP by "connecting" a UDP socket (no packet is actually sent).
fn local_ip() -> Option<std::net::IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip())
}

// ------------------------------------------------ Process lifetime (Windows)
//
// Closing the console window (or Ctrl+C, logoff, shutdown) must end the program right away.
// Otherwise a stale instance keeps the port and the .exe locked, and the next run (or
// `cargo build`) collides with it. The program starts no child processes, so exiting is enough.

#[cfg(windows)]
mod winproc {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
        fn SetConsoleTitleW(title: *const u16) -> i32;
    }

    /// Runs on a thread created by Windows for Ctrl+C, Ctrl+Break, window close, logoff and shutdown.
    unsafe extern "system" fn on_console_event(_event: u32) -> i32 {
        std::process::exit(0)
    }

    pub fn init(title: &str) {
        let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SetConsoleTitleW(wide.as_ptr());
            SetConsoleCtrlHandler(Some(on_console_event), 1);
        }
    }
}

#[cfg(not(windows))]
mod winproc {
    pub fn init(_title: &str) {}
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

    // Disk performance (active time, response time, read/write speed) is read in-process
    // through the Windows PDH API (see `pdh` below). No helper process is involved.
    let disk_perf: Slot = Arc::new(Mutex::new(None));
    let disk_note: Note = Arc::new(Mutex::new(None));
    spawn_disk_perf(disk_perf.clone(), disk_note.clone());

    // Non-NVIDIA GPUs (AMD / Intel): GPU utilization from the Windows performance counters.
    let gpu_raw: Slot = Arc::new(Mutex::new(None));
    let gpu_note: Note = Arc::new(Mutex::new(None));
    if nv_count == 0 {
        spawn_gpu_perf(gpu_raw.clone(), gpu_note.clone());
    }

    println!("  Data sources    :");
    if nv_count > 0 {
        println!("    GPU           : NVIDIA via NVML ({nv_count} device(s))");
    } else {
        println!("    GPU           : Windows performance counters (no NVIDIA GPU found)");
    }
    println!("    Disk          : Windows performance counters");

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
                    "name": "GPU (Windows counters)",
                    "util": v["util"],
                    "mem_used": v["mem_used"],
                    "mem_total": Value::Null, // the counters report usage only, not capacity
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

        let gpu_source = if nv_count > 0 { "NVML" } else { "Windows counters" };
        let disk_error = disk_note.lock().unwrap().clone();
        let gpu_error = if nv_count > 0 { None } else { gpu_note.lock().unwrap().clone() };

        let snapshot = json!({
            "ts": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            "app": { "name": APP_NAME, "version": APP_VERSION },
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
            "diag": { "gpu_source": gpu_source, "disk_error": disk_error, "gpu_error": gpu_error },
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

// ------------------------------------------------ Windows performance counters (PDH)
//
// Disk performance and, on PCs without an NVIDIA GPU, GPU utilization are read in-process
// through the Performance Data Helper (pdh.dll): no helper process, no PowerShell, and only
// a few hundred KB of memory. Counters are added by their English names with
// PdhAddEnglishCounterW, so this works on any Windows display language. Only five functions
// are needed, so the bindings are declared by hand instead of pulling in a bindings crate.

#[cfg(windows)]
mod pdh {
    const ERROR_SUCCESS: u32 = 0;
    const PDH_MORE_DATA: u32 = 0x8000_07D2;
    const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
    const CSTATUS_VALID_DATA: u32 = 0;
    const CSTATUS_NEW_DATA: u32 = 1;

    /// PDH_FMT_COUNTERVALUE, using the `doubleValue` member of its union.
    #[repr(C)]
    struct FmtValue {
        c_status: u32,
        double_value: f64,
    }

    /// PDH_FMT_COUNTERVALUE_ITEM_W
    #[repr(C)]
    struct FmtItem {
        name: *const u16,
        value: FmtValue,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<FmtItem>() == 24);

    #[link(name = "pdh")]
    extern "system" {
        fn PdhOpenQueryW(data_source: *const u16, user_data: usize, query: *mut isize) -> u32;
        fn PdhAddEnglishCounterW(
            query: isize,
            full_counter_path: *const u16,
            user_data: usize,
            counter: *mut isize,
        ) -> u32;
        fn PdhCollectQueryData(query: isize) -> u32;
        fn PdhGetFormattedCounterArrayW(
            counter: isize,
            format: u32,
            buffer_size: *mut u32,
            item_count: *mut u32,
            item_buffer: *mut FmtItem,
        ) -> u32;
        fn PdhCloseQuery(query: isize) -> u32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// # Safety
    /// `p` must be null or point to a NUL-terminated UTF-16 string.
    unsafe fn wide_ptr_to_string(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut len = 0;
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }

    /// A PDH query holding several wildcard counters such as `\PhysicalDisk(*)\% Idle Time`.
    pub struct Query {
        handle: isize,
        counters: Vec<isize>,
    }

    impl Query {
        /// Opens a query, adds the counters and takes the first (priming) sample. Rate counters
        /// need two samples, so values can be read after the next `collect()`.
        /// On failure returns the index of the counter that could not be added
        /// (`usize::MAX` if the query itself failed) and the PDH status code.
        pub fn new(paths: &[&str]) -> Result<Self, (usize, u32)> {
            let mut handle: isize = 0;
            let st = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut handle) };
            if st != ERROR_SUCCESS {
                return Err((usize::MAX, st));
            }
            // From here on, dropping `q` closes the query, also on early returns.
            let mut q = Query {
                handle,
                counters: Vec::with_capacity(paths.len()),
            };
            for (i, path) in paths.iter().enumerate() {
                let w = wide(path);
                let mut counter: isize = 0;
                let st = unsafe { PdhAddEnglishCounterW(q.handle, w.as_ptr(), 0, &mut counter) };
                if st != ERROR_SUCCESS {
                    return Err((i, st));
                }
                q.counters.push(counter);
            }
            q.collect().map_err(|st| (usize::MAX, st))?;
            Ok(q)
        }

        pub fn collect(&self) -> Result<(), u32> {
            let st = unsafe { PdhCollectQueryData(self.handle) };
            if st == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(st)
            }
        }

        /// Formats counter number `index` into (instance name, value) pairs. A value is NaN
        /// when PDH marks that instance as invalid for the current sample.
        pub fn read(&self, index: usize) -> Result<Vec<(String, f64)>, u32> {
            let counter = self.counters[index];

            // Standard two-call pattern: the first call reports the required buffer size.
            // The instance list can change in between, so retry a few times.
            for _ in 0..3 {
                let mut size: u32 = 0;
                let mut count: u32 = 0;
                let st = unsafe {
                    PdhGetFormattedCounterArrayW(
                        counter,
                        PDH_FMT_DOUBLE,
                        &mut size,
                        &mut count,
                        std::ptr::null_mut(),
                    )
                };
                if st == ERROR_SUCCESS {
                    return Ok(Vec::new());
                }
                if st != PDH_MORE_DATA {
                    return Err(st);
                }

                // Vec<u64> guarantees the 8-byte alignment that FmtItem needs.
                let mut buf: Vec<u64> = vec![0; (size as usize + 7) / 8];
                let items = buf.as_mut_ptr() as *mut FmtItem;
                let st = unsafe {
                    PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, items)
                };
                if st == PDH_MORE_DATA {
                    continue;
                }
                if st != ERROR_SUCCESS {
                    return Err(st);
                }

                let mut out = Vec::with_capacity(count as usize);
                for i in 0..count as usize {
                    // The name pointers point into `buf`, which is still alive here.
                    let item = unsafe { &*items.add(i) };
                    let name = unsafe { wide_ptr_to_string(item.name) };
                    let valid = item.value.c_status == CSTATUS_VALID_DATA
                        || item.value.c_status == CSTATUS_NEW_DATA;
                    out.push((name, if valid { item.value.double_value } else { f64::NAN }));
                }
                return Ok(out);
            }
            Err(PDH_MORE_DATA)
        }
    }

    impl Drop for Query {
        fn drop(&mut self) {
            unsafe {
                PdhCloseQuery(self.handle);
            }
        }
    }
}

/// Disk counters. The order is the index used by `read_disks`.
#[cfg(windows)]
static DISK_PATHS: [&str; 4] = [
    "\\PhysicalDisk(*)\\% Idle Time",
    "\\PhysicalDisk(*)\\Avg. Disk sec/Transfer",
    "\\PhysicalDisk(*)\\Disk Read Bytes/sec",
    "\\PhysicalDisk(*)\\Disk Write Bytes/sec",
];

/// GPU counters (Windows 10 version 1709 or later). One instance per process and engine.
#[cfg(windows)]
static GPU_PATHS: [&str; 2] = [
    "\\GPU Engine(*)\\Utilization Percentage",
    "\\GPU Adapter Memory(*)\\Dedicated Usage",
];

/// One JSON object per physical disk: name (for example "0 C:"), active time in percent,
/// average response time in ms, read and write speed in bytes per second.
#[cfg(windows)]
fn read_disks(q: &pdh::Query) -> Result<Value, u32> {
    use std::collections::BTreeMap;

    // [idle %, avg sec/transfer, read B/s, write B/s] per instance
    let mut by_name: BTreeMap<String, [f64; 4]> = BTreeMap::new();
    let (mut readable, mut last_error) = (0usize, 0u32);

    for i in 0..DISK_PATHS.len() {
        // A counter can be invalid for a moment (for example "avg sec/transfer" while a disk
        // has no I/O). That must not hide the other counters, so errors are tolerated per counter.
        match q.read(i) {
            Ok(values) => {
                readable += 1;
                for (name, value) in values {
                    if name.eq_ignore_ascii_case("_Total") {
                        continue;
                    }
                    by_name.entry(name).or_insert([f64::NAN; 4])[i] = value;
                }
            }
            Err(e) => last_error = e,
        }
    }
    if readable == 0 {
        return Err(last_error);
    }

    let non_negative = |x: f64| if x.is_nan() || x < 0.0 { 0.0 } else { x };
    let mut rows: Vec<(String, f64, f64, f64, f64)> = by_name
        .into_iter()
        .map(|(name, v)| {
            let idle = if v[0].is_nan() { 100.0 } else { v[0] };
            (
                name,
                (100.0 - idle).clamp(0.0, 100.0),
                non_negative(v[1]) * 1000.0,
                non_negative(v[2]),
                non_negative(v[3]),
            )
        })
        .collect();
    // Numeric order of the disk number ("2 ..." before "10 ...").
    rows.sort_by_key(|r| {
        r.0.split_whitespace()
            .next()
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    });

    Ok(Value::Array(
        rows.into_iter()
            .map(|(name, active, resp_ms, read, write)| {
                json!({
                    "name": name,
                    "active": (active * 10.0).round() / 10.0,
                    "resp_ms": (resp_ms * 100.0).round() / 100.0,
                    "read": read as u64,
                    "write": write as u64,
                })
            })
            .collect(),
    ))
}

/// GPU utilization like Task Manager: sum the engines of every process per engine type
/// (3D, Copy, Video Decode, ...) and report the busiest engine type.
#[cfg(windows)]
fn read_gpu(q: &pdh::Query) -> Result<Value, u32> {
    use std::collections::HashMap;

    let engines = q.read(0);
    let memory = q.read(1);
    if let (Err(e), Err(_)) = (&engines, &memory) {
        return Err(*e);
    }

    let mut by_engine: HashMap<String, f64> = HashMap::new();
    for (name, value) in engines.unwrap_or_default() {
        if value.is_nan() {
            continue;
        }
        // Instance names look like "pid_1234_luid_0x..._phys_0_eng_0_engtype_3D".
        let engine = name.rsplit("engtype_").next().unwrap_or("").to_ascii_lowercase();
        *by_engine.entry(engine).or_insert(0.0) += value;
    }
    let util = by_engine.values().copied().fold(0.0_f64, f64::max).min(100.0);
    let mem_used: f64 = memory
        .unwrap_or_default()
        .iter()
        .filter(|(_, v)| !v.is_nan())
        .map(|(_, v)| *v)
        .sum();

    Ok(json!({
        "util": (util * 10.0).round() / 10.0,
        "mem_used": mem_used as u64,
    }))
}

#[cfg(windows)]
fn pdh_report(label: &str, note: &Note, last: &mut Option<u32>, status: u32, what: &str) {
    if *last != Some(status) {
        eprintln!("[{label}] {what}: Windows error 0x{status:08X}");
        *last = Some(status);
    }
    *note.lock().unwrap() = Some(format!("{what} (Windows error 0x{status:08X})"));
}

#[cfg(windows)]
fn pdh_ok(label: &str, note: &Note, last: &mut Option<u32>) {
    if last.take().is_some() {
        println!("[{label}] counters are working again");
    }
    *note.lock().unwrap() = None;
}

/// Samples a PDH query once per second on its own thread and hands every sample to `sample`.
///
/// A fresh query is built every `rebuild_every` seconds, primed one tick ahead and swapped in
/// on the next tick, so new instances (a USB disk, a game that just started using the GPU)
/// are picked up without a gap in the data. Problems are logged once per distinct error code
/// and kept in `note` so the dashboard can show them; the thread keeps retrying.
#[cfg(windows)]
fn spawn_pdh_poller<F>(
    label: &'static str,
    paths: &'static [&'static str],
    rebuild_every: u32,
    note: Note,
    mut sample: F,
) where
    F: FnMut(&pdh::Query) -> Result<(), u32> + Send + 'static,
{
    std::thread::spawn(move || {
        let mut current: Option<pdh::Query> = None;
        let mut pending: Option<pdh::Query> = None;
        let (mut ticks, mut errors) = (0u32, 0u32);
        let mut last_logged: Option<u32> = None;

        loop {
            if current.is_none() {
                match pdh::Query::new(paths) {
                    Ok(q) => current = Some(q),
                    Err((idx, status)) => {
                        let what = match paths.get(idx) {
                            Some(p) => format!("cannot add counter {p}"),
                            None => "cannot open a counter query".to_string(),
                        };
                        pdh_report(label, &note, &mut last_logged, status, &what);
                        std::thread::sleep(Duration::from_secs(10));
                        continue;
                    }
                }
            } else if ticks > 0 && ticks % rebuild_every == 0 {
                if let Ok(q) = pdh::Query::new(paths) {
                    pending = Some(q);
                }
            }

            std::thread::sleep(Duration::from_millis(INTERVAL_MS));
            if let Some(q) = pending.take() {
                current = Some(q); // the old query is dropped (and closed) here
            }
            ticks = ticks.wrapping_add(1);

            let Some(q) = current.as_ref() else {
                continue;
            };
            match q.collect().and_then(|_| sample(q)) {
                Ok(()) => {
                    errors = 0;
                    pdh_ok(label, &note, &mut last_logged);
                }
                Err(status) => {
                    errors += 1;
                    pdh_report(label, &note, &mut last_logged, status, "cannot read counters");
                    if errors >= 5 {
                        current = None; // start over with a new query
                        errors = 0;
                    }
                }
            }
        }
    });
}

#[cfg(windows)]
fn spawn_disk_perf(out: Slot, note: Note) {
    spawn_pdh_poller("disk", &DISK_PATHS, 60, note, move |q| {
        *out.lock().unwrap() = Some(read_disks(q)?);
        Ok(())
    });
}

#[cfg(windows)]
fn spawn_gpu_perf(out: Slot, note: Note) {
    spawn_pdh_poller("gpu", &GPU_PATHS, 10, note, move |q| {
        *out.lock().unwrap() = Some(read_gpu(q)?);
        Ok(())
    });
}

/// `--diagnose`: shows what NVML and the performance counters return on this PC.
#[cfg(windows)]
fn diagnose() {
    println!("{APP_NAME} {APP_VERSION} - diagnostics");
    println!();
    match Nvml::init() {
        Ok(n) => println!("NVIDIA NVML : OK, {} device(s)", n.device_count().unwrap_or(0)),
        Err(e) => println!("NVIDIA NVML : not available ({e})"),
    }

    let groups: [(&str, &[&str]); 2] = [("Disk", &DISK_PATHS[..]), ("GPU", &GPU_PATHS[..])];
    for (label, paths) in groups {
        println!();
        println!("{label} counters:");
        match pdh::Query::new(paths) {
            Err((idx, status)) => match paths.get(idx) {
                Some(p) => println!("  cannot add {p}: Windows error 0x{status:08X}"),
                None => println!("  cannot open the query: Windows error 0x{status:08X}"),
            },
            Ok(q) => {
                std::thread::sleep(Duration::from_millis(INTERVAL_MS));
                if let Err(status) = q.collect() {
                    println!("  collect failed: Windows error 0x{status:08X}");
                    continue;
                }
                for (i, p) in paths.iter().enumerate() {
                    match q.read(i) {
                        Ok(values) => {
                            println!("  {p}: {} instance(s)", values.len());
                            for (name, value) in values.iter().take(4) {
                                println!("      {name} = {value:.3}");
                            }
                        }
                        Err(status) => println!("  {p}: error 0x{status:08X}"),
                    }
                }
            }
        }
    }
    println!();
}

#[cfg(not(windows))]
fn spawn_disk_perf(_out: Slot, _note: Note) {}

#[cfg(not(windows))]
fn spawn_gpu_perf(_out: Slot, _note: Note) {}

#[cfg(not(windows))]
fn diagnose() {
    println!("Diagnostics are only available on Windows.");
}
