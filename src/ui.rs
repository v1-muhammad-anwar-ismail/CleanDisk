use crate::cleaner::DeleteResult;
use crate::disk;
use crate::model::{
    format_age, format_bytes, parse_selection, Category, CliConfig, DeleteMode, DiskInfo,
    SafetyHint, ScanCandidate, SelectionCommand,
};
use colored::Colorize;
use dialoguer::MultiSelect;
use indicatif::{ProgressBar, ProgressStyle};
use std::io::{self, Write};
use std::time::Duration;

fn read_line_trimmed() -> io::Result<String> {
    io::stdout().flush()?;
    let mut buf = String::new();
    io::stdin().read_line(&mut buf)?;
    Ok(buf.trim().to_string())
}

pub fn print_banner(cfg: &CliConfig) {
    println!();
    println!(
        "{}",
        "======================================================================"
            .bright_cyan()
    );
    println!(
        "{}  {}",
        "DISKCLEAN".bright_cyan().bold(),
        "Pembersih & Penganalisis Penyimpanan Disk (Windows 10 & Semua Distro Linux)".bold()
    );
    let mode_tag = if cfg.dry_run {
        "DRY-RUN (Simulasi tanpa hapus)"
    } else {
        cfg.delete_mode.label()
    };
    println!(
        "  Mode hapus: {}  |  Batas ukuran: >= {}  |  Maks tampil: {} item",
        mode_tag.yellow().bold(),
        format_bytes(cfg.min_bytes).bright_white(),
        cfg.top_n
    );
    println!(
        "{}",
        "======================================================================"
            .bright_cyan()
    );
}

pub fn print_disk_table(title: &str, disks: &[DiskInfo]) {
    println!();
    println!("{}", title.bold().bright_white());
    println!(
        "{:<4} {:<24} {:<8} {:>10} {:>10} {:>10} {:>7}",
        "No.", "Disk / Mount", "FS", "Total", "Terpakai", "Kosong", "Pakai"
    );
    println!("{}", "-".repeat(78));
    for (idx, d) in disks.iter().enumerate() {
        let pct = d.used_percent();
        let pct_str = format!("{:5.1}%", pct);
        let pct_colored = if pct >= 88.0 {
            pct_str.red().bold()
        } else if pct >= 70.0 {
            pct_str.yellow().bold()
        } else {
            pct_str.green().bold()
        };

        let free_str = format_bytes(d.available_bytes);
        let free_colored = if pct >= 88.0 {
            free_str.red().bold()
        } else {
            free_str.green()
        };

        println!(
            "{:<4} {:<24} {:<8} {:>10} {:>10} {:>10} {}",
            format!("[{}]", idx + 1).bright_cyan(),
            truncate_str(&format!("{} ({})", d.mount_point.display(), d.label), 24),
            truncate_str(&d.fs_type, 8),
            format_bytes(d.total_bytes),
            format_bytes(d.used_bytes()),
            free_colored,
            pct_colored
        );
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else if max_chars > 3 {
        let head: String = chars[..max_chars - 3].iter().collect();
        format!("{}...", head)
    } else {
        chars[..max_chars].iter().collect()
    }
}

pub fn choose_disks<'a>(disks: &'a [DiskInfo], cfg: &CliConfig) -> Result<Vec<DiskInfo>, String> {
    if disks.is_empty() {
        return Err("Tidak ada disk fisik yang terdeteksi.".to_string());
    }

    if cfg.all_disks {
        return Ok(disks.to_vec());
    }

    if !cfg.target_disks.is_empty() {
        let mut chosen = Vec::new();
        for arg in &cfg.target_disks {
            let low = arg.trim().trim_end_matches(&['\\', '/'][..]).to_ascii_lowercase();
            let found = disks.iter().find(|d| {
                let mp = d
                    .mount_point
                    .to_string_lossy()
                    .trim_end_matches(&['\\', '/'][..])
                    .to_ascii_lowercase();
                mp == low || mp.trim_end_matches(':') == low.trim_end_matches(':')
            });
            match found {
                Some(disk) => {
                    if !chosen.iter().any(|x: &DiskInfo| x.mount_point == disk.mount_point) {
                        chosen.push(disk.clone());
                    }
                }
                None => return Err(format!("Disk target '{}' tidak ditemukan.", arg)),
            }
        }
        return Ok(chosen);
    }

    loop {
        print!(
            "\nPilih disk yang ingin dipindai (contoh: {} atau {} untuk semua, {} batal) [{}]: ",
            "1,2".bright_cyan(),
            "all".bright_cyan(),
            "q".yellow(),
            "all".green()
        );
        let input = read_line_trimmed().map_err(|e| e.to_string())?;
        let trimmed = input.trim().to_ascii_lowercase();
        if trimmed.is_empty() || matches!(trimmed.as_str(), "all" | "semua" | "*") {
            return Ok(disks.to_vec());
        }
        if matches!(trimmed.as_str(), "q" | "quit" | "batal" | "0") {
            return Ok(Vec::new());
        }

        let mut selected = Vec::new();
        let mut valid = true;
        for part in trimmed.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()) {
            match part.parse::<usize>() {
                Ok(n) if n >= 1 && n <= disks.len() => {
                    let d = &disks[n - 1];
                    if !selected.iter().any(|x: &DiskInfo| x.mount_point == d.mount_point) {
                        selected.push(d.clone());
                    }
                }
                _ => {
                    println!("{} Nomor disk '{}' tidak valid.", "[!]".red(), part);
                    valid = false;
                    break;
                }
            }
        }
        if valid && !selected.is_empty() {
            return Ok(selected);
        }
    }
}

pub fn create_scan_bar(disks: &[DiskInfo]) -> ProgressBar {
    let total_used: u64 = disks.iter().map(|d| d.used_bytes()).sum::<u64>().max(1);
    let pb = ProgressBar::new(total_used);
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.cyan} Memindai [{bar:28.cyan/blue}] {percent:>3}% ({bytes}/{total_bytes}) {wide_msg}",
        )
        .unwrap()
        .progress_chars("█▓░"),
    );
    pb.enable_steady_tick(Duration::from_millis(80));
    pb
}

pub fn create_delete_bar(total_bytes: u64) -> ProgressBar {
    let pb = ProgressBar::new(total_bytes.max(1));
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.red} Menghapus [{bar:28.red/yellow}] {percent:>3}% ({bytes}/{total_bytes}) {wide_msg}",
        )
        .unwrap()
        .progress_chars("█▓░"),
    );
    pb.enable_steady_tick(Duration::from_millis(80));
    pb
}

pub fn print_candidates(candidates: &[ScanCandidate], skipped_inaccessible: u64) {
    println!();
    println!(
        "{}",
        format!("HASIL PEMINDAIAN ({} item terbesar & cache/trash ditemukan)", candidates.len())
            .bold()
            .bright_white()
    );
    if skipped_inaccessible > 0 {
        println!(
            "  {}",
            format!(
                "Catatan: {} folder sistem/terkunci dilewati otomatis demi keamanan & izin OS.",
                skipped_inaccessible
            )
            .dimmed()
        );
    }
    println!("{}", "-".repeat(100));
    println!(
        "{:<5} {:<8} {:>10} {:>11} {:<20} {}",
        "No.", "Tipe", "Ukuran", "Usia", "Status", "Path & Keterangan"
    );
    println!("{}", "-".repeat(100));

    for (i, c) in candidates.iter().enumerate() {
        let num = format!("[{}]", i + 1).bright_cyan().bold();
        let badge_raw = format!("{:<7}", c.category.badge());
        let badge = match c.category {
            Category::Trash | Category::Cache => badge_raw.green().bold(),
            Category::BuildArtifact => badge_raw.cyan().bold(),
            Category::InstallerArchive => badge_raw.yellow().bold(),
            Category::LargeFile | Category::LargeFolder => badge_raw.magenta().bold(),
        };
        let size_str = format!("{:>10}", format_bytes(c.size_bytes));
        let size_colored = if c.size_bytes >= 1024 * 1024 * 1024 {
            size_str.red().bold()
        } else {
            size_str.bright_white().bold()
        };
        let status_str = format!("{:<20}", c.safety.label());
        let status_colored = match c.safety {
            SafetyHint::SafeCache => status_str.green(),
            SafetyHint::ReviewNeeded => status_str.yellow(),
        };
        let obj_kind = if c.is_dir {
            format!("{} file", c.file_count)
        } else {
            "file".to_string()
        };

        println!(
            "{:<5} {} {} {:>11} {} {}",
            num,
            badge,
            size_colored,
            format_age(c.modified_days_ago),
            status_colored,
            c.path.display().to_string().bright_white()
        );
        println!(
            "      {} {} ({})",
            "->".dimmed(),
            c.note.dimmed(),
            obj_kind.dimmed()
        );
    }
    println!("{}", "-".repeat(100));

    let total_found: u64 = candidates.iter().map(|c| c.size_bytes).sum();
    let safe_cache_bytes: u64 = candidates
        .iter()
        .filter(|c| c.category.is_safe_auto_cleanup())
        .map(|c| c.size_bytes)
        .sum();
    println!(
        "Total terdata di daftar: {}  |  Total kategori Aman (Trash/Cache/Build): {}",
        format_bytes(total_found).bright_white().bold(),
        format_bytes(safe_cache_bytes).green().bold()
    );
}

pub fn prompt_selection(
    candidates: &[ScanCandidate],
    start_with_checkbox: bool,
) -> Result<Vec<usize>, String> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let mut use_checkbox = start_with_checkbox;
    loop {
        if use_checkbox {
            let labels: Vec<String> = candidates
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    format!(
                        "[{}] [{}] {:>9} | {} ({})",
                        i + 1,
                        c.category.badge(),
                        format_bytes(c.size_bytes),
                        c.path.display(),
                        c.note
                    )
                })
                .collect();

            println!(
                "\n{}",
                "Mode Checkbox: gunakan Panah Atas/Bawah, [Spasi] untuk pilih/batal, [Enter] untuk lanjut."
                    .bright_cyan()
            );
            let chosen = MultiSelect::new()
                .with_prompt("Pilih item yang akan dihapus")
                .items(&labels)
                .interact()
                .map_err(|e| format!("Gagal membaca input checkbox: {}", e))?;
            return Ok(chosen);
        }

        println!();
        println!("Cara memilih item yang akan dihapus:");
        println!(
            "  • Angka / rentang : {} atau {}",
            "1,3,5-8".bright_cyan(),
            "2 4".bright_cyan()
        );
        println!(
            "  • Shortcut cepat  : {} (semua item) | {} (hanya Trash/Cache/Build aman)",
            "all".bright_cyan(),
            "cache".green()
        );
        println!(
            "  • Lainnya         : {} (mode checklist Panah+Spasi) | {} / {} (keluar tanpa hapus)",
            "cb".yellow(),
            "0".yellow(),
            "q".yellow()
        );
        print!("{}", "Pilihan Anda: ".bold().bright_white());

        let raw = read_line_trimmed().map_err(|e| e.to_string())?;
        match parse_selection(&raw, candidates) {
            Ok(SelectionCommand::Cancel) => return Ok(Vec::new()),
            Ok(SelectionCommand::ToggleCheckbox) => use_checkbox = true,
            Ok(SelectionCommand::Indices(idxs)) => return Ok(idxs),
            Err(err_msg) => {
                println!("{} {}", "[!]".red().bold(), err_msg);
            }
        }
    }
}

pub fn confirm_deletion(
    selected: &[&ScanCandidate],
    mode: DeleteMode,
    dry_run: bool,
) -> Result<bool, String> {
    if selected.is_empty() {
        return Ok(false);
    }

    let total_bytes: u64 = selected.iter().map(|c| c.size_bytes).sum();
    let has_non_cache = selected.iter().any(|c| !c.category.is_safe_auto_cleanup());

    println!();
    println!(
        "{}",
        "====================== KONFIRMASI PENGHAPUSAN ======================".yellow().bold()
    );
    println!(
        "Jumlah dipilih : {} item",
        selected.len().to_string().bright_white().bold()
    );
    println!(
        "Estimasi lega  : {}",
        format_bytes(total_bytes).green().bold()
    );
    println!(
        "Metode         : {}",
        if dry_run {
            "DRY-RUN (Simulasi saja, tidak menghapus file nyata)".cyan().bold()
        } else {
            mode.label().red().bold()
        }
    );
    println!();
    for (i, c) in selected.iter().enumerate() {
        println!(
            "  {:>2}. [{}] {:>9} | {}",
            i + 1,
            c.category.badge(),
            format_bytes(c.size_bytes),
            c.path.display()
        );
    }
    println!(
        "{}",
        "====================================================================".yellow().bold()
    );

    if has_non_cache && mode == DeleteMode::Permanent && !dry_run {
        println!(
            "{}",
            "PERINGATAN: Pilihan Anda memuat file/folder data (ARSIP/FILE/FOLDER) dan akan DIHAPUS PERMANEN."
                .red()
                .bold()
        );
        print!(
            "Ketik '{}' untuk melanjutkan penghapusan (atau tekan Enter untuk batal): ",
            "HAPUS".red().bold()
        );
        let ans = read_line_trimmed().map_err(|e| e.to_string())?;
        Ok(ans.trim() == "HAPUS")
    } else {
        print!("Apakah Anda yakin ingin memproses daftar di atas? [y/N]: ");
        let ans = read_line_trimmed().map_err(|e| e.to_string())?;
        Ok(matches!(
            ans.trim().to_ascii_lowercase().as_str(),
            "y" | "yes" | "ya"
        ))
    }
}

pub fn print_cleanup_report(
    results: &[DeleteResult],
    before_disks: &[DiskInfo],
    dry_run: bool,
) {
    println!();
    println!(
        "{}",
        "======================== LAPORAN CLEANUP =========================".bright_cyan().bold()
    );
    let mut ok_count = 0usize;
    let mut err_count = 0usize;
    let mut reclaimed_est = 0u64;

    for r in results {
        if r.succeeded {
            ok_count += 1;
            reclaimed_est = reclaimed_est.saturating_add(r.expected_bytes);
            println!(
                "  {} {:>9} | {}",
                if dry_run { "[SIMULASI]" } else { "[BERHASIL]" }.green().bold(),
                format_bytes(r.expected_bytes),
                r.path.display()
            );
        } else {
            err_count += 1;
            println!(
                "  {} {} -> {}",
                "[GAGAL]   ".red().bold(),
                r.path.display(),
                r.error_message.as_deref().unwrap_or("Error tidak diketahui").red()
            );
        }
    }

    println!();
    println!(
        "Ringkasan: {} berhasil, {} gagal/dilewati  |  Estimasi dibebaskan: {}",
        ok_count.to_string().green().bold(),
        err_count.to_string().yellow().bold(),
        format_bytes(reclaimed_est).green().bold()
    );

    if !dry_run {
        println!();
        println!(
            "{}",
            "STATUS SISA PENYIMPANAN DISK SETELAH CLEANUP:".bold().bright_white()
        );
        println!(
            "{:<24} {:>12} {:>12} {:>12} {:>10}",
            "Disk / Mount", "Kosong Awal", "Kosong Kini", "Bertambah", "Sisa Pakai"
        );
        println!("{}", "-".repeat(76));
        for prev in before_disks {
            if let Some((total_now, avail_now)) = disk::query_disk_space(&prev.mount_point) {
                let delta = avail_now as i128 - prev.available_bytes as i128;
                let delta_str = if delta >= 0 {
                    format!("+{}", format_bytes(delta as u64)).green().bold()
                } else {
                    format!("-{}", format_bytes((-delta) as u64)).yellow()
                };
                let used_now = total_now.saturating_sub(avail_now);
                let pct_now = if total_now == 0 {
                    0.0
                } else {
                    (used_now as f64 / total_now as f64) * 100.0
                };
                println!(
                    "{:<24} {:>12} {:>12} {:>12} {:>9.1}%",
                    truncate_str(&prev.mount_point.display().to_string(), 24),
                    format_bytes(prev.available_bytes),
                    format_bytes(avail_now).green().bold(),
                    delta_str,
                    pct_now
                );
            }
        }
    }
    println!();
}
