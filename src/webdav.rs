use crate::storage::{compute_sha256, should_ignore_name, StorageEngine};
use chrono::{DateTime, Utc};
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

pub const DEFAULT_WEBDAV_PORT: u16 = 47832;

pub async fn run_webdav_server(
    storage: StorageEngine,
    device_name: String,
    port: u16,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let addr: SocketAddr = format!("0.0.0.0:{}", port)
        .parse()
        .expect("valid webdav addr");
    let listener = TcpListener::bind(addr).await?;

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                if let Ok((stream, _)) = accepted {
                    let st = storage.clone();
                    let dn = device_name.clone();
                    tokio::spawn(async move {
                        let _ = handle_client(stream, st, dn).await;
                    });
                }
            }
        }
    }
    Ok(())
}

async fn handle_client(
    mut stream: TcpStream,
    storage: StorageEngine,
    device_name: String,
) -> io::Result<()> {
    let _ = stream.set_nodelay(true);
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
            return send_simple(&mut stream, "400 Bad Request", "Bad Request").await;
        }
    };

    let header_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_str.lines();
    let req_line = match lines.next() {
        Some(l) => l,
        None => return Ok(()),
    };
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_uri = parts.next().unwrap_or("/");

    let mut content_length: usize = 0;
    let mut depth = "1".to_string();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse().unwrap_or(0);
            } else if key.eq_ignore_ascii_case("depth") {
                depth = val.to_string();
            }
        }
    }

    let uri_path = raw_uri.split('?').next().unwrap_or("/");
    let decoded = percent_decode(uri_path);
    let rel_clean = decoded.trim_start_matches('/').trim_end_matches('/');

    match method {
        "OPTIONS" => {
            let resp = "HTTP/1.1 200 OK\r\n\
                DAV: 1, 2\r\n\
                MS-Author-Via: DAV\r\n\
                Allow: OPTIONS, GET, HEAD, PUT, MKCOL, PROPFIND\r\n\
                Content-Length: 0\r\n\
                Connection: close\r\n\r\n";
            stream.write_all(resp.as_bytes()).await?;
            stream.flush().await
        }
        "PROPFIND" => {
            let target = if rel_clean.is_empty() {
                storage.sync_dir.clone()
            } else {
                match storage.resolve_safe_path(rel_clean) {
                    Ok(p) => p,
                    Err(_) => return send_simple(&mut stream, "403 Forbidden", "Forbidden").await,
                }
            };
            if !target.exists() {
                return send_simple(&mut stream, "404 Not Found", "Not Found").await;
            }
            let xml = build_propfind_xml(&storage.sync_dir, &target, rel_clean, depth != "0");
            let body = xml.as_bytes();
            let header = format!(
                "HTTP/1.1 207 Multi-Status\r\n\
                 Content-Type: application/xml; charset=utf-8\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).await?;
            stream.write_all(body).await?;
            stream.flush().await
        }
        "GET" | "HEAD" => {
            if rel_clean.is_empty() {
                return send_simple(&mut stream, "200 OK", "LANBox WebDAV Host").await;
            }
            let target = match storage.resolve_safe_path(rel_clean) {
                Ok(p) => p,
                Err(_) => return send_simple(&mut stream, "403 Forbidden", "Forbidden").await,
            };
            if !target.exists() || !target.is_file() {
                return send_simple(&mut stream, "404 Not Found", "Not Found").await;
            }
            let meta = std::fs::metadata(&target)?;
            let last_mod = format_http_date(&meta);
            let header = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: application/octet-stream\r\n\
                 Content-Length: {}\r\n\
                 Last-Modified: {}\r\n\
                 Connection: close\r\n\r\n",
                meta.len(),
                last_mod
            );
            stream.write_all(header.as_bytes()).await?;
            if method == "GET" {
                let mut f = File::open(&target).await?;
                let mut fbuf = vec![0u8; 64 * 1024];
                loop {
                    let n = f.read(&mut fbuf).await?;
                    if n == 0 {
                        break;
                    }
                    stream.write_all(&fbuf[..n]).await?;
                }
            }
            stream.flush().await
        }
        "MKCOL" => {
            if rel_clean.is_empty() {
                return send_simple(&mut stream, "405 Method Not Allowed", "Exists").await;
            }
            let target = match storage.resolve_safe_path(rel_clean) {
                Ok(p) => p,
                Err(_) => return send_simple(&mut stream, "403 Forbidden", "Forbidden").await,
            };
            if target.exists() {
                return send_simple(&mut stream, "405 Method Not Allowed", "Exists").await;
            }
            std::fs::create_dir_all(&target)?;
            send_simple(&mut stream, "201 Created", "Created").await
        }
        "PUT" => {
            if rel_clean.is_empty() {
                return send_simple(&mut stream, "400 Bad Request", "Invalid path").await;
            }
            let staged = storage.create_staging_path();
            let already = &buf[header_end..];
            let mut out = File::create(&staged).await?;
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

            let sha = match compute_sha256(&staged) {
                Ok(h) => h,
                Err(_) => {
                    let _ = std::fs::remove_file(&staged);
                    return send_simple(&mut stream, "500 Internal Server Error", "Error").await;
                }
            };

            match storage
                .commit_staged_file(&staged, rel_clean, written as u64, &sha, &format!("DAV-{}", device_name))
                .await
            {
                Ok(_) => send_simple(&mut stream, "201 Created", "Created").await,
                Err(_) => {
                    let _ = std::fs::remove_file(&staged);
                    send_simple(&mut stream, "403 Forbidden", "Rejected").await
                }
            }
        }
        "DELETE" => {
            // Protect central Host vault from accidental remote deletion via Explorer.
            send_simple(&mut stream, "403 Forbidden", "Delete disabled").await
        }
        "PROPPATCH" | "LOCK" | "UNLOCK" => {
            send_simple(&mut stream, "200 OK", "").await
        }
        _ => send_simple(&mut stream, "405 Method Not Allowed", "Unsupported").await,
    }
}

fn build_propfind_xml(root: &Path, target: &Path, rel_clean: &str, include_children: bool) -> String {
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">"#,
    );

    let root_href = if rel_clean.is_empty() {
        "/".to_string()
    } else if target.is_dir() {
        format!("/{}/", percent_encode_path(rel_clean))
    } else {
        format!("/{}", percent_encode_path(rel_clean))
    };
    xml.push_str(&prop_entry(target, &root_href));

    if include_children && target.is_dir() {
        if let Ok(entries) = std::fs::read_dir(target) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if should_ignore_name(&name) {
                    continue;
                }
                let child = entry.path();
                if let Ok(rel) = child.strip_prefix(root) {
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    let href = if child.is_dir() {
                        format!("/{}/", percent_encode_path(&rel_str))
                    } else {
                        format!("/{}", percent_encode_path(&rel_str))
                    };
                    xml.push_str(&prop_entry(&child, &href));
                }
            }
        }
    }

    xml.push_str("</D:multistatus>");
    xml
}

fn prop_entry(path: &Path, href: &str) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "LANBox".to_string());
    let is_dir = path.is_dir();
    let meta = std::fs::metadata(path).ok();
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let last_mod = meta
        .as_ref()
        .map(format_http_date)
        .unwrap_or_else(|| "Thu, 01 Jan 1970 00:00:00 GMT".to_string());
    let rtype = if is_dir { "<D:collection/>" } else { "" };

    format!(
        "<D:response>\
           <D:href>{}</D:href>\
           <D:propstat>\
             <D:prop>\
               <D:displayname>{}</D:displayname>\
               <D:resourcetype>{}</D:resourcetype>\
               <D:getcontentlength>{}</D:getcontentlength>\
               <D:getlastmodified>{}</D:getlastmodified>\
             </D:prop>\
             <D:status>HTTP/1.1 200 OK</D:status>\
           </D:propstat>\
         </D:response>",
        xml_escape(href),
        xml_escape(&name),
        rtype,
        if is_dir { 0 } else { size },
        last_mod
    )
}

fn format_http_date(meta: &std::fs::Metadata) -> String {
    let dt: DateTime<Utc> = meta
        .modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(Utc::now);
    dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

async fn send_simple(stream: &mut TcpStream, status: &str, body: &str) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status,
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.flush().await
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(a), Some(b)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((a << 4) | b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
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

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn host_unc_path(host_ip: &str, port: u16) -> PathBuf {
    PathBuf::from(format!(r"\\{}@{}\DavWWWRoot", host_ip, port))
}
