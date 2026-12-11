use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static ENV_PROTECTED_PREFIXES: OnceLock<Vec<String>> = OnceLock::new();

fn norm(p: &Path) -> String {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy().replace('/', "\\");
        s.trim_end_matches('\\').to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        let u = p.to_string_lossy().to_string();
        if u == "/" {
            u
        } else {
            u.trim_end_matches('/').to_string()
        }
    }
}

fn active_path_prefixes() -> &'static Vec<String> {
    ENV_PROTECTED_PREFIXES.get_or_init(|| {
        let mut set = HashSet::new();
        if let Some(paths) = std::env::var_os("PATH") {
            for p in std::env::split_paths(&paths) {
                if !p.as_os_str().is_empty() {
                    let s = norm(&p);
                    if s.len() > 3 {
                        set.insert(s);
                    }
                }
            }
        }
        for key in [
            "JAVA_HOME",
            "ANDROID_HOME",
            "ANDROID_SDK_ROOT",
            "FLUTTER_ROOT",
            "GOROOT",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "PYTHONPATH",
        ] {
            if let Some(val) = std::env::var_os(key) {
                let s = norm(Path::new(&val));
                if s.len() > 3 {
                    set.insert(s);
                }
            }
        }
        set.into_iter().collect()
    })
}

/// Returns true if a path points to a critical OS root, system directory, virtual filesystem,
/// or page/swap file that must never be offered for generic deletion.
pub fn is_protected_system_path(path: &Path) -> bool {
    let p = norm(path);

    #[cfg(windows)]
    {
        // Drive roots like "c:" or "c"
        if p.len() <= 2 && p.ends_with(':') {
            return true;
        }
        let critical_exact = [
            "c:\\windows",
            "c:\\program files",
            "c:\\program files (x86)",
            "c:\\users",
            "c:\\programdata",
            "c:\\recovery",
            "c:\\$winreagent",
            "c:\\$recycle.bin",
            "d:\\$recycle.bin",
        ];
        if critical_exact.contains(&p.as_str()) {
            return true;
        }
        if p.starts_with("c:\\$winreagent\\")
            || p.ends_with("\\system volume information")
            || p.ends_with("\\pagefile.sys")
            || p.ends_with("\\hiberfil.sys")
            || p.ends_with("\\swapfile.sys")
            || p.ends_with("\\bootmgr")
            || p.contains("\\windows\\winsxs")
            || p.contains("\\windows\\system32")
            || p.contains("\\windows\\syswow64")
        {
            return true;
        }
        if let Some(home) = dirs_home() {
            let h = norm(&home);
            if p == h
                || p == format!("{}\\appdata", h)
                || p == format!("{}\\appdata\\local", h)
                || p == format!("{}\\appdata\\roaming", h)
                || p == format!("{}\\appdata\\roaming\\npm\\node_modules", h)
            {
                return true;
            }
        }
    }

    #[cfg(not(windows))]
    {
        let exact = [
            "/",
            "/bin",
            "/boot",
            "/efi",
            "/dev",
            "/etc",
            "/home",
            "/lib",
            "/lib64",
            "/mnt",
            "/media",
            "/opt",
            "/proc",
            "/root",
            "/run",
            "/sbin",
            "/srv",
            "/sys",
            "/tmp",
            "/usr",
            "/var",
            "/var/lib",
            "/var/lib/pacman",
            "/.snapshots",
        ];
        if exact.contains(&p.as_str()) {
            return true;
        }
        for prefix in [
            "/proc/",
            "/sys/",
            "/dev/",
            "/run/",
            "/usr/",
            "/boot/",
            "/efi/",
            "/etc/",
            "/bin/",
            "/sbin/",
            "/lib/",
            "/lib64/",
            "/.snapshots/",
            "/var/lib/pacman/",
        ] {
            if p.starts_with(prefix) {
                return true;
            }
        }
        if let Some(home) = dirs_home() {
            let h = norm(&home);
            if p == h
                || p == format!("{}/.local", h)
                || p == format!("{}/.local/share", h)
                || p == format!("{}/.config", h)
            {
                return true;
            }
        }
    }

    false
}

/// Prevent scanning deeply inside critical OS directories during the generic large-file/folder pass.
pub fn should_skip_generic_walk(path: &Path) -> bool {
    let p = norm(path);

    #[cfg(windows)]
    {
        if p == "c:\\windows"
            || p.starts_with("c:\\windows\\")
            || p == "c:\\program files"
            || p.starts_with("c:\\program files\\")
            || p == "c:\\program files (x86)"
            || p.starts_with("c:\\program files (x86)\\")
            || p == "c:\\$winreagent"
            || p.starts_with("c:\\$winreagent\\")
            || p.ends_with("\\system volume information")
            || p.ends_with("\\$recycle.bin")
        {
            return true;
        }
        false
    }

    #[cfg(not(windows))]
    {
        for prefix in [
            "/proc",
            "/sys",
            "/dev",
            "/run",
            "/usr",
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/boot",
            "/efi",
            "/.snapshots",
            "/snap",
        ] {
            if p == prefix || p.starts_with(&format!("{}/", prefix)) {
                return true;
            }
        }
        false
    }
}

/// Returns true if deleting `path` might remove a binary or runtime currently referenced in PATH/SDK env vars.
pub fn touches_active_env_path(path: &Path) -> bool {
    let target = norm(path);
    for env_p in active_path_prefixes() {
        // Ignore broad OS/home dirs; only flag targeted tool/runtime dirs.
        if *env_p == target {
            return true;
        }
        #[cfg(windows)]
        let sep = '\\';
        #[cfg(not(windows))]
        let sep = '/';

        if env_p.starts_with(&format!("{}{}", target, sep)) {
            // `target` is an ancestor of an active PATH dir (e.g. D:\Installer or D:\src\flutter).
            return true;
        }
    }
    false
}

/// Check if a path can be deleted at all by our cleaner.
/// OS trash containers (`$Recycle.Bin`, `~/.local/share/Trash`) are allowed only when
/// emptied by contents rather than unlinking the OS special directory itself.
pub fn is_safe_to_delete(path: &Path, contents_only: bool) -> Result<(), String> {
    if contents_only {
        let low = norm(path);
        #[cfg(windows)]
        if low.ends_with("\\$recycle.bin") {
            return Ok(());
        }
        #[cfg(not(windows))]
        if low.ends_with("/.local/share/trash") {
            return Ok(());
        }
    }
    if is_protected_system_path(path) {
        return Err(format!(
            "Diblokir demi keamanan: '{}' termasuk direktori/file sistem inti.",
            path.display()
        ));
    }
    if touches_active_env_path(path) {
        return Err(format!(
            "Diblokir demi keamanan: '{}' berisi biner aktif yang terdaftar pada PATH/SDK sistem.",
            path.display()
        ));
    }
    Ok(())
}

pub fn dirs_home() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

pub fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_protected_paths() {
        #[cfg(windows)]
        {
            assert!(is_protected_system_path(Path::new("C:\\")));
            assert!(is_protected_system_path(Path::new("C:\\Windows")));
            assert!(is_protected_system_path(Path::new("C:\\Windows\\System32")));
            assert!(is_protected_system_path(Path::new("C:\\Program Files")));
            assert!(!is_protected_system_path(Path::new(
                "D:\\Projek Web\\foo\\target"
            )));
            assert!(!is_protected_system_path(Path::new("C:\\Windows\\Temp")));
        }
        #[cfg(not(windows))]
        {
            assert!(is_protected_system_path(Path::new("/")));
            assert!(is_protected_system_path(Path::new("/usr")));
            assert!(is_protected_system_path(Path::new("/usr/bin")));
            assert!(is_protected_system_path(Path::new("/.snapshots")));
            assert!(!is_protected_system_path(Path::new(
                "/var/cache/pacman/pkg"
            )));
        }
    }
}
