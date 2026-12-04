# gpu-monitor

Monitor CPU, memori, GPU, jaringan, disk, dan proses di PC Windows secara realtime, dengan dashboard web yang bisa dibuka dari browser HP Android di jaringan WiFi yang sama. Ditulis dengan Rust (axum + WebSocket), tanpa library JavaScript eksternal, jadi dashboard tetap jalan tanpa internet.

Target: Windows 10 amd64.

## Fitur

- **CPU:** pemakaian total dan per-thread, frekuensi, nama prosesor, jumlah core dan thread.
- **Memori:** terpakai, tersedia, total, dan page file.
- **GPU NVIDIA** (lewat NVML): utilisasi, beban memori, VRAM, suhu, kipas, daya (dan batas daya), clock GPU dan VRAM. Mendukung lebih dari satu GPU.
- **GPU AMD/Intel** (lewat Windows performance counter): utilisasi dan VRAM terpakai.
- **Jaringan:** kecepatan unduh/unggah dan total data.
- **Penyimpanan:** kapasitas dan pemakaian tiap drive.
- **Proses teratas:** 8 proses dengan CPU tertinggi, beserta PID dan memori.
- **Grafik riwayat** sekitar 90 detik untuk CPU, memori, GPU, dan jaringan.
- **Mode game:** layar penuh, landscape, dan layar HP tetap menyala, dengan isi dashboard yang sama.
- Sambung ulang otomatis kalau koneksi terputus.

## Struktur proyek

```
gpu-monitor/
├── Cargo.toml
├── README.md
├── src/
│   └── main.rs        # sampler data + server HTTP/WebSocket
└── static/
    └── index.html     # dashboard (HTML, CSS, JS dalam satu file, ikut dikompilasi ke binary)
```

`index.html` dimasukkan ke binary lewat `include_str!`. Setelah mengubahnya, jalankan `cargo build` lagi.

## Prasyarat

1. **Rust** dari [rustup.rs](https://rustup.rs), dengan toolchain `stable-x86_64-pc-windows-msvc`.
2. **Visual Studio Build Tools** dengan komponen "Desktop development with C++" (diminta oleh rustup saat pemasangan).
3. Untuk GPU NVIDIA: driver NVIDIA terpasang (NVML ikut dalam driver, tidak perlu CUDA Toolkit).

## Menjalankan

```powershell
cd gpu-monitor
cargo run --release
```

Terminal akan menampilkan alamat seperti ini:

```
GPU/CPU/Memory monitor berjalan
  Di PC ini      : http://localhost:8080
  Dari Android   : http://192.168.1.10:8080   (WiFi yang sama)
```

Build pertama membutuhkan beberapa menit karena mengunduh dan mengompilasi dependensi. Hasil build rilis ada di `target\release\gpu-monitor.exe`; file itu bisa dijalankan sendiri tanpa folder proyek.

### Mengganti port

```powershell
$env:PORT = "9000"
cargo run --release
```

Di `cmd`: `set PORT=9000`.

## Membuka dari Android

1. Pastikan HP dan PC terhubung ke WiFi yang sama.
2. Buka alamat "Dari Android" yang tampil di terminal, misalnya `http://192.168.1.10:8080`.

### Windows Firewall

Saat pertama dijalankan, Windows akan menanyakan izin jaringan. Izinkan untuk jaringan **Private**. Kalau HP tetap tidak bisa membuka, tambahkan aturan manual lewat PowerShell sebagai Administrator:

```powershell
netsh advfirewall firewall add rule name="gpu-monitor" dir=in action=allow protocol=TCP localport=8080
```

Pastikan juga profil jaringan WiFi di PC adalah **Private**, bukan Public (Settings > Network & Internet > Properties).

## Mode game, layar penuh, dan layar tetap menyala

Tiga tombol ada di bagian atas dashboard:

| Tombol | Fungsi |
| --- | --- |
| **Mode game** | Layar penuh, kunci landscape, dan layar tetap menyala sekaligus. Isi dashboard sama dengan tampilan biasa, hanya tata letaknya dipadatkan. Tekan lagi untuk keluar. |
| **Layar penuh** | Hanya layar penuh. |
| **Layar tetap menyala** | Mencegah layar HP mati. Pilihan diingat untuk kunjungan berikutnya. |

Saat mode game aktif, muncul tombol **Landscape** untuk mematikan kunci orientasi kalau Anda ingin tetap portrait.

Browser hanya mengizinkan layar penuh lewat ketukan Anda, jadi tidak bisa aktif otomatis saat halaman dibuka.

### Soal Wake Lock di alamat http://

API Wake Lock asli hanya tersedia di HTTPS atau `localhost`. Di alamat LAN seperti `http://192.168.1.10:8080`, browser menyembunyikannya. Dashboard lalu memakai cara cadangan berupa video kecil tak terlihat yang terus diputar. Cara ini umumnya cukup, tetapi tidak dijamin di semua versi browser atau saat mode hemat baterai aktif.

Supaya memakai Wake Lock asli di Brave atau Chrome Android:

1. Buka `brave://flags/#unsafely-treat-insecure-origin-as-secure` (di Chrome: `chrome://flags/#unsafely-treat-insecure-origin-as-secure`).
2. Isi alamat server, misalnya `http://192.168.1.10:8080`.
3. Pilih **Enabled**, lalu tekan **Relaunch**.

Tombol "Layar tetap menyala" menampilkan metode yang aktif: `Wake Lock` (asli) atau `cadangan`. Kalau tertulis "ketuk layar", sentuh layar sekali agar video cadangan bisa mulai diputar.

Tip: pakai pengisi daya dan turunkan kecerahan saat layar dibiarkan menyala lama. Pada layar OLED, tampilan statis yang lama dengan kecerahan tinggi bisa menyebabkan burn-in ringan.

## Endpoint

| Endpoint | Keterangan |
| --- | --- |
| `GET /` | Dashboard web |
| `GET /ws` | WebSocket, mengirim snapshot JSON setiap 1 detik |
| `GET /api/stats` | Snapshot JSON terbaru, berguna untuk `curl` atau script |

Contoh:

```powershell
curl http://localhost:8080/api/stats
```

### Format JSON

```jsonc
{
  "ts": 1733300000000,              // epoch milidetik
  "host":  { "name", "os", "uptime", "cpu_brand", "threads", "physical_cores" },
  "cpu":   { "total", "cores": [ { "usage", "freq" } ] },        // persen, MHz
  "mem":   { "total", "used", "available", "swap_total", "swap_used" },   // byte
  "gpus":  [ { "name", "util", "mem_util", "mem_used", "mem_total",
               "temp", "fan", "power", "power_limit",
               "clock_gfx", "clock_mem", "source" } ],
  "net":   { "rx_rate", "tx_rate", "rx_total", "tx_total" },     // byte/detik, byte
  "disks": [ { "mount", "name", "fs", "total", "available" } ],  // byte
  "procs": [ { "pid", "name", "cpu", "mem" } ]
}
```

Field GPU yang tidak tersedia bernilai `null`. Untuk GPU AMD/Intel hanya `name`, `util`, `mem_used`, `mem_total`, dan `source` yang terisi.

## Catatan teknis

- Data diambil sekali per detik oleh satu thread khusus, lalu dikirim ke semua klien lewat broadcast. Jumlah klien yang terhubung tidak menambah beban pengambilan data.
- Persentase CPU per proses dibagi jumlah thread supaya skalanya 0-100%, seperti Task Manager.
- GPU NVIDIA dibaca lewat `nvml-wrapper`, yang memuat `nvml.dll` secara dinamis saat runtime.
- Kalau NVML tidak ditemukan atau tidak ada GPU NVIDIA, program menjalankan PowerShell di latar belakang (tanpa jendela) untuk membaca counter `GPU Engine` dan `GPU Adapter Memory`. Counter ini tersedia di Windows 10 versi 1709 ke atas. Karena memanggil PowerShell, datanya diperbarui sedikit lebih lambat daripada NVIDIA.
- Total VRAM di jalur AMD/Intel dibaca dari `AdapterRAM`, yang dibatasi 4 GB oleh Windows, jadi bisa tampil lebih kecil dari kapasitas sebenarnya.
- Di jalur NVIDIA, kipas dan daya bisa kosong di beberapa GPU laptop yang tidak mengeksposnya.
- Suhu CPU belum ditampilkan karena Windows tidak menyediakannya lewat API standar.

## Pemecahan masalah

**`cargo build` gagal dengan error pada `sysinfo`.** API `sysinfo` sering berubah antarversi. Proyek ini ditulis untuk `sysinfo 0.32`; pastikan `Cargo.toml` tidak diubah ke versi lain.

**`link.exe not found` atau error linker.** Visual Studio Build Tools dengan komponen C++ belum terpasang.

**GPU tidak terdeteksi.** Pada NVIDIA, pastikan driver terpasang dan `nvidia-smi` berjalan di terminal. Pada AMD/Intel, pastikan PowerShell tersedia dan counter GPU ada: jalankan `Get-Counter '\GPU Engine(*)\Utilization Percentage'` di PowerShell.

**Android tidak bisa membuka halaman.** Cek bahwa kedua perangkat berada di WiFi yang sama (bukan jaringan tamu yang terisolasi), profil jaringan PC adalah Private, aturan firewall sudah ada, dan alamat IP yang dipakai sama dengan yang tampil di terminal. Beberapa browser juga meminta izin akses jaringan lokal; setujui kalau diminta.

**Status dashboard "Terputus".** Server berhenti atau PC tidur. Jalankan ulang programnya; dashboard akan tersambung kembali otomatis.

**Pesan "Gagal bind port".** Port sedang dipakai program lain. Ganti dengan variabel `PORT`.

## Keamanan

Server mendengarkan di `0.0.0.0` tanpa autentikasi, sehingga siapa pun di jaringan yang sama bisa melihat data ini (nama komputer, daftar proses, pemakaian sumber daya). Cukup aman untuk jaringan rumah, tetapi jangan dijalankan di WiFi publik atau dibuka ke internet lewat port forwarding. Untuk membatasi ke PC sendiri, ubah alamat bind di `src/main.rs` dari `[0, 0, 0, 0]` menjadi `[127, 0, 0, 1]`.

## Dependensi

- [axum](https://crates.io/crates/axum) 0.7 (HTTP dan WebSocket)
- [tokio](https://crates.io/crates/tokio) (runtime async)
- [sysinfo](https://crates.io/crates/sysinfo) 0.32 (CPU, memori, jaringan, disk, proses)
- [nvml-wrapper](https://crates.io/crates/nvml-wrapper) 0.10 (GPU NVIDIA)
- [serde_json](https://crates.io/crates/serde_json) (serialisasi JSON)
