use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct DiskInfo {
    pub label: String,
    pub mount_point: PathBuf,
    pub fs_type: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
}

impl DiskInfo {
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.available_bytes)
    }

    pub fn used_percent(&self) -> f64 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.used_bytes() as f64 / self.total_bytes as f64) * 100.0
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Trash,
    Cache,
    BuildArtifact,
    InstallerArchive,
    LargeFile,
    LargeFolder,
}

impl Category {
    pub fn badge(self) -> &'static str {
        match self {
            Category::Trash => "TRASH",
            Category::Cache => "CACHE",
            Category::BuildArtifact => "BUILD",
            Category::InstallerArchive => "ARSIP",
            Category::LargeFile => "FILE",
            Category::LargeFolder => "FOLDER",
        }
    }

    pub fn is_safe_auto_cleanup(self) -> bool {
        matches!(self, Category::Trash | Category::Cache | Category::BuildArtifact)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyHint {
    SafeCache,
    ReviewNeeded,
}

impl SafetyHint {
    pub fn label(self) -> &'static str {
        match self {
            SafetyHint::SafeCache => "Aman (Trash/Cache)",
            SafetyHint::ReviewNeeded => "Periksa sebelum hapus",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScanCandidate {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub file_count: u64,
    pub is_dir: bool,
    pub category: Category,
    pub safety: SafetyHint,
    pub note: String,
    pub modified_days_ago: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteMode {
    Permanent,
    Trash,
}

impl DeleteMode {
    pub fn label(self) -> &'static str {
        match self {
            DeleteMode::Permanent => "HAPUS PERMANEN",
            DeleteMode::Trash => "Pindah ke Recycle Bin / Trash",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CliConfig {
    pub target_disks: Vec<String>,
    pub all_disks: bool,
    pub top_n: usize,
    pub min_bytes: u64,
    pub delete_mode: DeleteMode,
    pub use_checkbox: bool,
    pub dry_run: bool,
    pub show_help: bool,
    pub show_version: bool,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            target_disks: Vec::new(),
            all_disks: false,
            top_n: 30,
            min_bytes: 50 * 1024 * 1024,
            delete_mode: DeleteMode::Permanent,
            use_checkbox: false,
            dry_run: false,
            show_help: false,
            show_version: false,
        }
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

pub fn days_ago(modified: Option<SystemTime>) -> Option<u64> {
    let m = modified?;
    let now = SystemTime::now();
    let now_secs = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let mod_secs = m.duration_since(UNIX_EPOCH).ok()?.as_secs();
    // Ignore sentinel/DOS epoch timestamps (e.g. 1970-01-01 / 1980-01-01) embedded in archives
    if mod_secs < 631_152_000 || mod_secs > now_secs {
        return None;
    }
    Some((now_secs - mod_secs) / 86_400)
}

pub fn format_age(days: Option<u64>) -> String {
    match days {
        None => "-".to_string(),
        Some(0) => "hari ini".to_string(),
        Some(1) => "1 hr lalu".to_string(),
        Some(d) if d < 30 => format!("{} hr lalu", d),
        Some(d) if d < 365 => format!("{} bln lalu", d / 30),
        Some(d) => format!("{} thn lalu", d / 365),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SelectionCommand {
    Indices(Vec<usize>),
    ToggleCheckbox,
    Cancel,
}

/// Parse user index input like "1,3,5-8", "1 3 5-8", "all", "cache", "trash", "cb", "q".
/// All external input indices are 1-based; returned vector uses 0-based indices.
pub fn parse_selection(
    input: &str,
    candidates: &[ScanCandidate],
) -> Result<SelectionCommand, String> {
    let trimmed = input.trim().to_ascii_lowercase();
    if trimmed.is_empty() || matches!(trimmed.as_str(), "0" | "none" | "q" | "quit" | "batal" | "n") {
        return Ok(SelectionCommand::Cancel);
    }
    if matches!(trimmed.as_str(), "cb" | "checkbox" | "tui") {
        return Ok(SelectionCommand::ToggleCheckbox);
    }
    if matches!(trimmed.as_str(), "all" | "semua" | "*") {
        return Ok(SelectionCommand::Indices((0..candidates.len()).collect()));
    }
    if matches!(trimmed.as_str(), "cache" | "trash" | "aman") {
        let indices: Vec<usize> = candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| c.category.is_safe_auto_cleanup())
            .map(|(i, _)| i)
            .collect();
        return Ok(SelectionCommand::Indices(indices));
    }

    let mut set = BTreeSet::new();
    for token in trimmed.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()) {
        if let Some((start_s, end_s)) = token.split_once('-') {
            let start: usize = start_s
                .parse()
                .map_err(|_| format!("Angka awal rentang tidak valid: '{}'", token))?;
            let end: usize = end_s
                .parse()
                .map_err(|_| format!("Angka akhir rentang tidak valid: '{}'", token))?;
            if start == 0 || end == 0 || start > end || end > candidates.len() {
                return Err(format!(
                    "Rentang '{}' di luar batas (1..{}).",
                    token,
                    candidates.len()
                ));
            }
            for num in start..=end {
                set.insert(num - 1);
            }
        } else {
            let num: usize = token
                .parse()
                .map_err(|_| format!("Input tidak dikenali: '{}'", token))?;
            if num == 0 || num > candidates.len() {
                return Err(format!(
                    "Nomor '{}' di luar daftar (1..{}).",
                    num,
                    candidates.len()
                ));
            }
            set.insert(num - 1);
        }
    }

    if set.is_empty() {
        Ok(SelectionCommand::Cancel)
    } else {
        Ok(SelectionCommand::Indices(set.into_iter().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_candidates() -> Vec<ScanCandidate> {
        vec![
            ScanCandidate {
                path: PathBuf::from("a"),
                size_bytes: 100,
                file_count: 1,
                is_dir: true,
                category: Category::Cache,
                safety: SafetyHint::SafeCache,
                note: String::new(),
                modified_days_ago: Some(5),
            },
            ScanCandidate {
                path: PathBuf::from("b"),
                size_bytes: 200,
                file_count: 1,
                is_dir: false,
                category: Category::LargeFile,
                safety: SafetyHint::ReviewNeeded,
                note: String::new(),
                modified_days_ago: Some(1),
            },
            ScanCandidate {
                path: PathBuf::from("c"),
                size_bytes: 300,
                file_count: 4,
                is_dir: true,
                category: Category::BuildArtifact,
                safety: SafetyHint::SafeCache,
                note: String::new(),
                modified_days_ago: Some(40),
            },
        ]
    }

    #[test]
    fn test_parse_selection_variants() {
        let c = sample_candidates();
        assert_eq!(parse_selection("1,3", &c).unwrap(), SelectionCommand::Indices(vec![0, 2]));
        assert_eq!(parse_selection("1-3", &c).unwrap(), SelectionCommand::Indices(vec![0, 1, 2]));
        assert_eq!(parse_selection("all", &c).unwrap(), SelectionCommand::Indices(vec![0, 1, 2]));
        assert_eq!(parse_selection("cache", &c).unwrap(), SelectionCommand::Indices(vec![0, 2]));
        assert_eq!(parse_selection("cb", &c).unwrap(), SelectionCommand::ToggleCheckbox);
        assert_eq!(parse_selection("q", &c).unwrap(), SelectionCommand::Cancel);
        assert!(parse_selection("99", &c).is_err());
        assert!(parse_selection("3-1", &c).is_err());
    }

    #[test]
    fn test_format_bytes() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536 * 1024), "1.5 MB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }
}
