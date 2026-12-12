# PC System Monitoring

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
pc-system-monitoring/
├── Cargo.toml
├── README.md
├── run.bat            # stops any old instance, then builds and runs
├── stop.bat           # stops every running instance and its helper processes
├── scripts/
│   └── stop-helpers.ps1   # used by stop.bat to remove leftover hidden PowerShell helpers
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
4. **Windows PowerShell** (included in Windows 10) is only needed for AMD/Intel GPUs, and as a fallback for the disk counters if the Windows PDH API is unavailable. On a PC with an NVIDIA GPU, no PowerShell process is started at all.

## Run

```powershell
cd pc-system-monitoring
cargo run --release
```

Or double-click / run `run.bat`, which first stops any old instance (a running program locks its `.exe`, so `cargo` could not overwrite it) and then does the same.

The terminal prints the addresses to use:

```
PC System Monitoring v1.2.0
  On this PC      : http://localhost:8080
  From Android    : http://192.168.1.10:8080   (same WiFi network)
Close this window or press Ctrl+C to stop.
```

The first build takes a few minutes while dependencies are downloaded and compiled. The release binary is `target\release\pc-system-monitoring.exe` and can be run on its own, without the project folder.

### Change the port

```powershell
$env:PORT = "9000"
cargo run --release
```

In `cmd`: `set PORT=9000`. You can also pass `--port 9000`.

### Command-line options

```
pc-system-monitoring [--port <PORT>] [--stop] [--help] [--version]
```

| Option | Meaning |
| --- | --- |
| `-p`, `--port <PORT>` | Port of the web dashboard (default `8080`, or the `PORT` variable). |
| `--stop` | Stop the instance running on that port, then exit. |
| `-h`, `--help` | Show the help text. |
| `-V`, `--version` | Show the version. |

## Stopping and running again

- **Closing the console window, or pressing Ctrl+C, stops the program** together with its hidden helper processes. This also works for Windows Terminal tabs, logoff and shutdown.
- The program ties its helper processes to its own lifetime with a Windows job object, so they are ended even if the program is killed from Task Manager. The PowerShell helpers also exit on their own when their parent process is gone.
- **Starting a new instance while an old one is still running replaces it.** The new instance asks the old one (on this PC only) to quit and takes over the port. If the port belongs to another program, it says so and exits without touching it.
- `pc-system-monitoring --stop` stops a running instance from any other window.
- `stop.bat` stops every instance by force, including older builds named `gpu-monitor.exe` and leftover hidden PowerShell helpers. Run it once after upgrading from an older version.
- If `cargo build` or `cargo run` fails with "Access is denied" when removing `pc-system-monitoring.exe`, an old instance is still running. Use `run.bat`, or run `stop.bat` first.

## Open it from Android

1. Make sure the phone and the PC are on the same WiFi network.
2. Open the "From Android" address printed in the terminal, for example `http://192.168.1.10:8080`.

### Windows Firewall

On first run Windows asks for network permission. Allow it for **Private** networks. If the phone still cannot connect, add a rule manually from PowerShell running as Administrator:

```powershell
netsh advfirewall firewall add rule name="PC System Monitoring" dir=in action=allow protocol=TCP localport=8080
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
| `POST /api/shutdown` | Quits the program. Accepted only from this PC and only with the header `X-PCSM-Action: shutdown`; used by `--stop` and by a newer instance. |

Example:

```powershell
curl http://localhost:8080/api/stats
```

### JSON format

```jsonc
{
  "ts": 1733300000000,              // epoch milliseconds
  "app":   { "name", "version" },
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
- **Disk performance is read inside the program** through the Windows Performance Data Helper (PDH, `pdh.dll`). The counters are added by their English names (`PdhAddEnglishCounterW`), so they work on any Windows display language, and no helper process is needed. The query is recreated about once a minute so disks plugged in later (for example USB drives) are picked up.
- If PDH cannot read the disk counters (three rounds in a row without data), the program falls back to a hidden PowerShell process that does the same job.
- The AMD/Intel GPU fallback uses one long-running, hidden PowerShell process that reads the `GPU Engine` and `GPU Adapter Memory` counters once per second and prints JSON. It is only started when no NVIDIA GPU is found, and it is restarted automatically if it exits. Its counter names are translated to the Windows display language through the Perflib registry tables.
- The PDH bindings are declared by hand in `src/main.rs` (five functions, linked against `pdh.lib` from the Windows SDK), so there is no extra crate dependency.
- **GPU temperature is only available for NVIDIA GPUs.** Windows has no standard API for AMD or Intel GPU temperature; reading it requires vendor libraries (for example AMD ADL/ADLX). The dashboard says so instead of showing a made-up value.
- For AMD/Intel GPUs, total VRAM comes from `AdapterRAM`, which Windows caps at 4 GB, so it can appear smaller than the real capacity. The `GPU Engine` and `GPU Adapter Memory` counters need Windows 10 version 1709 or later.
- Fan speed and power can be empty on some laptop GPUs that do not expose them.
- CPU temperature is not shown, because Windows does not provide it through standard APIs.

## Troubleshooting

**`cargo build` fails with errors in `sysinfo` or `nvml-wrapper`.** These crates change their APIs between versions. The project is written for `sysinfo 0.32` and `nvml-wrapper 0.10`; keep the versions in `Cargo.toml` as they are, and send the full error message if the build still fails.

**`link.exe not found` or other linker errors.** Visual Studio Build Tools with the C++ workload is not installed.

**The GPU is not detected.** On NVIDIA, make sure the driver is installed and `nvidia-smi` works in a terminal. On AMD/Intel, check that the counter exists: run `Get-Counter '\GPU Engine(*)\Utilization Percentage'` in PowerShell.

**The "Disk performance" card says "Waiting for data".** The PhysicalDisk counters may be missing or corrupted. Test them with `Get-Counter '\PhysicalDisk(*)\% Idle Time'` in PowerShell. If that fails, rebuild the counter registry from an Administrator prompt with `lodctr /R`, then restart the program. The program needs about 10 seconds to decide that PDH is unusable before it tries the PowerShell fallback.

**Android cannot open the page.** Check that both devices are on the same WiFi (not an isolated guest network), the PC network profile is Private, the firewall rule exists, and the IP address matches the one printed in the terminal. Some browsers also ask for local network access permission; allow it if prompted.

**The dashboard status says "Disconnected".** The server stopped or the PC went to sleep. Start the program again; the dashboard reconnects automatically.

**"Port 8080 is already in use" at startup.** If the port is held by an older instance of this program, the new instance replaces it automatically. If it prints that the port is used by another program, or by an older version that cannot be stopped remotely (such as `gpu-monitor.exe`), run `stop.bat` once, end that program in Task Manager, or pick another port with `--port 9000`.

**The program is still running after I closed the window.** It should not be. Run `stop.bat` once to clear anything left over from an older version, then start it again. If it still happens, check Task Manager for `pc-system-monitoring.exe` and tell me how you started it (cargo, double-click, Windows Terminal or cmd).

## Security

The server listens on `0.0.0.0` without authentication, so anyone on the same network can see this data (computer name, process list, resource usage). That is fine on a home network, but do not run it on public WiFi or expose it to the internet through port forwarding. To restrict it to the PC itself, change the bind address in `src/main.rs` from `[0, 0, 0, 0]` to `[127, 0, 0, 1]`. The `POST /api/shutdown` endpoint only accepts requests that come from this PC and carry a custom header, so other devices on the network cannot stop the program.

## Dependencies

- [axum](https://crates.io/crates/axum) 0.7 (HTTP and WebSocket)
- [tokio](https://crates.io/crates/tokio) (async runtime)
- [sysinfo](https://crates.io/crates/sysinfo) 0.32 (CPU, memory, network, volumes, processes)
- [nvml-wrapper](https://crates.io/crates/nvml-wrapper) 0.10 (NVIDIA GPUs)
- [serde_json](https://crates.io/crates/serde_json) (JSON serialization)
- `pdh.dll` (built into Windows) for disk performance counters, through hand-written bindings
