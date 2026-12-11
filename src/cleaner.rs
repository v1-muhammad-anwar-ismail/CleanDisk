use crate::disk;
use crate::model::{Category, DeleteMode, ScanCandidate};
use crate::safety::is_safe_to_delete;
use indicatif::ProgressBar;
use std::fs;
use std::path::Path;

#[derive(Debug)]
pub struct DeleteResult {
    pub path: std::path::PathBuf,
    pub expected_bytes: u64,
    pub succeeded: bool,
    pub error_message: Option<String>,
}

fn is_contents_only_container(cand: &ScanCandidate) -> bool {
    if !cand.is_dir {
        return false;
    }
    let name = cand
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    cand.category == Category::Trash
        || matches!(name.as_str(), "$recycle.bin" | "temp" | "tmp" | "trash" | "download")
}

#[cfg(windows)]
fn clear_readonly_if_needed(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

#[cfg(not(windows))]
fn clear_readonly_if_needed(_path: &Path) {}

fn remove_dir_robust(
    dir: &Path,
    clear_contents_only: bool,
    pb: Option<&ProgressBar>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("Gagal membaca '{}': {}", dir.display(), e))?;
    let mut errors = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        clear_readonly_if_needed(&path);
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() && !meta.file_type().is_symlink() {
            if let Err(e) = remove_dir_robust(&path, false, pb) {
                errors.push(e);
            }
        } else {
            let file_len = meta.len();
            if let Err(e) = fs::remove_file(&path) {
                errors.push(format!("{}: {}", path.display(), e));
            } else if let Some(bar) = pb {
                bar.inc(file_len);
            }
        }
    }
    if !clear_contents_only {
        clear_readonly_if_needed(dir);
        if let Err(e) = fs::remove_dir(dir) {
            errors.push(format!("{}: {}", dir.display(), e));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.into_iter().take(2).collect::<Vec<_>>().join(" | "))
    }
}

pub fn execute_cleanup(
    selected: &[&ScanCandidate],
    mode: DeleteMode,
    dry_run: bool,
    pb: Option<&ProgressBar>,
) -> Vec<DeleteResult> {
    let total_bytes: u64 = selected.iter().map(|c| c.size_bytes).sum::<u64>().max(1);
    if let Some(bar) = pb {
        bar.set_length(total_bytes);
        bar.set_position(0);
    }

    let mut results = Vec::with_capacity(selected.len());
    let total_items = selected.len();

    for (idx, &cand) in selected.iter().enumerate() {
        if let Some(bar) = pb {
            bar.set_message(format!("[{}/{}] {}", idx + 1, total_items, cand.path.display()));
        }

        let contents_only = is_contents_only_container(cand);
        if let Err(reason) = is_safe_to_delete(&cand.path, contents_only) {
            results.push(DeleteResult {
                path: cand.path.clone(),
                expected_bytes: cand.size_bytes,
                succeeded: false,
                error_message: Some(reason),
            });
            if let Some(bar) = pb {
                bar.inc(cand.size_bytes);
            }
            continue;
        }

        if dry_run {
            if let Some(bar) = pb {
                bar.inc(cand.size_bytes);
            }
            results.push(DeleteResult {
                path: cand.path.clone(),
                expected_bytes: cand.size_bytes,
                succeeded: true,
                error_message: None,
            });
            continue;
        }

        let pos_before = pb.map_or(0, |b| b.position());
        let res = match mode {
            DeleteMode::Trash => {
                if contents_only {
                    remove_dir_robust(&cand.path, true, pb)
                } else {
                    disk::move_to_trash(&cand.path)
                }
            }
            DeleteMode::Permanent => {
                if cand.is_dir {
                    remove_dir_robust(&cand.path, contents_only, pb)
                } else {
                    clear_readonly_if_needed(&cand.path);
                    fs::remove_file(&cand.path)
                        .map_err(|e| format!("Gagal menghapus '{}': {}", cand.path.display(), e))
                }
            }
        };

        if let Some(bar) = pb {
            let expected_pos = pos_before.saturating_add(cand.size_bytes);
            if bar.position() < expected_pos {
                bar.set_position(expected_pos);
            }
        }

        match res {
            Ok(()) => results.push(DeleteResult {
                path: cand.path.clone(),
                expected_bytes: cand.size_bytes,
                succeeded: true,
                error_message: None,
            }),
            Err(err) => results.push(DeleteResult {
                path: cand.path.clone(),
                expected_bytes: cand.size_bytes,
                succeeded: false,
                error_message: Some(err),
            }),
        }
    }

    if let Some(bar) = pb {
        bar.set_position(total_bytes);
        bar.finish_and_clear();
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SafetyHint;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_execute_cleanup_blocks_protected_path() {
        #[cfg(windows)]
        let sys_path = std::path::PathBuf::from(r"C:\Windows");
        #[cfg(not(windows))]
        let sys_path = std::path::PathBuf::from("/usr");

        let cand = ScanCandidate {
            path: sys_path,
            size_bytes: 1024,
            file_count: 1,
            is_dir: true,
            category: Category::LargeFolder,
            safety: SafetyHint::ReviewNeeded,
            note: String::new(),
            modified_days_ago: Some(1),
        };
        let res = execute_cleanup(&[&cand], DeleteMode::Permanent, false, None);
        assert_eq!(res.len(), 1);
        assert!(!res[0].succeeded);
    }

    #[test]
    fn test_execute_cleanup_removes_temp_dir_and_keeps_contents_only_root() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("diskclean_test_{}", nanos));
        let build_dir = root.join("target");
        let temp_container = root.join("Temp");
        fs::create_dir_all(build_dir.join("debug")).unwrap();
        fs::create_dir_all(temp_container.join("sub")).unwrap();
        fs::write(build_dir.join("debug/app.bin"), b"123456").unwrap();
        fs::write(temp_container.join("sub/junk.tmp"), b"abc").unwrap();

        let c_build = ScanCandidate {
            path: build_dir.clone(),
            size_bytes: 6,
            file_count: 1,
            is_dir: true,
            category: Category::BuildArtifact,
            safety: SafetyHint::SafeCache,
            note: String::new(),
            modified_days_ago: Some(0),
        };
        let c_temp = ScanCandidate {
            path: temp_container.clone(),
            size_bytes: 3,
            file_count: 1,
            is_dir: true,
            category: Category::Cache,
            safety: SafetyHint::SafeCache,
            note: String::new(),
            modified_days_ago: Some(0),
        };

        let dry = execute_cleanup(&[&c_build], DeleteMode::Permanent, true, None);
        assert!(dry[0].succeeded);
        assert!(build_dir.exists());

        let real = execute_cleanup(&[&c_build, &c_temp], DeleteMode::Permanent, false, None);
        assert!(real.iter().all(|r| r.succeeded));
        assert!(!build_dir.exists());
        assert!(temp_container.exists());
        assert_eq!(fs::read_dir(&temp_container).unwrap().count(), 0);

        let _ = fs::remove_dir_all(&root);
    }
}
