# diskclean — Disk Analyzer & Interactive Cleanup CLI (Rust)

Aplikasi CLI berbasis Rust lintas platform untuk memindai seluruh disk fisik secara paralel dengan *progress bar* persentase langsung, menampilkan daftar file/folder berukuran besar beserta *trash*, *cache*, dan *build artifact* lengkap dengan path-nya, meminta input pemilihan dari pengguna (`1,3,5-8`, `all`, `cache`, atau `--checkbox`), memastikan ulang sebelum eksekusi, menghapus item terpilih dengan *progress bar* persentase, lalu melaporkan sisa penyimpanan disk terbaru.

## Dukungan Platform
- **Windows 10 / 11 (x64):** `dist/windows-x64/diskclean.exe` (target `x86_64-pc-windows-msvc`).
- **Semua Distro Linux x86_64:** `dist/linux-x64/diskclean` (kompilasi statis `x86_64-unknown-linux-musl` tanpa ketergantungan versi `glibc`, langsung jalan di **CachyOS**, **Arch**, **Ubuntu**, **Debian**, **Fedora**, **openSUSE**, **Alpine**, **Manjaro**, **Linux Mint**, dll.).

## Fitur Utama
- **Deteksi Disk Otomatis:**
  - **Windows:** Memindai seluruh partisi tetap (`GetLogicalDrives`, `DRIVE_FIXED`, `GetDiskFreeSpaceExW`), seperti `C:\`, `D:\`, dll.
  - **Linux (Semua Distro):** Membaca `/proc/mounts` + `statvfs` untuk `ext4`, `btrfs`, `xfs`, `f2fs`, `zfs`, `ntfs3`, `exfat`, `vfat` dengan deduplikasi subvolume **Btrfs** (`@`, `@home`, `@cache`, `@log`) agar kapasitas tidak terhitung ganda.
- **Deteksi Cache Lintas Distro & Developer:**
  - **Arch / CachyOS / Manjaro:** `/var/cache/pacman/pkg`, `~/.cache/yay`, `~/.cache/paru`.
  - **Debian / Ubuntu / Mint:** `/var/cache/apt/archives`.
  - **Fedora / RHEL / Nobara:** `/var/cache/dnf`, `/var/cache/libdnf5`.
  - **Umum Linux & Windows:** `~/.local/share/Trash`, `$Recycle.Bin`, `~/.cache/*`, `%TEMP%`, `C:\Windows\Temp`, `SoftwareDistribution\Download`, browser caches, Flatpak `~/.var/app`, serta *build artifact* (`target/` Cargo, `node_modules/`, `.next/`, `.venv/`, `__pycache__/`, `.gradle/`, `vendor/`).
- **Progress Bar Persentase Real-Time:**
  - Menampilkan persentase (`0%–100%`) beserta ukuran terbaca/total dan path aktif baik saat **pemindaian disk** maupun saat **penghapusan file/folder**.
- **Keamanan & Konfirmasi Ganda:**
  - Memblokir direktori inti OS (`C:\Windows`, `Program Files`, `/usr`, `/boot`, `/etc`, `/.snapshots`, dll.) serta folder biner aktif di `PATH`/`SDK`, dan melewati *symlink* / *junction* / batas mount lain.
  - Konfirmasi kedua wajib sebelum penghapusan (`HAPUS` saat memuat file/folder data permanen, `[y/N]` untuk cache).

## Cara Menggunakan

### Windows 10 / 11
```powershell
.\dist\windows-x64\diskclean.exe
.\dist\windows-x64\diskclean.exe -a --min-mb 100
.\dist\windows-x64\diskclean.exe -d C: --dry-run
```

### Semua Distro Linux x86_64 (CachyOS, Ubuntu, Fedora, Debian, Arch, dll.)
Salin biner `dist/linux-x64/diskclean` ke Linux, lalu beri izin eksekusi:
```bash
chmod +x ./diskclean
./diskclean
# Pasang secara global ke PATH sistem:
sudo install -m 755 ./diskclean /usr/local/bin/diskclean
# Gunakan sudo bila ingin ikut membersihkan cache paket sistem (/var/cache/pacman/pkg, apt, dnf):
sudo diskclean -d /
```
