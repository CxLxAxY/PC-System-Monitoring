# gpu-monitor

Realtime CPU, memory, GPU, disk, network and process monitor for Windows PCs, with a web dashboard you can open from an Android phone on the same WiFi network. Written in Rust (axum + WebSocket). The dashboard has no external JavaScript dependencies, so it works without internet access.

Target: Windows 10 amd64.

## Features

- **CPU:** total and per-thread usage, frequency, CPU name, core and thread count.
- **Memory:** used, available, total and page file.
- **GPU (NVIDIA, via NVML):** utilization, memory controller load, VRAM, **temperature** (with history chart, session peak and throttle threshold), fan speed, power draw and limit, graphics and memory clocks. Multiple GPUs are supported.
- **GPU (AMD/Intel, via Windows performance counters):** utilization and VRAM usage. Temperature is not available (see [Notes](#notes)).
- **Disk performance** for every physical disk: **active time**, **average response time**, **read speed** and **write speed**, with history charts.
- **Storage:** capacity and usage per volume.
- **Network:** download/upload speed and totals.
- **Top processes:** the 8 processes using the most CPU, with PID and memory.
- **History charts** covering about 90 seconds.
- **Game mode:** fullscreen, landscape and screen-always-on, showing the same details as the normal dashboard.
- Automatic reconnect when the connection drops.

## Project layout

```
gpu-monitor/
├── Cargo.toml
├── README.md
├── src/
│   └── main.rs        # data sampler + HTTP/WebSocket server
└── static/
    └── index.html     # dashboard (HTML, CSS and JS in one file, compiled into the binary)
```

`index.html` is embedded into the binary with `include_str!`. After editing it, run `cargo build` again.

## Requirements

1. **Rust** from [rustup.rs](https://rustup.rs), using the `stable-x86_64-pc-windows-msvc` toolchain.
2. **Visual Studio Build Tools** with the "Desktop development with C++" workload (rustup asks for it during installation).
3. For NVIDIA GPUs: the NVIDIA driver (NVML ships with the driver; the CUDA Toolkit is not needed).
4. **Windows PowerShell** (included in Windows 10). It is used in the background to read disk and AMD/Intel GPU performance counters.

## Run

```powershell
cd gpu-monitor
cargo run --release
```

The terminal prints the addresses to use:

```
GPU/CPU/Memory monitor is running
  On this PC      : http://localhost:8080
  From Android    : http://192.168.1.10:8080   (same WiFi network)
```

The first build takes a few minutes while dependencies are downloaded and compiled. The release binary is `target\release\gpu-monitor.exe` and can be run on its own, without the project folder.

### Change the port

```powershell
$env:PORT = "9000"
cargo run --release
```

In `cmd`: `set PORT=9000`.

## Open it from Android

1. Make sure the phone and the PC are on the same WiFi network.
2. Open the "From Android" address printed in the terminal, for example `http://192.168.1.10:8080`.

### Windows Firewall

On first run Windows asks for network permission. Allow it for **Private** networks. If the phone still cannot connect, add a rule manually from PowerShell running as Administrator:

```powershell
netsh advfirewall firewall add rule name="gpu-monitor" dir=in action=allow protocol=TCP localport=8080
```

Also make sure the PC's WiFi network profile is **Private**, not Public (Settings > Network & Internet > Properties).

## Game mode, fullscreen and keep-screen-on

Three buttons are at the top of the dashboard:

| Button | What it does |
| --- | --- |
| **Game mode** | Fullscreen, landscape lock and screen-always-on in one tap. The content is identical to the normal dashboard; only the layout is made denser. Tap again to exit. |
| **Fullscreen** | Fullscreen only. |
| **Keep screen on** | Stops the phone screen from turning off. The choice is remembered for next time. |

While game mode is active, a **Landscape** button appears so you can turn the orientation lock off and stay in portrait.

Browsers only allow fullscreen after a tap, so it cannot start automatically when the page loads.

### Wake Lock on http:// addresses

The native Wake Lock API only exists on HTTPS or `localhost`. On a LAN address such as `http://192.168.1.10:8080` the browser hides it, so the dashboard falls back to a tiny invisible looping video. This usually works, but it is not guaranteed on every browser version or when battery saver is on.

To get the real Wake Lock in Brave or Chrome on Android:

1. Open `brave://flags/#unsafely-treat-insecure-origin-as-secure` (in Chrome: `chrome://flags/#unsafely-treat-insecure-origin-as-secure`).
2. Enter the server address, for example `http://192.168.1.10:8080`.
3. Set it to **Enabled** and tap **Relaunch**.

The "Keep screen on" button shows which method is active: `Wake Lock` (native) or `fallback`. If it says "tap screen", touch the screen once so the fallback video can start playing.

Tip: keep the phone charging and lower the brightness if the screen stays on for long periods. On OLED screens, a static image at high brightness can cause mild burn-in.

## What the metrics mean

| Metric | Source | Meaning |
| --- | --- | --- |
| Disk **active time** | `PhysicalDisk\% Idle Time` | `100 - idle time`, the same definition Task Manager uses. |
| Disk **average response time** | `PhysicalDisk\Avg. Disk sec/Transfer` | Average time per I/O request, shown in milliseconds. Under 20 ms is normal for HDDs and usually under 1 ms for SSDs. Values turn yellow above 20 ms and red above 100 ms. |
| Disk **read / write speed** | `PhysicalDisk\Disk Read Bytes/sec`, `Disk Write Bytes/sec` | Throughput of the physical disk. |
| GPU **temperature** | NVML | Core temperature in °C. Turns yellow above 75 °C and red within 5 °C of the GPU's slowdown threshold (or 85 °C if the threshold is unknown). |

Disks are listed by Windows' physical disk instances, for example `Disk 0 (C:)` or `Disk 1 (D: E:)`.

## Endpoints

| Endpoint | Description |
| --- | --- |
| `GET /` | Web dashboard |
| `GET /ws` | WebSocket, sends a JSON snapshot every second |
| `GET /api/stats` | Latest JSON snapshot, handy for `curl` or scripts |

Example:

```powershell
curl http://localhost:8080/api/stats
```

### JSON format

```jsonc
{
  "ts": 1733300000000,              // epoch milliseconds
  "host":  { "name", "os", "uptime", "cpu_brand", "threads", "physical_cores" },
  "cpu":   { "total", "cores": [ { "usage", "freq" } ] },                  // percent, MHz
  "mem":   { "total", "used", "available", "swap_total", "swap_used" },    // bytes
  "gpus":  [ { "name", "util", "mem_util", "mem_used", "mem_total",
               "temp", "temp_slowdown", "fan", "power", "power_limit",
               "clock_gfx", "clock_mem", "source" } ],
  "net":   { "rx_rate", "tx_rate", "rx_total", "tx_total" },               // bytes/s, bytes
  "disks": [ { "mount", "name", "fs", "total", "available" } ],            // bytes
  "disk_perf": [ { "name", "active", "resp_ms", "read", "write" } ],       // %, ms, bytes/s
  "procs": [ { "pid", "name", "cpu", "mem" } ]
}
```

GPU fields that are unavailable are `null`. For AMD/Intel GPUs only `name`, `util`, `mem_used`, `mem_total` and `source` are filled in.

## Notes

- Data is sampled once per second by a single dedicated thread and broadcast to all clients, so the number of connected clients does not add sampling load.
- Per-process CPU is divided by the number of threads so the scale is 0-100%, like Task Manager.
- NVIDIA GPUs are read with `nvml-wrapper`, which loads `nvml.dll` dynamically at runtime.
- Disk performance and the AMD/Intel GPU fallback each use one long-running, hidden PowerShell process that reads Windows performance counters once per second and prints JSON. The processes are restarted automatically if they exit.
- Counter names are translated from English to the Windows display language through the Perflib registry tables, so the counters also work on non-English Windows installations.
- **GPU temperature is only available for NVIDIA GPUs.** Windows has no standard API for AMD or Intel GPU temperature; reading it requires vendor libraries (for example AMD ADL/ADLX). The dashboard says so instead of showing a made-up value.
- For AMD/Intel GPUs, total VRAM comes from `AdapterRAM`, which Windows caps at 4 GB, so it can appear smaller than the real capacity. The `GPU Engine` and `GPU Adapter Memory` counters need Windows 10 version 1709 or later.
- Fan speed and power can be empty on some laptop GPUs that do not expose them.
- CPU temperature is not shown, because Windows does not provide it through standard APIs.

## Troubleshooting

**`cargo build` fails with errors in `sysinfo` or `nvml-wrapper`.** These crates change their APIs between versions. The project is written for `sysinfo 0.32` and `nvml-wrapper 0.10`; keep the versions in `Cargo.toml` as they are, and send the full error message if the build still fails.

**`link.exe not found` or other linker errors.** Visual Studio Build Tools with the C++ workload is not installed.

**The GPU is not detected.** On NVIDIA, make sure the driver is installed and `nvidia-smi` works in a terminal. On AMD/Intel, check that the counter exists: run `Get-Counter '\GPU Engine(*)\Utilization Percentage'` in PowerShell.

**The "Disk performance" card says "Waiting for data".** Run `Get-Counter '\PhysicalDisk(*)\% Idle Time'` in PowerShell. If it fails, rebuild the counter registry from an Administrator prompt with `lodctr /R`, then restart the program. Also check that PowerShell is not blocked by security software.

**Android cannot open the page.** Check that both devices are on the same WiFi (not an isolated guest network), the PC network profile is Private, the firewall rule exists, and the IP address matches the one printed in the terminal. Some browsers also ask for local network access permission; allow it if prompted.

**The dashboard status says "Disconnected".** The server stopped or the PC went to sleep. Start the program again; the dashboard reconnects automatically.

**"Failed to bind port".** Another program is using that port. Choose a different one with the `PORT` variable.

## Security

The server listens on `0.0.0.0` without authentication, so anyone on the same network can see this data (computer name, process list, resource usage). That is fine on a home network, but do not run it on public WiFi or expose it to the internet through port forwarding. To restrict it to the PC itself, change the bind address in `src/main.rs` from `[0, 0, 0, 0]` to `[127, 0, 0, 1]`.

## Dependencies

- [axum](https://crates.io/crates/axum) 0.7 (HTTP and WebSocket)
- [tokio](https://crates.io/crates/tokio) (async runtime)
- [sysinfo](https://crates.io/crates/sysinfo) 0.32 (CPU, memory, network, volumes, processes)
- [nvml-wrapper](https://crates.io/crates/nvml-wrapper) 0.10 (NVIDIA GPUs)
- [serde_json](https://crates.io/crates/serde_json) (JSON serialization)
