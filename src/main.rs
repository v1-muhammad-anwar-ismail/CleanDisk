mod cleaner;
mod disk;
mod model;
mod safety;
mod scanner;
mod ui;

use colored::Colorize;
use model::{CliConfig, DeleteMode};
use std::process;

fn parse_args<I>(args: I) -> Result<CliConfig, String>
where
    I: IntoIterator<Item = String>,
{
    let mut cfg = CliConfig::default();
    let mut iter = args.into_iter().skip(1);

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => cfg.show_help = true,
            "-V" | "--version" => cfg.show_version = true,
            "-a" | "--all-disks" => cfg.all_disks = true,
            "--checkbox" | "--tui" => cfg.use_checkbox = true,
            "--trash" => cfg.delete_mode = DeleteMode::Trash,
            "--permanent" => cfg.delete_mode = DeleteMode::Permanent,
            "--dry-run" => cfg.dry_run = true,
            "-d" | "--disk" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "Flag --disk membutuhkan argumen (misal C: atau /).".to_string())?;
                for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    cfg.target_disks.push(part.to_string());
                }
            }
            "--top" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "Flag --top membutuhkan angka.".to_string())?;
                let n: usize = val
                    .parse()
                    .map_err(|_| format!("Nilai --top tidak valid: '{}'", val))?;
                if n == 0 {
                    return Err("--top minimal bernilai 1.".to_string());
                }
                cfg.top_n = n;
            }
            "--min-mb" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "Flag --min-mb membutuhkan angka MB.".to_string())?;
                let mb: u64 = val
                    .parse()
                    .map_err(|_| format!("Nilai --min-mb tidak valid: '{}'", val))?;
                cfg.min_bytes = mb.max(1) * 1024 * 1024;
            }
            other => {
                return Err(format!(
                    "Argumen tidak dikenal: '{}'. Jalankan dengan --help untuk bantuan.",
                    other
                ));
            }
        }
    }

    Ok(cfg)
}

fn print_help() {
    println!(
        r#"diskclean v{} — Penganalisis & Pembersih Penyimpanan Disk (Windows 10 & Semua Distro Linux)

PENGGUNAAN:
    diskclean [OPSI]

OPSI:
    -d, --disk <PATH>    Pindai disk/mount tertentu (bisa koma, misal: -d C:,D: atau -d /)
    -a, --all-disks      Langsung pindai seluruh disk fisik tanpa prompt pilih disk
        --min-mb <MB>    Ambang minimum file besar yang dilaporkan dalam MB (default: 50)
        --top <N>        Jumlah maksimum item ditampilkan (default: 30)
        --checkbox       Gunakan mode checklist interaktif (Panah & Spasi) saat memilih
        --trash          Pindahkan ke Recycle Bin / Trash (menggantikan hapus permanen)
        --permanent      Hapus permanen langsung setelah konfirmasi ulang (default)
        --dry-run        Simulasi penuh: hanya tampilkan item tanpa menghapus file nyata
    -V, --version        Tampilkan versi program
    -h, --help           Tampilkan bantuan ini

CONTOH:
    diskclean                        Mode interaktif penuh (pilih disk -> pilih item -> konfirmasi -> hapus)
    diskclean -a --min-mb 100        Pindai semua disk untuk cache + file/folder >= 100 MB
    diskclean -d C: --dry-run        Simulasi analisis Disk C tanpa menghapus apa pun
    diskclean -d / --trash           Pindai root Linux lalu pindahkan item terpilih ke Trash user"#,
        env!("CARGO_PKG_VERSION")
    );
}

fn run() -> Result<(), String> {
    let cfg = parse_args(std::env::args())?;
    if cfg.show_help {
        print_help();
        return Ok(());
    }
    if cfg.show_version {
        println!("diskclean v{}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    ui::print_banner(&cfg);

    let all_disks = disk::list_disks();
    ui::print_disk_table("DAFTAR DISK TERDETEKSI:", &all_disks);

    let target_disks = ui::choose_disks(&all_disks, &cfg)?;
    if target_disks.is_empty() {
        println!("\nDibatalkan oleh pengguna. Tidak ada perubahan pada disk.");
        return Ok(());
    }

    println!();
    let scan_bar = ui::create_scan_bar(&target_disks);
    let report = scanner::scan_disks(&target_disks, cfg.min_bytes, cfg.top_n, &scan_bar);

    if report.candidates.is_empty() {
        println!(
            "{}",
            "Tidak ditemukan sampah/cache atau file besar melebihi ambang ukuran yang ditentukan."
                .green()
        );
        return Ok(());
    }

    ui::print_candidates(&report.candidates, report.skipped_inaccessible);

    let chosen_indices = ui::prompt_selection(&report.candidates, cfg.use_checkbox)?;
    if chosen_indices.is_empty() {
        println!("\nTidak ada item yang dipilih. Penyimpanan disk tetap utuh.");
        return Ok(());
    }

    let selected_refs: Vec<_> = chosen_indices
        .into_iter()
        .filter_map(|idx| report.candidates.get(idx))
        .collect();

    if !ui::confirm_deletion(&selected_refs, cfg.delete_mode, cfg.dry_run)? {
        println!("\nPenghapusan dibatalkan. Tidak ada file yang dihapus.");
        return Ok(());
    }

    let total_selected: u64 = selected_refs.iter().map(|c| c.size_bytes).sum();
    let del_bar = ui::create_delete_bar(total_selected);
    let results = cleaner::execute_cleanup(&selected_refs, cfg.delete_mode, cfg.dry_run, Some(&del_bar));
    ui::print_cleanup_report(&results, &target_disks, cfg.dry_run);

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("{} {}", "[ERROR]".red().bold(), err);
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_args() {
        let cfg = parse_args([
            "diskclean".into(),
            "-d".into(),
            "C:,D:".into(),
            "--min-mb".into(),
            "200".into(),
            "--top".into(),
            "15".into(),
            "--trash".into(),
            "--checkbox".into(),
            "--dry-run".into(),
        ])
        .unwrap();

        assert_eq!(cfg.target_disks, vec!["C:", "D:"]);
        assert_eq!(cfg.min_bytes, 200 * 1024 * 1024);
        assert_eq!(cfg.top_n, 15);
        assert_eq!(cfg.delete_mode, DeleteMode::Trash);
        assert!(cfg.use_checkbox);
        assert!(cfg.dry_run);
    }
}
