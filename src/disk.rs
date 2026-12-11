use crate::model::DiskInfo;
use std::path::Path;

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
        FOF_NORECURSEREPARSE, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW,
    };

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsString::from(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn list_disks() -> Vec<DiskInfo> {
        let mask = unsafe { GetLogicalDrives() };
        let mut disks = Vec::new();
        for bit in 0..26u32 {
            if (mask & (1 << bit)) == 0 {
                continue;
            }
            let letter = (b'A' + bit as u8) as char;
            let root = format!("{}:\\", letter);
            let wide_root = to_wide_null(&root);

            let dtype = unsafe { GetDriveTypeW(wide_root.as_ptr()) };
            if dtype != DRIVE_FIXED {
                continue;
            }

            let mut avail_caller: u64 = 0;
            let mut total: u64 = 0;
            let mut free_total: u64 = 0;
            let ok = unsafe {
                GetDiskFreeSpaceExW(
                    wide_root.as_ptr(),
                    &mut avail_caller,
                    &mut total,
                    &mut free_total,
                )
            };
            if ok == 0 || total == 0 {
                continue;
            }

            let mut vol_name = [0u16; 260];
            let mut fs_name = [0u16; 64];
            let vol_ok = unsafe {
                GetVolumeInformationW(
                    wide_root.as_ptr(),
                    vol_name.as_mut_ptr(),
                    vol_name.len() as u32,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    fs_name.as_mut_ptr(),
                    fs_name.len() as u32,
                )
            };

            let (label, fs_type) = if vol_ok != 0 {
                let vlen = vol_name.iter().position(|&c| c == 0).unwrap_or(0);
                let flen = fs_name.iter().position(|&c| c == 0).unwrap_or(0);
                let v = OsString::from_wide(&vol_name[..vlen])
                    .to_string_lossy()
                    .trim()
                    .to_string();
                let f = OsString::from_wide(&fs_name[..flen])
                    .to_string_lossy()
                    .trim()
                    .to_string();
                let lbl = if v.is_empty() {
                    format!("Local Disk ({}:)", letter)
                } else {
                    format!("{} ({}:)", v, letter)
                };
                (lbl, if f.is_empty() { "NTFS".into() } else { f })
            } else {
                (format!("Local Disk ({}:)", letter), "NTFS".into())
            };

            disks.push(DiskInfo {
                label,
                mount_point: PathBuf::from(&root),
                fs_type,
                total_bytes: total,
                available_bytes: avail_caller,
            });
        }
        disks
    }

    pub fn query_disk_space(mount: &Path) -> Option<(u64, u64)> {
        let mut s = mount.to_string_lossy().to_string();
        if !s.ends_with('\\') {
            s.push('\\');
        }
        let wide = to_wide_null(&s);
        let mut avail: u64 = 0;
        let mut total: u64 = 0;
        let mut free_total: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free_total)
        };
        if ok == 0 {
            None
        } else {
            Some((total, avail))
        }
    }

    pub fn move_to_trash(path: &Path) -> Result<(), String> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        wide.push(0); // SHFileOperation requires double null terminator

        let mut op = SHFILEOPSTRUCTW {
            hwnd: std::ptr::null_mut(),
            wFunc: FO_DELETE,
            pFrom: wide.as_ptr(),
            pTo: std::ptr::null(),
            fFlags: (FOF_ALLOWUNDO
                | FOF_NOCONFIRMATION
                | FOF_NOERRORUI
                | FOF_SILENT
                | FOF_NORECURSEREPARSE) as u16,
            fAnyOperationsAborted: 0,
            hNameMappings: std::ptr::null_mut(),
            lpszProgressTitle: std::ptr::null(),
        };

        let res = unsafe { SHFileOperationW(&mut op) };
        if res == 0 && op.fAnyOperationsAborted == 0 {
            Ok(())
        } else {
            Err(format!(
                "SHFileOperationW gagal memindahkan '{}' ke Recycle Bin (kode {}).",
                path.display(),
                res
            ))
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::collections::HashSet;
    use std::ffi::CString;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    const REAL_FS: &[&str] = &[
        "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "zfs", "ntfs", "ntfs3", "exfat", "vfat",
        "fuseblk",
    ];

    fn unescape_mount_path(raw: &str) -> String {
        raw.replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\")
    }

    pub fn all_physical_mount_points() -> Vec<PathBuf> {
        let Ok(content) = fs::read_to_string("/proc/mounts") else {
            return vec![PathBuf::from("/")];
        };
        let mut out = Vec::new();
        for line in content.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 3 {
                continue;
            }
            let mp = PathBuf::from(unescape_mount_path(cols[1]));
            let fs_type = cols[2];
            if REAL_FS.contains(&fs_type) {
                out.push(mp);
            }
        }
        out
    }

    pub fn list_disks() -> Vec<DiskInfo> {
        let Ok(content) = fs::read_to_string("/proc/mounts") else {
            if let Some((total, avail)) = query_disk_space(Path::new("/")) {
                return vec![DiskInfo {
                    label: "Root (/)".into(),
                    mount_point: PathBuf::from("/"),
                    fs_type: "linux".into(),
                    total_bytes: total,
                    available_bytes: avail,
                }];
            }
            return Vec::new();
        };

        let mut seen_devices = HashSet::new();
        let mut seen_mounts = HashSet::new();
        let mut disks = Vec::new();

        for line in content.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 3 {
                continue;
            }
            let device = cols[0];
            let mount_str = unescape_mount_path(cols[1]);
            let fs_type = cols[2];

            if !REAL_FS.contains(&fs_type) {
                continue;
            }
            if matches!(
                mount_str.as_str(),
                "/boot" | "/boot/efi" | "/efi" | "/.snapshots"
            ) || mount_str.starts_with("/.snapshots/")
                || mount_str.starts_with("/run/")
                || mount_str.starts_with("/snap/")
            {
                continue;
            }

            // Avoid listing multiple Btrfs subvolumes (e.g. @, @home, @cache on CachyOS)
            // as separate disks with identical storage pool capacity.
            if !seen_devices.insert(device.to_string()) || !seen_mounts.insert(mount_str.clone()) {
                continue;
            }

            let mount_path = PathBuf::from(&mount_str);
            let Some((total, avail)) = query_disk_space(&mount_path) else {
                continue;
            };
            if total == 0 {
                continue;
            }

            let dev_name = Path::new(device)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| device.to_string());

            let label = if mount_str == "/" {
                format!("Root System ({})", dev_name)
            } else {
                let name = mount_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| mount_str.clone());
                format!("{} ({})", name, dev_name)
            };

            disks.push(DiskInfo {
                label,
                mount_point: mount_path,
                fs_type: fs_type.to_string(),
                total_bytes: total,
                available_bytes: avail,
            });
        }

        disks
    }

    pub fn query_disk_space(mount: &Path) -> Option<(u64, u64)> {
        let c_path = CString::new(mount.as_os_str().as_bytes()).ok()?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
        if rc != 0 {
            return None;
        }
        let block_size = if stat.f_frsize > 0 {
            stat.f_frsize as u64
        } else {
            stat.f_bsize as u64
        };
        let total = (stat.f_blocks as u64).saturating_mul(block_size);
        let avail = (stat.f_bavail as u64).saturating_mul(block_size);
        Some((total, avail))
    }

    pub fn move_to_trash(path: &Path) -> Result<(), String> {
        let trash_root = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .ok_or_else(|| "Variabel HOME/XDG_DATA_HOME tidak ditemukan.".to_string())?
            .join("Trash");

        let files_dir = trash_root.join("files");
        let info_dir = trash_root.join("info");
        fs::create_dir_all(&files_dir).map_err(|e| format!("Gagal membuat dir Trash: {}", e))?;
        fs::create_dir_all(&info_dir).map_err(|e| format!("Gagal membuat info Trash: {}", e))?;

        let orig_name = path
            .file_name()
            .ok_or_else(|| format!("Nama file tidak valid: {}", path.display()))?
            .to_string_lossy()
            .to_string();

        let mut target_name = orig_name.clone();
        let mut counter = 1u32;
        while files_dir.join(&target_name).exists()
            || info_dir.join(format!("{}.trashinfo", target_name)).exists()
        {
            target_name = format!("{}.{}", orig_name, counter);
            counter += 1;
        }

        let dest = files_dir.join(&target_name);
        let info_path = info_dir.join(format!("{}.trashinfo", target_name));
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let canonical_src = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let info_content = format!(
            "[Trash Info]\nPath={}\nDeletionDate=epoch-{}\n",
            canonical_src.display(),
            secs
        );
        fs::write(&info_path, info_content)
            .map_err(|e| format!("Gagal menulis metadata .trashinfo: {}", e))?;

        if let Err(err) = fs::rename(path, &dest) {
            let _ = fs::remove_file(&info_path);
            return Err(format!(
                "Gagal memindahkan '{}' ke Trash (kemungkinan lintas partisi): {}",
                path.display(),
                err
            ));
        }

        Ok(())
    }
}

pub fn list_disks() -> Vec<DiskInfo> {
    platform::list_disks()
}

pub fn query_disk_space(mount: &Path) -> Option<(u64, u64)> {
    platform::query_disk_space(mount)
}

pub fn move_to_trash(path: &Path) -> Result<(), String> {
    platform::move_to_trash(path)
}

#[cfg(unix)]
pub fn all_physical_mount_points() -> Vec<std::path::PathBuf> {
    platform::all_physical_mount_points()
}
