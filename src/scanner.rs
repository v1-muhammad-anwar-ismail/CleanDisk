use crate::model::{days_ago, Category, DiskInfo, SafetyHint, ScanCandidate};
use crate::safety::{
    dirs_home, is_protected_system_path, is_symlink_or_reparse, should_skip_generic_walk,
    touches_active_env_path,
};
use indicatif::ProgressBar;
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

pub struct ScanReport {
    pub candidates: Vec<ScanCandidate>,
    pub skipped_inaccessible: u64,
}

#[derive(Default)]
struct WalkAcc {
    large_files: Vec<ScanCandidate>,
    build_dirs: Vec<ScanCandidate>,
    installer_files: Vec<ScanCandidate>,
    heavy_folders: Vec<ScanCandidate>,
}

struct ScanProgressTracker {
    scanned_bytes: AtomicU64,
    total_expected_bytes: u64,
    current_label: Mutex<String>,
    done: AtomicBool,
}

impl ScanProgressTracker {
    fn new(total_expected_bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            scanned_bytes: AtomicU64::new(0),
            total_expected_bytes: total_expected_bytes.max(1),
            current_label: Mutex::new(String::from("Menyiapkan pemindaian...")),
            done: AtomicBool::new(false),
        })
    }

    fn add_bytes(&self, bytes: u64) {
        self.scanned_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    fn set_dir(&self, path: &Path) {
        if let Ok(mut g) = self.current_label.try_lock() {
            *g = path.display().to_string();
        }
    }
}

#[cfg(windows)]
fn normalize_key(p: &Path) -> String {
    p.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

#[cfg(not(windows))]
fn normalize_key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('/').to_string()
}

fn entry_fast_meta(entry: &fs::DirEntry) -> Option<fs::Metadata> {
    // On Windows, DirEntry::file_type() and DirEntry::metadata() read directly from
    // WIN32_FIND_DATAW without issuing an extra CreateFile syscall per entry.
    let ftype = entry.file_type().ok()?;
    if ftype.is_symlink() {
        return None;
    }
    let meta = entry.metadata().ok()?;
    if is_symlink_or_reparse(&meta) {
        return None;
    }
    Some(meta)
}

fn measure_dir(
    path: &Path,
    skipped_counter: &AtomicU64,
    tracker: &ScanProgressTracker,
) -> (u64, u64, Option<SystemTime>) {
    tracker.set_dir(path);
    let Ok(root_entries) = fs::read_dir(path) else {
        skipped_counter.fetch_add(1, Ordering::Relaxed);
        return (0, 0, None);
    };

    let mut total_bytes = 0u64;
    let mut file_count = 0u64;
    let mut latest_mod: Option<SystemTime> =
        fs::symlink_metadata(path).ok().and_then(|m| m.modified().ok());
    let mut top_subdirs = Vec::new();

    for entry in root_entries {
        let Ok(entry) = entry else {
            skipped_counter.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let Some(meta) = entry_fast_meta(&entry) else {
            continue;
        };
        if let Ok(mtime) = meta.modified() {
            if latest_mod.map_or(true, |cur| mtime > cur) {
                latest_mod = Some(mtime);
            }
        }
        if meta.is_dir() {
            top_subdirs.push(entry.path());
        } else if meta.is_file() {
            let len = meta.len();
            total_bytes = total_bytes.saturating_add(len);
            tracker.add_bytes(len);
            file_count += 1;
        }
    }

    let sub_results: Vec<(u64, u64, Option<SystemTime>)> = top_subdirs
        .par_iter()
        .map(|sub| {
            let mut stack = vec![sub.to_path_buf()];
            let mut sb = 0u64;
            let mut sf = 0u64;
            let mut sm: Option<SystemTime> = None;
            while let Some(dir) = stack.pop() {
                tracker.set_dir(&dir);
                let Ok(entries) = fs::read_dir(&dir) else {
                    skipped_counter.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                for entry in entries {
                    let Ok(entry) = entry else {
                        skipped_counter.fetch_add(1, Ordering::Relaxed);
                        continue;
                    };
                    let Some(meta) = entry_fast_meta(&entry) else {
                        continue;
                    };
                    if let Ok(mtime) = meta.modified() {
                        if sm.map_or(true, |cur| mtime > cur) {
                            sm = Some(mtime);
                        }
                    }
                    if meta.is_dir() {
                        stack.push(entry.path());
                    } else if meta.is_file() {
                        let len = meta.len();
                        sb = sb.saturating_add(len);
                        tracker.add_bytes(len);
                        sf += 1;
                    }
                }
            }
            (sb, sf, sm)
        })
        .collect();

    for (sb, sf, sm) in sub_results {
        total_bytes = total_bytes.saturating_add(sb);
        file_count += sf;
        if let Some(m) = sm {
            if latest_mod.map_or(true, |cur| m > cur) {
                latest_mod = Some(m);
            }
        }
    }
    (total_bytes, file_count, latest_mod)
}

fn is_build_artifact_dir_name(name: &str) -> Option<&'static str> {
    match name {
        "node_modules" => Some("Dependensi Node.js (dapat npm install ulang)"),
        "target" => Some("Build cache Rust / Cargo (dapat cargo build ulang)"),
        ".next" => Some("Build cache Next.js"),
        ".nuxt" => Some("Build cache Nuxt.js"),
        ".venv" | "venv" => Some("Virtual environment Python"),
        "__pycache__" => Some("Bytecode cache Python"),
        ".gradle" => Some("Cache lokal Gradle"),
        "vendor" => Some("Dependensi Composer / Go vendor"),
        _ => None,
    }
}

fn is_target_rust_project(dir: &Path) -> bool {
    dir.file_name().and_then(|n| n.to_str()) == Some("target")
        && dir.parent().map_or(false, |p| p.join("Cargo.toml").exists())
}

fn is_installer_or_archive_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        ext.as_str(),
        "msi" | "iso" | "img" | "gz" | "xz" | "rar" | "7z" | "zip" | "cab" | "deb" | "rpm" | "pkg" | "appimage"
    ) {
        return true;
    }
    if ext == "exe" {
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        return fname.contains("setup")
            || fname.contains("install")
            || fname.contains("redist")
            || fname.contains("portable");
    }
    false
}

struct KnownSpot {
    path: PathBuf,
    category: Category,
    note: &'static str,
}

fn known_spots_for_disk(disk_root: &Path) -> Vec<KnownSpot> {
    let mut spots = Vec::new();

    #[cfg(windows)]
    {
        let disk_key = normalize_key(disk_root);
        let drive_letter = disk_key.chars().next().unwrap_or('c');
        spots.push(KnownSpot {
            path: disk_root.join("$Recycle.Bin"),
            category: Category::Trash,
            note: "Isi Recycle Bin pada partisi ini",
        });

        if drive_letter == 'c' {
            spots.push(KnownSpot {
                path: PathBuf::from(r"C:\Windows\Temp"),
                category: Category::Cache,
                note: "File sementara Windows (Windows\\Temp)",
            });
            spots.push(KnownSpot {
                path: PathBuf::from(r"C:\Windows\SoftwareDistribution\Download"),
                category: Category::Cache,
                note: "Cache download Windows Update",
            });
            spots.push(KnownSpot {
                path: PathBuf::from(r"C:\ProgramData\Microsoft\Windows\WER\ReportArchive"),
                category: Category::Cache,
                note: "Laporan error Windows lama (WER)",
            });
        }

        if let Some(home) = dirs_home() {
            if normalize_key(&home).starts_with(&disk_key) {
                let candidates = [
                    (home.join(r"AppData\Local\Temp"), Category::Cache, "User Temp (%TEMP%)"),
                    (home.join(r"AppData\Local\CrashDumps"), Category::Cache, "File CrashDump aplikasi"),
                    (home.join(r"AppData\Local\pip\cache"), Category::Cache, "Cache paket Python pip"),
                    (home.join(r"AppData\Local\uv\cache"), Category::Cache, "Cache paket Python uv"),
                    (home.join(r"AppData\Local\npm-cache"), Category::Cache, "Cache paket npm"),
                    (home.join(r"AppData\Local\pnpm\store"), Category::Cache, "Store cache pnpm"),
                    (home.join(r"AppData\Local\Yarn\Cache"), Category::Cache, "Cache paket Yarn"),
                    (home.join(r"AppData\Local\go-build"), Category::Cache, "Cache kompilasi Go"),
                    (home.join(r".cargo\registry\cache"), Category::Cache, "Arsip crate Cargo terunduh"),
                    (home.join(r".gradle\caches"), Category::Cache, "Cache library Gradle Android/Java"),
                    (home.join(r".cache\huggingface"), Category::Cache, "Cache model HuggingFace"),
                    (
                        home.join(r"AppData\Local\Google\Chrome\User Data\Default\Cache"),
                        Category::Cache,
                        "Cache browser Google Chrome",
                    ),
                    (
                        home.join(r"AppData\Local\Microsoft\Edge\User Data\Default\Cache"),
                        Category::Cache,
                        "Cache browser Microsoft Edge",
                    ),
                    (
                        home.join(r"AppData\Local\D3DSCache"),
                        Category::Cache,
                        "Shader cache Direct3D (otomatis dibuat ulang)",
                    ),
                    (
                        home.join(r"AppData\Local\NVIDIA\DXCache"),
                        Category::Cache,
                        "Shader cache NVIDIA DirectX",
                    ),
                ];
                for (p, cat, note) in candidates {
                    spots.push(KnownSpot {
                        path: p,
                        category: cat,
                        note,
                    });
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        if disk_root == Path::new("/") {
            // Distro package & system caches across Arch/CachyOS, Debian/Ubuntu, Fedora/RHEL, Snap, Flatpak
            spots.push(KnownSpot {
                path: PathBuf::from("/var/cache/pacman/pkg"),
                category: Category::Cache,
                note: "Cache paket Pacman Arch / CachyOS / Manjaro",
            });
            spots.push(KnownSpot {
                path: PathBuf::from("/var/cache/apt/archives"),
                category: Category::Cache,
                note: "Cache paket APT Debian / Ubuntu / Mint",
            });
            spots.push(KnownSpot {
                path: PathBuf::from("/var/cache/dnf"),
                category: Category::Cache,
                note: "Cache paket DNF Fedora / RHEL / Nobara",
            });
            spots.push(KnownSpot {
                path: PathBuf::from("/var/cache/libdnf5"),
                category: Category::Cache,
                note: "Cache paket DNF5 Fedora",
            });
            spots.push(KnownSpot {
                path: PathBuf::from("/var/log/journal"),
                category: Category::Cache,
                note: "Log systemd journald (atau vacuum via journalctl)",
            });
            spots.push(KnownSpot {
                path: PathBuf::from("/var/tmp"),
                category: Category::Cache,
                note: "File sementara sistem /var/tmp",
            });
            spots.push(KnownSpot {
                path: PathBuf::from("/tmp"),
                category: Category::Cache,
                note: "File sementara /tmp",
            });
        }

        if let Some(home) = dirs_home() {
            let candidates = [
                (home.join(".local/share/Trash"), Category::Trash, "Tong sampah user (FreeDesktop Trash)"),
                (home.join(".cache/yay"), Category::Cache, "Cache build AUR helper yay"),
                (home.join(".cache/paru"), Category::Cache, "Cache build AUR helper paru"),
                (home.join(".cache/pip"), Category::Cache, "Cache paket Python pip"),
                (home.join(".cache/uv"), Category::Cache, "Cache paket Python uv"),
                (home.join(".cache/go-build"), Category::Cache, "Cache build compiler Go"),
                (home.join(".cache/thumbnails"), Category::Cache, "Cache thumbnail file manager"),
                (home.join(".cache/mozilla"), Category::Cache, "Cache browser Firefox"),
                (home.join(".cache/google-chrome"), Category::Cache, "Cache browser Chrome"),
                (home.join(".cache/chromium"), Category::Cache, "Cache browser Chromium"),
                (home.join(".cache/BraveSoftware"), Category::Cache, "Cache browser Brave"),
                (home.join(".cache/huggingface"), Category::Cache, "Cache model HuggingFace"),
                (home.join(".npm"), Category::Cache, "Cache paket npm"),
                (home.join(".local/share/pnpm/store"), Category::Cache, "Store paket pnpm"),
                (home.join(".cargo/registry/cache"), Category::Cache, "Arsip crate Cargo terunduh"),
                (home.join(".gradle/caches"), Category::Cache, "Cache build Gradle"),
                (home.join(".var/app"), Category::Cache, "Data & cache sandbox aplikasi Flatpak (~/.var/app)"),
            ];
            for (p, cat, note) in candidates {
                spots.push(KnownSpot {
                    path: p,
                    category: cat,
                    note,
                });
            }
        }
    }

    spots
}

#[cfg(unix)]
fn other_mount_keys(disk_root: &Path) -> HashSet<String> {
    let target_key = normalize_key(disk_root);
    crate::disk::all_physical_mount_points()
        .into_iter()
        .map(|p| normalize_key(&p))
        .filter(|k| k != &target_key)
        .collect()
}

#[cfg(windows)]
fn other_mount_keys(_disk_root: &Path) -> HashSet<String> {
    HashSet::new()
}

/// Returns `(total_bytes_here, total_files_here, reported_build_bytes_inside)`
#[allow(clippy::too_many_arguments)]
fn walk_dir_recursive(
    dir: &Path,
    depth: usize,
    min_bytes: u64,
    known_cache_keys: &HashSet<String>,
    skip_mounts: &HashSet<String>,
    acc: &Mutex<WalkAcc>,
    skipped_counter: &AtomicU64,
    tracker: &ScanProgressTracker,
) -> (u64, u64, u64) {
    let key = normalize_key(dir);
    if known_cache_keys.contains(&key) {
        return (0, 0, 0);
    }
    if depth > 0 && skip_mounts.contains(&key) {
        return (0, 0, 0);
    }
    if should_skip_generic_walk(dir) {
        return (0, 0, 0);
    }
    if depth <= 3 {
        tracker.set_dir(dir);
    }

    if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
        if name == "target" && !is_target_rust_project(dir) {
            // Avoid falsely flagging unrelated "target" folders in app assets/games.
        } else if let Some(note) = is_build_artifact_dir_name(name) {
            let (bytes, files, mtime) = measure_dir(dir, skipped_counter, tracker);
            let mut reported = 0u64;
            if bytes >= min_bytes / 2 && !is_protected_system_path(dir) {
                reported = bytes;
                let mut guard = acc.lock().unwrap();
                guard.build_dirs.push(ScanCandidate {
                    path: dir.to_path_buf(),
                    size_bytes: bytes,
                    file_count: files,
                    is_dir: true,
                    category: Category::BuildArtifact,
                    safety: SafetyHint::SafeCache,
                    note: note.to_string(),
                    modified_days_ago: days_ago(mtime),
                });
            }
            return (bytes, files, reported);
        }
    }

    let Ok(entries) = fs::read_dir(dir) else {
        skipped_counter.fetch_add(1, Ordering::Relaxed);
        return (0, 0, 0);
    };

    let mut direct_files = Vec::new();
    let mut subdirs = Vec::new();
    let mut self_bytes = 0u64;
    let mut self_large_bytes = 0u64;
    let mut self_count = 0u64;
    let mut latest_mod: Option<SystemTime> = None;

    for entry in entries {
        let Ok(entry) = entry else {
            skipped_counter.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let Some(meta) = entry_fast_meta(&entry) else {
            continue;
        };
        if let Ok(mtime) = meta.modified() {
            if latest_mod.map_or(true, |cur| mtime > cur) {
                latest_mod = Some(mtime);
            }
        }
        let path = entry.path();
        if meta.is_dir() {
            subdirs.push(path);
        } else if meta.is_file() {
            let len = meta.len();
            self_bytes = self_bytes.saturating_add(len);
            tracker.add_bytes(len);
            self_count += 1;
            if len >= min_bytes && !is_protected_system_path(&path) && !touches_active_env_path(&path) {
                self_large_bytes = self_large_bytes.saturating_add(len);
                direct_files.push((path, len, meta.modified().ok()));
            }
        }
    }

    let direct_large_count = direct_files.len();
    if !direct_files.is_empty() {
        let mut guard = acc.lock().unwrap();
        for (fp, len, mtime) in direct_files {
            let is_inst = is_installer_or_archive_file(&fp);
            guard.large_files.push(ScanCandidate {
                path: fp,
                size_bytes: len,
                file_count: 1,
                is_dir: false,
                category: if is_inst {
                    Category::InstallerArchive
                } else {
                    Category::LargeFile
                },
                safety: SafetyHint::ReviewNeeded,
                note: if is_inst {
                    "Arsip / installer besar"
                } else {
                    "File individu berukuran besar"
                }
                .to_string(),
                modified_days_ago: days_ago(mtime),
            });
        }
    }

    let child_totals: Vec<(u64, u64, u64)> = if depth <= 2 && subdirs.len() > 1 {
        subdirs
            .par_iter()
            .map(|sd| {
                walk_dir_recursive(
                    sd,
                    depth + 1,
                    min_bytes,
                    known_cache_keys,
                    skip_mounts,
                    acc,
                    skipped_counter,
                    tracker,
                )
            })
            .collect()
    } else {
        subdirs
            .iter()
            .map(|sd| {
                walk_dir_recursive(
                    sd,
                    depth + 1,
                    min_bytes,
                    known_cache_keys,
                    skip_mounts,
                    acc,
                    skipped_counter,
                    tracker,
                )
            })
            .collect()
    };

    let mut total_bytes = self_bytes;
    let mut total_files = self_count;
    let mut build_bytes = 0u64;
    for (cb, cf, bb) in child_totals {
        total_bytes = total_bytes.saturating_add(cb);
        total_files = total_files.saturating_add(cf);
        build_bytes = build_bytes.saturating_add(bb);
    }

    let folder_threshold = min_bytes.saturating_mul(5).max(500 * 1024 * 1024);
    let effective_non_build = total_bytes.saturating_sub(build_bytes);
    let non_large_here = effective_non_build.saturating_sub(self_large_bytes);
    if depth >= 2
        && effective_non_build >= folder_threshold
        && (direct_large_count >= 2 || non_large_here >= min_bytes)
        && !is_protected_system_path(dir)
        && !touches_active_env_path(dir)
        && (self_bytes >= min_bytes || subdirs.is_empty() || depth <= 4)
    {
        let mut guard = acc.lock().unwrap();
        guard.heavy_folders.push(ScanCandidate {
            path: dir.to_path_buf(),
            size_bytes: effective_non_build,
            file_count: total_files,
            is_dir: true,
            category: Category::LargeFolder,
            safety: SafetyHint::ReviewNeeded,
            note: "Folder berukuran besar".to_string(),
            modified_days_ago: days_ago(latest_mod),
        });
    }

    (total_bytes, total_files, build_bytes)
}

pub fn scan_disks(disks: &[DiskInfo], min_bytes: u64, top_n: usize, pb: &ProgressBar) -> ScanReport {
    let total_used_bytes: u64 = disks.iter().map(|d| d.used_bytes()).sum::<u64>().max(1);
    pb.set_length(total_used_bytes);
    pb.set_position(0);

    let tracker = ScanProgressTracker::new(total_used_bytes);
    let ticker_tracker = Arc::clone(&tracker);
    let ticker_pb = pb.clone();

    let ticker_handle = thread::spawn(move || {
        let cap_99 = ticker_tracker.total_expected_bytes.saturating_mul(99) / 100;
        while !ticker_tracker.done.load(Ordering::Relaxed) {
            let cur = ticker_tracker.scanned_bytes.load(Ordering::Relaxed);
            ticker_pb.set_position(cur.min(cap_99));
            if let Ok(lbl) = ticker_tracker.current_label.lock() {
                ticker_pb.set_message(lbl.clone());
            }
            thread::sleep(Duration::from_millis(80));
        }
    });

    let mut all_candidates = Vec::new();
    let skipped_counter = AtomicU64::new(0);
    let mut seen_known_paths = HashSet::new();

    for disk in disks {
        let mut known_keys_for_walk = HashSet::new();
        let spots = known_spots_for_disk(&disk.mount_point);

        // Run known-spot scans in parallel as well (huge speedup on Windows\SoftwareDistribution\Download!)
        let mut prepared_spots = Vec::new();
        for spot in spots {
            let key = normalize_key(&spot.path);
            if !spot.path.exists() || !seen_known_paths.insert(key.clone()) {
                continue;
            }
            known_keys_for_walk.insert(key);
            prepared_spots.push(spot);
        }

        let spot_candidates: Vec<ScanCandidate> = prepared_spots
            .into_par_iter()
            .filter_map(|spot| {
                let (bytes, files, mtime) = measure_dir(&spot.path, &skipped_counter, &tracker);
                if bytes >= 1024 * 1024 && files > 0 {
                    Some(ScanCandidate {
                        path: spot.path,
                        size_bytes: bytes,
                        file_count: files,
                        is_dir: true,
                        category: spot.category,
                        safety: SafetyHint::SafeCache,
                        note: spot.note.to_string(),
                        modified_days_ago: days_ago(mtime),
                    })
                } else {
                    None
                }
            })
            .collect();
        all_candidates.extend(spot_candidates);

        let skip_mounts = other_mount_keys(&disk.mount_point);
        let acc = Mutex::new(WalkAcc::default());
        walk_dir_recursive(
            &disk.mount_point,
            0,
            min_bytes,
            &known_keys_for_walk,
            &skip_mounts,
            &acc,
            &skipped_counter,
            &tracker,
        );

        let mut walk_res = acc.into_inner().unwrap();
        all_candidates.append(&mut walk_res.build_dirs);
        all_candidates.append(&mut walk_res.installer_files);
        all_candidates.append(&mut walk_res.large_files);

        walk_res.heavy_folders.sort_by(|a, b| {
            b.path
                .components()
                .count()
                .cmp(&a.path.components().count())
                .then(b.size_bytes.cmp(&a.size_bytes))
        });

        let mut kept_folders: Vec<ScanCandidate> = Vec::new();
        for cand in walk_res.heavy_folders {
            let cand_key = normalize_key(&cand.path);
            let has_covered_child = kept_folders.iter().any(|k| {
                let k_str = normalize_key(&k.path);
                k_str != cand_key
                    && (k_str.starts_with(&format!("{}\\", cand_key))
                        || k_str.starts_with(&format!("{}/", cand_key)))
                    && k.size_bytes * 10 >= cand.size_bytes * 6
            });
            if !has_covered_child {
                kept_folders.push(cand);
            }
        }
        all_candidates.extend(kept_folders.into_iter().take(12));
    }

    tracker.done.store(true, Ordering::Relaxed);
    let _ = ticker_handle.join();
    pb.set_position(total_used_bytes);
    pb.finish_and_clear();

    all_candidates.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
    all_candidates.truncate(top_n);

    ScanReport {
        candidates: all_candidates,
        skipped_inaccessible: skipped_counter.load(Ordering::Relaxed),
    }
}
