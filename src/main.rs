#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod config;
mod explorer;
mod preview;
mod protocol;
mod storage;
mod sync;
mod tray;
mod ui;
mod web;
mod webdav;

use config::AppConfig;
use std::path::Path;
use sync::SyncCoordinator;

fn main() {
    let args: Vec<String> = std::env::args().collect();

    let mut cfg = match AppConfig::load_or_create() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Gagal memuat konfigurasi: {}", e);
            std::process::exit(1);
        }
    };

    let rt = tokio::runtime::Runtime::new().expect("runtime");

    if args.len() > 1 {
        match args[1].as_str() {
            "--pin" => {
                if let Err(e) = explorer::pin_to_explorer(&cfg.sync_dir) {
                    eprintln!("Gagal memasang pintasan Explorer: {}", e);
                    std::process::exit(1);
                }
                cfg.explorer_pinned = true;
                let _ = cfg.save();
                println!("Pintasan Explorer aktif.");
                return;
            }
            "--unpin" => {
                if let Err(e) = explorer::unpin_from_explorer() {
                    eprintln!("Gagal melepas pintasan Explorer: {}", e);
                    std::process::exit(1);
                }
                cfg.explorer_pinned = false;
                let _ = cfg.save();
                println!("Pintasan Explorer dilepas.");
                return;
            }
            "--drive" => {
                let mode = args.get(2).map(|s| s.as_str()).unwrap_or("on");
                if mode == "off" {
                    if let Some(letter) = cfg.drive_letter.take() {
                        let _ = explorer::unmount_virtual_drive(letter);
                        let _ = cfg.save();
                        println!("Drive {}: dilepas.", letter);
                    } else {
                        println!("Tidak ada drive aktif.");
                    }
                } else {
                    match explorer::mount_virtual_drive(&cfg.sync_dir, cfg.drive_letter) {
                        Ok(letter) => {
                            cfg.drive_letter = Some(letter);
                            let _ = cfg.save();
                            println!("Drive {}: aktif.", letter);
                        }
                        Err(e) => {
                            eprintln!("Gagal memasang drive: {}", e);
                            std::process::exit(1);
                        }
                    }
                }
                return;
            }
            "--open" => {
                let target = if let Some(letter) = cfg.drive_letter {
                    std::path::PathBuf::from(format!("{}:\\", letter))
                } else {
                    cfg.sync_dir.clone()
                };
                let _ = explorer::open_in_explorer(&target);
                return;
            }
            "--add" => {
                if let Some(file_arg) = args.get(2) {
                    let src = Path::new(file_arg);
                    let file_name = src
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "file".to_string());
                    let storage = storage::StorageEngine::new(cfg.sync_dir.clone()).expect("storage");
                    let res = rt.block_on(storage.ingest_local_copy(src, &file_name, &cfg.device_name));
                    match res {
                        Ok(outcome) => println!("Tersimpan: {}", outcome.saved_as()),
                        Err(e) => {
                            eprintln!("Gagal menyimpan file: {}", e);
                            std::process::exit(1);
                        }
                    }
                    return;
                }
            }
            "--headless" => {
                let _ = explorer::pin_to_explorer(&cfg.sync_dir);
                if let Some(letter) = cfg.drive_letter {
                    let _ = explorer::mount_virtual_drive(&cfg.sync_dir, Some(letter));
                }
                let coord = SyncCoordinator::new(cfg).expect("coordinator");
                rt.block_on(async {
                    if let Err(e) = coord.start().await {
                        eprintln!("Gagal memulai: {}", e);
                        std::process::exit(1);
                    }
                    println!("Status: Aktif.");
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    }
                });
                return;
            }
            "--classic" => {
                let coord = match SyncCoordinator::new(cfg) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("Gagal menyiapkan penyimpanan: {}", e);
                        std::process::exit(1);
                    }
                };
                if let Err(e) = ui::run_gui(rt.handle().clone(), coord) {
                    eprintln!("Gagal membuka antarmuka: {}", e);
                    std::process::exit(1);
                }
                return;
            }
            "--no-browser" => {
                let coord = match SyncCoordinator::new(cfg) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("Gagal menyiapkan penyimpanan: {}", e);
                        std::process::exit(1);
                    }
                };
                let _ = rt.block_on(web::run_web_ui(coord, false));
                return;
            }
            _ => {}
        }
    }

    let coord = match SyncCoordinator::new(cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Gagal menyiapkan penyimpanan: {}", e);
            std::process::exit(1);
        }
    };

    if let Err(e) = rt.block_on(web::run_web_ui(coord, true)) {
        eprintln!("Gagal membuka antarmuka: {}", e);
        std::process::exit(1);
    }
}
