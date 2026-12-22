use crate::config::{AppConfig, SyncRole};
use crate::explorer;
use crate::sync::SyncCoordinator;
use chrono::{DateTime, Local, TimeZone};
use serde::Serialize;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const INDEX_HTML: &str = include_str!("assets/index.html");
const FAVICON_ICO: &[u8] = include_bytes!("assets/lanbox.ico");
const FONT_400: &[u8] = include_bytes!("assets/poppins-400.woff2");
const FONT_500: &[u8] = include_bytes!("assets/poppins-500.woff2");
const FONT_600: &[u8] = include_bytes!("assets/poppins-600.woff2");
const FONT_700: &[u8] = include_bytes!("assets/poppins-700.woff2");

#[derive(Serialize)]
struct FileItemDto {
    rel_path: String,
    name: String,
    ext: String,
    category: &'static str,
    size: u64,
    modified_unix: u64,
    modified_label: String,
    sender: String,
    is_local: bool,
}

#[derive(Serialize)]
struct ArchiveItemDto {
    name: String,
    saved_as: String,
    sender: String,
    size: u64,
    archived_at: String,
}

#[derive(Serialize)]
struct PeerItemDto {
    name: String,
    role: &'static str,
    role_label: &'static str,
}

#[derive(Serialize)]
struct StateDto {
    running: bool,
    status: String,
    activity: String,
    device_name: String,
    role: &'static str,
    role_label: &'static str,
    auto_startup: bool,
    peer_count: usize,
    drive_letter: Option<char>,
    files: Vec<FileItemDto>,
    archive: Vec<ArchiveItemDto>,
    peers: Vec<PeerItemDto>,
}

pub async fn run_web_ui(
    coord: SyncCoordinator,
    open_window: bool,
) -> io::Result<()> {
    // If another instance is already running in the tray, ask it to reopen its window and exit.
    if try_focus_existing_instance(&coord.config.internal_dir(), open_window).await {
        return Ok(());
    }

    explorer::ensure_drive_branding_if_mounted(&coord.config.sync_dir, coord.config.drive_letter);
    if coord.config.auto_startup {
        explorer::ensure_network_ready();
        let _ = coord.start().await;
        coord.refresh_explorer_pin_target().await;
    }
    let cfg = Arc::new(Mutex::new(coord.config.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{}", port);

    let port_file = coord.config.internal_dir().join("ui.port");
    let _ = std::fs::write(&port_file, port.to_string());

    // Start persistent Windows System Tray icon so closing the window keeps LANBox accessible.
    crate::tray::start_tray_thread(tokio::runtime::Handle::current(), coord.clone(), url.clone());

    if open_window {
        launch_app_window(&url);
    }

    loop {
        let (stream, _) = listener.accept().await?;
        let c = coord.clone();
        let cfg_c = cfg.clone();
        let url_c = url.clone();
        tokio::spawn(async move {
            let _ = handle_http(stream, c, cfg_c, url_c).await;
        });
    }
}

async fn try_focus_existing_instance(internal_dir: &Path, open_window: bool) -> bool {
    let port_file = internal_dir.join("ui.port");
    let prev_port: Option<u16> = std::fs::read_to_string(&port_file)
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok());
    if let Some(p) = prev_port {
        let addr = format!("127.0.0.1:{}", p);
        if let Ok(Ok(mut s)) = tokio::time::timeout(
            std::time::Duration::from_millis(350),
            TcpStream::connect(&addr),
        )
        .await
        {
            if open_window {
                let req = format!(
                    "POST /api/show HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    p
                );
                let _ = s.write_all(req.as_bytes()).await;
                let _ = s.flush().await;
            }
            return true;
        }
    }
    false
}

pub fn launch_app_window(url: &str) {
    #[cfg(windows)]
    {
        let candidates = [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ];
        for exe in candidates {
            if Path::new(exe).exists() {
                if std::process::Command::new(exe)
                    .args([
                        &format!("--app={}", url),
                        "--window-size=1140,740",
                        "--disable-features=TranslateUI",
                    ])
                    .spawn()
                    .is_ok()
                {
                    return;
                }
            }
        }
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = url;
    }
}

async fn handle_http(
    mut stream: TcpStream,
    coord: SyncCoordinator,
    cfg: Arc<Mutex<AppConfig>>,
    app_url: String,
) -> io::Result<()> {
    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 64 * 1024 {
            return write_response(&mut stream, "400 Bad Request", "text/plain", b"Bad Request").await;
        }
    };

    let header_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_str.lines();
    let request_line = match lines.next() {
        Some(l) => l,
        None => return Ok(()),
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");

    let mut content_length: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }

    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p, parse_query(q)),
        None => (raw_target, HashMap::new()),
    };

    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => {
            write_response(&mut stream, "200 OK", "text/html; charset=utf-8", INDEX_HTML.as_bytes()).await
        }
        ("GET", "/favicon.ico") => {
            write_response(&mut stream, "200 OK", "image/x-icon", FAVICON_ICO).await
        }
        ("GET", "/fonts/poppins-400.woff2") => {
            write_response(&mut stream, "200 OK", "font/woff2", FONT_400).await
        }
        ("GET", "/fonts/poppins-500.woff2") => {
            write_response(&mut stream, "200 OK", "font/woff2", FONT_500).await
        }
        ("GET", "/fonts/poppins-600.woff2") => {
            write_response(&mut stream, "200 OK", "font/woff2", FONT_600).await
        }
        ("GET", "/fonts/poppins-700.woff2") => {
            write_response(&mut stream, "200 OK", "font/woff2", FONT_700).await
        }
        ("GET", "/api/preview") => {
            let rel = match query.get("name") {
                Some(r) if !r.is_empty() => r,
                _ => return write_response(&mut stream, "400 Bad Request", "text/plain", b"Bad Request").await,
            };
            match coord.storage.resolve_safe_path(rel) {
                Ok(abs) if abs.exists() && abs.is_file() => {
                    match crate::preview::extract_preview_from_file(&abs) {
                        Some((mime, bytes)) => {
                            write_response_cached(&mut stream, mime, &bytes).await
                        }
                        None => write_response(&mut stream, "404 Not Found", "text/plain", b"No Preview").await,
                    }
                }
                _ => write_response(&mut stream, "404 Not Found", "text/plain", b"Not Found").await,
            }
        }
        ("GET", "/api/remote-preview") => {
            let rel = match query.get("name") {
                Some(r) if !r.is_empty() => r.clone(),
                _ => return write_response(&mut stream, "400 Bad Request", "text/plain", b"Bad Request").await,
            };
            let ext = Path::new(&rel)
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !crate::preview::is_previewable_ext(&ext) {
                return write_response(&mut stream, "404 Not Found", "text/plain", b"No Preview").await;
            }
            let peer_opt = if let Some(name) = query.get("peer").filter(|s| !s.is_empty()) {
                coord.find_peer_by_name(name).await
            } else {
                coord.find_host_peer().await
            };
            match peer_opt {
                Some(peer) => {
                    let addr = std::net::SocketAddr::new(peer.ip, crate::webdav::DEFAULT_WEBDAV_PORT);
                    if let Ok(Ok(mut tcp)) = tokio::time::timeout(
                        std::time::Duration::from_secs(4),
                        TcpStream::connect(addr),
                    )
                    .await
                    {
                        let encoded = rel
                            .split('/')
                            .map(percent_encode_seg)
                            .collect::<Vec<_>>()
                            .join("/");
                        let req = format!(
                            "GET /{} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                            encoded, peer.ip
                        );
                        let _ = tcp.write_all(req.as_bytes()).await;
                        let _ = tcp.flush().await;
                        let mut resp = Vec::new();
                        let mut rbuf = [0u8; 32 * 1024];
                        let mut ok = false;
                        while let Ok(n) = tcp.read(&mut rbuf).await {
                            if n == 0 {
                                ok = true;
                                break;
                            }
                            resp.extend_from_slice(&rbuf[..n]);
                            if resp.len() > 24 * 1024 * 1024 {
                                break;
                            }
                        }
                        if ok {
                            if let Some(hdr_end) = find_subslice(&resp, b"\r\n\r\n") {
                                let head = String::from_utf8_lossy(&resp[..hdr_end]);
                                if head.contains(" 200 ") {
                                    let body = &resp[hdr_end + 4..];
                                    if let Some((mime, bytes)) = crate::preview::extract_preview_from_bytes(&ext, body) {
                                        return write_response_cached(&mut stream, mime, &bytes).await;
                                    }
                                }
                            }
                        }
                    }
                    write_response(&mut stream, "404 Not Found", "text/plain", b"No Preview").await
                }
                None => write_response(&mut stream, "404 Not Found", "text/plain", b"No Host").await,
            }
        }
        ("GET", "/api/state") => {
            let snap = coord.snapshot().await;
            let _ = coord.storage.scan_local_files(&coord.config.device_name).await;
            let manifest = coord.storage.known_manifest().await;
            let peers = coord.list_peers().await;

            let own = coord.config.device_name.clone();
            let mut files: Vec<FileItemDto> = manifest
                .files
                .values()
                .map(|m| {
                    let name = Path::new(&m.rel_path)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| m.rel_path.clone());
                    let ext = Path::new(&name)
                        .extension()
                        .map(|e| e.to_string_lossy().to_ascii_lowercase())
                        .unwrap_or_default();
                    let category = categorize_ext(&ext);
                    let is_local = m.sender.eq_ignore_ascii_case(&own);
                    FileItemDto {
                        rel_path: m.rel_path.clone(),
                        name,
                        ext,
                        category,
                        size: m.size,
                        modified_unix: m.modified_unix,
                        modified_label: format_unix_short(m.modified_unix),
                        sender: m.sender.clone(),
                        is_local,
                    }
                })
                .collect();
            files.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));

            let archive: Vec<ArchiveItemDto> = manifest
                .archive
                .iter()
                .rev()
                .map(|a| {
                    let name = Path::new(&a.original_rel_path)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| a.original_rel_path.clone());
                    ArchiveItemDto {
                        name,
                        saved_as: a.incoming_saved_as.clone(),
                        sender: a.incoming_sender.clone(),
                        size: a.size,
                        archived_at: a.archived_at.clone(),
                    }
                })
                .collect();

            let peer_dtos: Vec<PeerItemDto> = peers
                .into_iter()
                .map(|p| PeerItemDto {
                    name: p.device_name,
                    role: p.role.as_str(),
                    role_label: p.role.label(),
                })
                .collect();

            let auto_startup = cfg.lock().map(|c| c.auto_startup).unwrap_or(false);
            let dto = StateDto {
                running: snap.running,
                status: snap.status,
                activity: snap.activity,
                device_name: own,
                role: snap.role.as_str(),
                role_label: snap.role.label(),
                auto_startup,
                peer_count: snap.peer_count,
                drive_letter: snap.drive_letter,
                files,
                archive,
                peers: peer_dtos,
            };
            let body = serde_json::to_vec(&dto).unwrap_or_else(|_| b"{}".to_vec());
            write_response(&mut stream, "200 OK", "application/json", &body).await
        }
        ("POST", "/api/toggle") => {
            if coord.is_running() {
                coord.stop().await;
                let _ = explorer::unpin_from_explorer();
                if let Ok(mut c) = cfg.lock() {
                    c.explorer_pinned = false;
                    let _ = c.save();
                }
            } else {
                explorer::ensure_network_ready();
                let _ = coord.start().await;
                coord.refresh_explorer_pin_target().await;
                let pinned = !matches!(coord.role().await, SyncRole::Receiver)
                    || coord.find_host_peer().await.is_some();
                if let Ok(mut c) = cfg.lock() {
                    c.explorer_pinned = pinned;
                    let _ = c.save();
                }
            }
            write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await
        }
        ("POST", "/api/open") => {
            let snap = coord.snapshot().await;
            let target = if let Some(letter) = snap.drive_letter {
                PathBuf::from(format!("{}:\\", letter))
            } else {
                coord.config.sync_dir.clone()
            };
            let _ = explorer::open_in_explorer(&target);
            write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await
        }
        ("POST", "/api/open-file") => {
            if let Some(rel) = query.get("name") {
                if let Ok(abs) = coord.storage.resolve_safe_path(rel) {
                    if abs.exists() {
                        let _ = explorer::open_in_explorer(&abs);
                    }
                }
            }
            write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await
        }
        ("POST", "/api/auto-startup") => {
            let enabled = if let Ok(mut c) = cfg.lock() {
                c.auto_startup = !c.auto_startup;
                let _ = explorer::set_auto_startup(c.auto_startup);
                let _ = c.save();
                c.auto_startup
            } else {
                false
            };
            let body = serde_json::to_vec(&serde_json::json!({ "auto_startup": enabled }))
                .unwrap_or_else(|_| b"{}".to_vec());
            write_response(&mut stream, "200 OK", "application/json", &body).await
        }
        ("POST", "/api/role") => {
            let mode = query.get("mode").map(|s| s.as_str()).unwrap_or("both");
            let role = SyncRole::from_str_lossy(mode);
            coord.set_role(role).await;
            if let Ok(mut c) = cfg.lock() {
                c.role = role;
                let _ = c.save();
            }
            let body = serde_json::to_vec(&serde_json::json!({
                "role": role.as_str(),
                "role_label": role.label(),
            }))
            .unwrap_or_else(|_| b"{}".to_vec());
            write_response(&mut stream, "200 OK", "application/json", &body).await
        }
        ("POST", "/api/drive") => {
            let current = coord.snapshot().await.drive_letter;
            let new_letter = if let Some(letter) = current {
                let _ = explorer::unmount_virtual_drive(letter);
                if let Ok(mut c) = cfg.lock() {
                    c.drive_letter = None;
                    let _ = c.save();
                }
                coord.set_drive_letter(None).await;
                None
            } else {
                match explorer::mount_virtual_drive(&coord.config.sync_dir, None) {
                    Ok(letter) => {
                        if let Ok(mut c) = cfg.lock() {
                            c.drive_letter = Some(letter);
                            let _ = c.save();
                        }
                        coord.set_drive_letter(Some(letter)).await;
                        Some(letter)
                    }
                    Err(_) => None,
                }
            };
            let body = serde_json::to_vec(&serde_json::json!({ "drive_letter": new_letter }))
                .unwrap_or_else(|_| b"{}".to_vec());
            write_response(&mut stream, "200 OK", "application/json", &body).await
        }
        ("POST", "/api/show") => {
            launch_app_window(&app_url);
            write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await
        }
        ("POST", "/api/shutdown") => {
            coord.stop().await;
            let _ = explorer::unpin_from_explorer();
            if let Ok(mut c) = cfg.lock() {
                c.explorer_pinned = false;
                let _ = c.save();
            }
            let port_file = coord.config.internal_dir().join("ui.port");
            let _ = std::fs::remove_file(&port_file);
            let _ = write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await;
            tokio::spawn(async {
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                std::process::exit(0);
            });
            Ok(())
        }
        ("GET", "/api/remote-files") => {
            let peer_opt = if let Some(name) = query.get("peer").filter(|s| !s.is_empty()) {
                coord.find_peer_by_name(name).await
            } else {
                coord.find_host_peer().await
            };
            match peer_opt {
                Some(peer) => match coord.fetch_peer_files(&peer).await {
                    Ok(files) => {
                        let items: Vec<serde_json::Value> = files
                            .into_iter()
                            .map(|m| {
                                let name = Path::new(&m.rel_path)
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_else(|| m.rel_path.clone());
                                serde_json::json!({
                                    "rel_path": m.rel_path,
                                    "name": name,
                                    "size": m.size,
                                    "sender": m.sender,
                                    "modified_label": format_unix_short(m.modified_unix),
                                })
                            })
                            .collect();
                        let body = serde_json::to_vec(&serde_json::json!({
                            "ok": true,
                            "host_name": peer.device_name,
                            "host_role": peer.role.label(),
                            "files": items,
                        }))
                        .unwrap_or_else(|_| b"{}".to_vec());
                        write_response(&mut stream, "200 OK", "application/json", &body).await
                    }
                    Err(_) => write_response(&mut stream, "200 OK", "application/json", br#"{"ok":false,"files":[]}"#).await,
                },
                None => write_response(&mut stream, "200 OK", "application/json", br#"{"ok":false,"files":[]}"#).await,
            }
        }
        ("POST", "/api/download") => {
            let rel = match query.get("name") {
                Some(r) if !r.is_empty() => r.clone(),
                _ => return write_response(&mut stream, "400 Bad Request", "application/json", br#"{"ok":false}"#).await,
            };
            let peer_opt = if let Some(name) = query.get("peer").filter(|s| !s.is_empty()) {
                coord.find_peer_by_name(name).await
            } else {
                coord.find_host_peer().await
            };
            match peer_opt {
                Some(peer) => match coord.download_file_from_peer(&peer, &rel).await {
                    Ok((status, saved_as)) => {
                        let body = serde_json::to_vec(&serde_json::json!({
                            "ok": true,
                            "status": status,
                            "saved_as": saved_as,
                        }))
                        .unwrap_or_else(|_| b"{}".to_vec());
                        write_response(&mut stream, "200 OK", "application/json", &body).await
                    }
                    Err(_) => write_response(&mut stream, "502 Bad Gateway", "application/json", br#"{"ok":false}"#).await,
                },
                None => write_response(&mut stream, "404 Not Found", "application/json", br#"{"ok":false}"#).await,
            }
        }
        ("POST", "/api/upload-host") => {
            let file_name = query
                .get("name")
                .cloned()
                .unwrap_or_else(|| "file".to_string());
            let host = match coord.find_host_peer().await {
                Some(p) => p,
                None => return write_response(&mut stream, "404 Not Found", "application/json", br#"{"ok":false,"error":"Host tidak ditemukan"}"#).await,
            };
            let staged = coord.storage.create_staging_path();
            let already = &buf[header_end..];
            let mut out = tokio::fs::File::create(&staged).await?;
            let mut written = 0usize;
            if !already.is_empty() {
                let take = already.len().min(content_length);
                out.write_all(&already[..take]).await?;
                written += take;
            }
            while written < content_length {
                let to_read = (content_length - written).min(tmp.len());
                let n = stream.read(&mut tmp[..to_read]).await?;
                if n == 0 {
                    break;
                }
                out.write_all(&tmp[..n]).await?;
                written += n;
            }
            out.flush().await?;
            drop(out);

            let sha = match crate::storage::compute_sha256(&staged) {
                Ok(h) => h,
                Err(_) => {
                    let _ = std::fs::remove_file(&staged);
                    return write_response(&mut stream, "500 Internal Server Error", "application/json", br#"{"ok":false}"#).await;
                }
            };

            let addr = std::net::SocketAddr::new(host.ip, host.tcp_port);
            let mut tcp = match tokio::time::timeout(std::time::Duration::from_secs(5), TcpStream::connect(addr)).await {
                Ok(Ok(s)) => s,
                _ => {
                    let _ = std::fs::remove_file(&staged);
                    return write_response(&mut stream, "502 Bad Gateway", "application/json", br#"{"ok":false}"#).await;
                }
            };
            let _ = tcp.set_nodelay(true);
            let frame = crate::protocol::Frame::FilePush {
                rel_path: file_name.clone(),
                size: written as u64,
                sha256: sha,
                sender_name: coord.config.device_name.clone(),
            };
            if crate::protocol::write_frame(&mut tcp, &frame).await.is_err() {
                let _ = std::fs::remove_file(&staged);
                return write_response(&mut stream, "502 Bad Gateway", "application/json", br#"{"ok":false}"#).await;
            }
            let mut reader = tokio::fs::File::open(&staged).await?;
            let mut fbuf = vec![0u8; 64 * 1024];
            while let Ok(n) = reader.read(&mut fbuf).await {
                if n == 0 {
                    break;
                }
                if tcp.write_all(&fbuf[..n]).await.is_err() {
                    break;
                }
            }
            let _ = tcp.flush().await;
            let _ = std::fs::remove_file(&staged);

            match crate::protocol::read_frame(&mut tcp).await {
                Ok(crate::protocol::Frame::Ack { status, saved_as }) => {
                    let body = serde_json::to_vec(&serde_json::json!({
                        "ok": true,
                        "status": status,
                        "saved_as": saved_as,
                        "host_name": host.device_name,
                    }))
                    .unwrap_or_else(|_| b"{}".to_vec());
                    write_response(&mut stream, "200 OK", "application/json", &body).await
                }
                _ => write_response(&mut stream, "502 Bad Gateway", "application/json", br#"{"ok":false}"#).await,
            }
        }
        ("POST", "/api/open-host-explorer") => {
            match coord.find_host_peer().await {
                Some(host) => {
                    let unc = crate::webdav::host_unc_path(
                        &host.ip.to_string(),
                        crate::webdav::DEFAULT_WEBDAV_PORT,
                    );
                    let _ = explorer::open_in_explorer(&unc);
                    write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await
                }
                None => write_response(&mut stream, "404 Not Found", "application/json", br#"{"ok":false}"#).await,
            }
        }
        ("POST", "/api/mount-host") => {
            match coord.find_host_peer().await {
                Some(host) => {
                    match explorer::mount_host_webdav_drive(
                        &host.ip.to_string(),
                        crate::webdav::DEFAULT_WEBDAV_PORT,
                        &coord.config.sync_dir,
                    ) {
                        Ok(letter) => {
                            let body = serde_json::to_vec(&serde_json::json!({
                                "ok": true,
                                "drive_letter": letter,
                            }))
                            .unwrap_or_else(|_| b"{}".to_vec());
                            write_response(&mut stream, "200 OK", "application/json", &body).await
                        }
                        Err(_) => {
                            // Fallback: open UNC WebDAV path directly in Explorer
                            let unc = crate::webdav::host_unc_path(
                                &host.ip.to_string(),
                                crate::webdav::DEFAULT_WEBDAV_PORT,
                            );
                            let _ = explorer::open_in_explorer(&unc);
                            write_response(
                                &mut stream,
                                "200 OK",
                                "application/json",
                                br#"{"ok":false,"fallback":true}"#,
                            )
                            .await
                        }
                    }
                }
                None => write_response(&mut stream, "404 Not Found", "application/json", br#"{"ok":false}"#).await,
            }
        }
        ("POST", "/api/unmount-host") => {
            if let Some(letter) = query.get("letter").and_then(|s| s.chars().next()) {
                let _ = explorer::unmount_host_webdav_drive(letter);
            }
            write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await
        }
        ("POST", "/api/upload") => {
            let file_name = query
                .get("name")
                .cloned()
                .unwrap_or_else(|| "file".to_string());
            let staged = coord.storage.create_staging_path();
            let already = &buf[header_end..];
            let mut out = tokio::fs::File::create(&staged).await?;
            let mut written = 0usize;
            if !already.is_empty() {
                let take = already.len().min(content_length);
                out.write_all(&already[..take]).await?;
                written += take;
            }
            while written < content_length {
                let to_read = (content_length - written).min(tmp.len());
                let n = stream.read(&mut tmp[..to_read]).await?;
                if n == 0 {
                    break;
                }
                out.write_all(&tmp[..n]).await?;
                written += n;
            }
            out.flush().await?;
            drop(out);

            let sha = match crate::storage::compute_sha256(&staged) {
                Ok(h) => h,
                Err(_) => {
                    let _ = std::fs::remove_file(&staged);
                    return write_response(&mut stream, "500 Internal Server Error", "application/json", br#"{"ok":false}"#).await;
                }
            };

            match coord
                .storage
                .commit_staged_file(&staged, &file_name, written as u64, &sha, &coord.config.device_name)
                .await
            {
                Ok(outcome) => {
                    let body = serde_json::to_vec(&serde_json::json!({
                        "status": outcome.status_code(),
                        "saved_as": outcome.saved_as(),
                    }))
                    .unwrap_or_else(|_| b"{}".to_vec());
                    write_response(&mut stream, "200 OK", "application/json", &body).await
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&staged);
                    write_response(&mut stream, "400 Bad Request", "application/json", br#"{"ok":false}"#).await
                }
            }
        }
        _ => write_response(&mut stream, "404 Not Found", "text/plain", b"Not Found").await,
    }
}

async fn write_response_cached(
    stream: &mut TcpStream,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: public, max-age=120\r\nConnection: close\r\n\r\n",
        content_type,
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

fn percent_encode_seg(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

async fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status,
        content_type,
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        }
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let (Some(a), Some(b)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((a << 4) | b);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn categorize_ext(ext: &str) -> &'static str {
    match ext {
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "csv" | "rtf" => "doc",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "cdr" | "mp4" | "mkv" | "mov" | "avi" | "mp3" | "wav" | "flac" => "media",
        _ => "other",
    }
}

fn format_unix_short(unix: u64) -> String {
    if unix == 0 {
        return "-".to_string();
    }
    let dt: Option<DateTime<Local>> = Local.timestamp_opt(unix as i64, 0).single();
    match dt {
        Some(d) => d.format("%d/%m %H:%M").to_string(),
        None => "-".to_string(),
    }
}
