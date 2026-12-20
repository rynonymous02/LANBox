use crate::config::{AppConfig, SyncRole};
use crate::protocol::{
    read_frame, write_frame, DiscoveryBeacon, Frame, PeerInfo, DISCOVERY_MAGIC,
};
use crate::storage::{FileMeta, StorageEngine};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{watch, Mutex};

const PEER_TTL: Duration = Duration::from_secs(15);
const BEACON_INTERVAL: Duration = Duration::from_secs(3);
const SCAN_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct UiSnapshot {
    pub running: bool,
    pub peer_count: usize,
    pub status: String,
    pub activity: String,
    pub drive_letter: Option<char>,
    pub role: SyncRole,
}

impl Default for UiSnapshot {
    fn default() -> Self {
        Self {
            running: false,
            peer_count: 0,
            status: "Siap.".to_string(),
            activity: "-".to_string(),
            drive_letter: None,
            role: SyncRole::Both,
        }
    }
}

#[derive(Clone)]
pub struct SyncCoordinator {
    pub config: AppConfig,
    pub storage: StorageEngine,
    peers: Arc<Mutex<HashMap<String, PeerInfo>>>,
    running: Arc<AtomicBool>,
    snapshot: Arc<Mutex<UiSnapshot>>,
    role: Arc<Mutex<SyncRole>>,
    shutdown_tx: Arc<Mutex<Option<watch::Sender<bool>>>>,
}

impl SyncCoordinator {
    pub fn new(config: AppConfig) -> io::Result<Self> {
        let storage = StorageEngine::new(config.sync_dir.clone())?;
        storage.cleanup_staging();
        let initial_role = config.role;
        let snapshot = UiSnapshot {
            running: false,
            peer_count: 0,
            status: "Siap.".to_string(),
            activity: "-".to_string(),
            drive_letter: config.drive_letter,
            role: initial_role,
        };
        Ok(Self {
            config,
            storage,
            peers: Arc::new(Mutex::new(HashMap::new())),
            running: Arc::new(AtomicBool::new(false)),
            snapshot: Arc::new(Mutex::new(snapshot)),
            role: Arc::new(Mutex::new(initial_role)),
            shutdown_tx: Arc::new(Mutex::new(None)),
        })
    }

    pub async fn role(&self) -> SyncRole {
        *self.role.lock().await
    }

    pub async fn set_role(&self, new_role: SyncRole) {
        *self.role.lock().await = new_role;
        {
            let mut snap = self.snapshot.lock().await;
            snap.role = new_role;
            snap.activity = format!("Peran: {}.", new_role.label());
        }
        if self.is_running() {
            self.refresh_explorer_pin_target().await;
        }
    }

    pub async fn refresh_explorer_pin_target(&self) {
        let my_role = self.role().await;
        if matches!(my_role, SyncRole::Receiver) {
            if let Some(host) = self.find_host_peer().await {
                let unc = crate::webdav::host_unc_path(
                    &host.ip.to_string(),
                    crate::webdav::DEFAULT_WEBDAV_PORT,
                );
                let _ = crate::explorer::pin_to_explorer_target(&self.config.sync_dir, &unc);
            } else {
                // Receiver never falls back to pinning the local folder; wait for a Host pair.
                let _ = crate::explorer::unpin_from_explorer();
            }
            return;
        }
        let _ = crate::explorer::pin_to_explorer(&self.config.sync_dir);
    }

    pub async fn snapshot(&self) -> UiSnapshot {
        self.snapshot.lock().await.clone()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub async fn set_activity(&self, text: impl Into<String>) {
        self.snapshot.lock().await.activity = text.into();
    }

    pub async fn set_drive_letter(&self, letter: Option<char>) {
        self.snapshot.lock().await.drive_letter = letter;
    }

    pub async fn list_peers(&self) -> Vec<PeerInfo> {
        let mut peers = self.peers.lock().await;
        peers.retain(|_, p| p.last_seen.elapsed() <= PEER_TTL);
        peers.values().cloned().collect()
    }

    pub async fn start(&self) -> io::Result<()> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        let (tx, rx) = watch::channel(false);
        *self.shutdown_tx.lock().await = Some(tx);

        {
            let mut snap = self.snapshot.lock().await;
            snap.running = true;
            snap.status = "Aktif.".to_string();
            snap.activity = "Menunggu perangkat.".to_string();
        }

        let tcp_addr: SocketAddr = format!("0.0.0.0:{}", self.config.listen_port)
            .parse()
            .expect("valid tcp addr");
        let listener = match TcpListener::bind(tcp_addr).await {
            Ok(l) => l,
            Err(e) => {
                self.running.store(false, Ordering::SeqCst);
                let mut snap = self.snapshot.lock().await;
                snap.running = false;
                snap.status = "Gagal memulai.".to_string();
                snap.activity = "Jaringan sedang dipakai.".to_string();
                return Err(e);
            }
        };

        // Initial local scan
        let _ = self.storage.scan_local_files(&self.config.device_name).await;

        // Task 1: TCP receiver
        let self_tcp = self.clone();
        let mut rx_tcp = rx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = rx_tcp.changed() => {
                        if *rx_tcp.borrow() { break; }
                    }
                    accepted = listener.accept() => {
                        if let Ok((stream, addr)) = accepted {
                            let handler = self_tcp.clone();
                            tokio::spawn(async move {
                                let _ = handler.handle_connection(stream, addr.ip()).await;
                            });
                        }
                    }
                }
            }
        });

        // Task 2: UDP discovery broadcaster + listener
        let self_disc = self.clone();
        let mut rx_disc = rx.clone();
        tokio::spawn(async move {
            let _ = self_disc.run_discovery_loop(&mut rx_disc).await;
        });

        // Task 3: Local folder watcher & anti-overwrite sync loop
        let self_watch = self.clone();
        let mut rx_watch = rx.clone();
        tokio::spawn(async move {
            let _ = self_watch.run_watcher_loop(&mut rx_watch).await;
        });

        // Task 4: Local WebDAV server so Receiver desktops can browse/mount Host in Windows Explorer
        let st_dav = self.storage.clone();
        let dn_dav = self.config.device_name.clone();
        let rx_dav = rx;
        tokio::spawn(async move {
            let _ = crate::webdav::run_webdav_server(
                st_dav,
                dn_dav,
                crate::webdav::DEFAULT_WEBDAV_PORT,
                rx_dav,
            )
            .await;
        });

        Ok(())
    }

    pub async fn stop(&self) {
        if !self.running.swap(false, Ordering::SeqCst) {
            return;
        }
        if let Some(tx) = self.shutdown_tx.lock().await.take() {
            let _ = tx.send(true);
        }
        let mut snap = self.snapshot.lock().await;
        snap.running = false;
        snap.status = "Berhenti.".to_string();
        snap.activity = "-".to_string();
        snap.peer_count = 0;
        self.peers.lock().await.clear();
    }

    async fn run_discovery_loop(&self, rx: &mut watch::Receiver<bool>) -> io::Result<()> {
        let bind_addr = format!("0.0.0.0:{}", self.config.discovery_port);
        let socket = UdpSocket::bind(&bind_addr).await?;
        socket.set_broadcast(true)?;

        let broadcast_target: SocketAddr =
            format!("255.255.255.255:{}", self.config.discovery_port)
                .parse()
                .expect("valid broadcast addr");
        let subnet_broadcast = detect_subnet_broadcast(self.config.discovery_port);

        let mut recv_buf = [0u8; 2048];
        let mut ticker = tokio::time::interval(BEACON_INTERVAL);

        loop {
            tokio::select! {
                _ = rx.changed() => {
                    if *rx.borrow() { break; }
                }
                _ = ticker.tick() => {
                    let current_role = self.role().await;
                    let beacon = DiscoveryBeacon {
                        magic: DISCOVERY_MAGIC.to_string(),
                        device_id: self.config.device_id.clone(),
                        device_name: self.config.device_name.clone(),
                        tcp_port: self.config.listen_port,
                        role: current_role,
                    };
                    if let Ok(beacon_bytes) = serde_json::to_vec(&beacon) {
                        let _ = socket.send_to(&beacon_bytes, broadcast_target).await;
                        if let Some(sb) = subnet_broadcast {
                            if sb != broadcast_target {
                                let _ = socket.send_to(&beacon_bytes, sb).await;
                            }
                        }
                        // Also send direct unicast beacons to known peers to survive AP broadcast filtering.
                        let known_addrs: Vec<SocketAddr> = {
                            let peers = self.peers.lock().await;
                            peers
                                .values()
                                .map(|p| SocketAddr::new(p.ip, self.config.discovery_port))
                                .collect()
                        };
                        for addr in known_addrs {
                            let _ = socket.send_to(&beacon_bytes, addr).await;
                        }
                    }
                    let (count, lost_host) = {
                        let mut peers = self.peers.lock().await;
                        let had_host = peers.values().any(|p| matches!(p.role, SyncRole::Host));
                        peers.retain(|_, p| p.last_seen.elapsed() <= PEER_TTL);
                        let has_host = peers.values().any(|p| matches!(p.role, SyncRole::Host));
                        (peers.len(), had_host && !has_host)
                    };
                    self.snapshot.lock().await.peer_count = count;
                    if lost_host && matches!(self.role().await, SyncRole::Receiver) {
                        let _ = crate::explorer::unpin_from_explorer();
                    }
                }
                res = socket.recv_from(&mut recv_buf) => {
                    if let Ok((n, src)) = res {
                        if let Ok(parsed) = serde_json::from_slice::<DiscoveryBeacon>(&recv_buf[..n]) {
                            if parsed.magic == DISCOVERY_MAGIC && parsed.device_id != self.config.device_id {
                                let is_new = {
                                    let mut peers = self.peers.lock().await;
                                    let existed = peers.contains_key(&parsed.device_id);
                                    peers.insert(parsed.device_id.clone(), PeerInfo {
                                        device_id: parsed.device_id.clone(),
                                        device_name: parsed.device_name.clone(),
                                        ip: src.ip(),
                                        tcp_port: parsed.tcp_port,
                                        role: parsed.role,
                                        last_seen: Instant::now(),
                                    });
                                    self.snapshot.lock().await.peer_count = peers.len();
                                    !existed
                                };

                                // Direct unicast reply so the sender discovers us even if broadcasts are one-way.
                                if is_new {
                                    let reply_beacon = DiscoveryBeacon {
                                        magic: DISCOVERY_MAGIC.to_string(),
                                        device_id: self.config.device_id.clone(),
                                        device_name: self.config.device_name.clone(),
                                        tcp_port: self.config.listen_port,
                                        role: self.role().await,
                                    };
                                    if let Ok(rb) = serde_json::to_vec(&reply_beacon) {
                                        let _ = socket.send_to(&rb, src).await;
                                    }

                                    let peer = PeerInfo {
                                        device_id: parsed.device_id,
                                        device_name: parsed.device_name,
                                        ip: src.ip(),
                                        tcp_port: parsed.tcp_port,
                                        role: parsed.role,
                                        last_seen: Instant::now(),
                                    };
                                    self.set_activity(format!("Terhubung: {}", peer.device_name)).await;
                                    let my_role = self.role().await;
                                    if matches!(my_role, SyncRole::Receiver) && matches!(peer.role, SyncRole::Host) {
                                        let unc = crate::webdav::host_unc_path(
                                            &peer.ip.to_string(),
                                            crate::webdav::DEFAULT_WEBDAV_PORT,
                                        );
                                        let _ = crate::explorer::pin_to_explorer_target(&self.config.sync_dir, &unc);
                                    }
                                    if matches!(my_role, SyncRole::Both) && matches!(peer.role, SyncRole::Both) {
                                        let me = self.clone();
                                        tokio::spawn(async move {
                                            let _ = me.push_all_local_to_peer(&peer).await;
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn run_watcher_loop(&self, rx: &mut watch::Receiver<bool>) -> io::Result<()> {
        let mut known_hashes: HashMap<String, String> = self
            .storage
            .known_manifest()
            .await
            .files
            .into_iter()
            .map(|(k, v)| (k, v.sha256))
            .collect();

        let mut pending_sizes: HashMap<String, u64> = HashMap::new();
        let mut ticker = tokio::time::interval(SCAN_INTERVAL);

        loop {
            tokio::select! {
                _ = rx.changed() => {
                    if *rx.borrow() { break; }
                }
                _ = ticker.tick() => {
                    if let Ok(files) = self.storage.scan_local_files(&self.config.device_name).await {
                        let mut changed_files = Vec::new();
                        let mut next_pending = HashMap::new();

                        for meta in files {
                            let is_changed = match known_hashes.get(&meta.rel_path) {
                                Some(old_hash) => old_hash != &meta.sha256,
                                None => true,
                            };
                            if is_changed {
                                match pending_sizes.get(&meta.rel_path) {
                                    Some(&prev_size) if prev_size == meta.size => {
                                        known_hashes.insert(meta.rel_path.clone(), meta.sha256.clone());
                                        changed_files.push(meta);
                                    }
                                    _ => {
                                        next_pending.insert(meta.rel_path.clone(), meta.size);
                                    }
                                }
                            }
                        }
                        pending_sizes = next_pending;

                        if !changed_files.is_empty() {
                            let my_role = self.role().await;
                            // Auto-push local changes only to Dua Arah (Both) peers.
                            if matches!(my_role, SyncRole::Both) {
                                let peers = self.list_peers().await;
                                for meta in changed_files {
                                    for peer in &peers {
                                        if !matches!(peer.role, SyncRole::Both) {
                                            continue;
                                        }
                                        let _ = self.push_file_to_peer(peer, &meta).await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn handle_connection(&self, mut stream: TcpStream, peer_ip: IpAddr) -> io::Result<()> {
        let _ = stream.set_nodelay(true);
        loop {
            let frame = match read_frame(&mut stream).await {
                Ok(f) => f,
                Err(_) => break,
            };

            match frame {
                Frame::Hello { device_id, device_name, tcp_port, role } => {
                    if device_id != self.config.device_id {
                        let port = if tcp_port == 0 { self.config.listen_port } else { tcp_port };
                        let mut peers = self.peers.lock().await;
                        peers.insert(device_id.clone(), PeerInfo {
                            device_id,
                            device_name,
                            ip: peer_ip,
                            tcp_port: port,
                            role,
                            last_seen: Instant::now(),
                        });
                        self.snapshot.lock().await.peer_count = peers.len();
                    }
                    let reply = Frame::Hello {
                        device_id: self.config.device_id.clone(),
                        device_name: self.config.device_name.clone(),
                        tcp_port: self.config.listen_port,
                        role: self.role().await,
                    };
                    write_frame(&mut stream, &reply).await?;
                }
                Frame::ListRequest => {
                    let files = self
                        .storage
                        .scan_local_files(&self.config.device_name)
                        .await
                        .unwrap_or_default();
                    write_frame(&mut stream, &Frame::ListResponse { files }).await?;
                }
                Frame::FileRequest { rel_path } => {
                    match self.storage.resolve_safe_path(&rel_path) {
                        Ok(abs) if abs.exists() && abs.is_file() => {
                            let size = std::fs::metadata(&abs).map(|m| m.len()).unwrap_or(0);
                            let sha256 = crate::storage::compute_sha256(&abs).unwrap_or_default();
                            write_frame(
                                &mut stream,
                                &Frame::FilePush {
                                    rel_path,
                                    size,
                                    sha256,
                                    sender_name: self.config.device_name.clone(),
                                },
                            )
                            .await?;
                            let mut file = File::open(&abs).await?;
                            let mut buf = vec![0u8; 64 * 1024];
                            loop {
                                let n = file.read(&mut buf).await?;
                                if n == 0 {
                                    break;
                                }
                                stream.write_all(&buf[..n]).await?;
                            }
                            stream.flush().await?;
                        }
                        _ => {
                            write_frame(
                                &mut stream,
                                &Frame::Error {
                                    message: "File tidak ditemukan".to_string(),
                                },
                            )
                            .await?;
                        }
                    }
                }
                Frame::FilePush {
                    rel_path,
                    size,
                    sha256,
                    sender_name,
                } => {
                    // Register TCP sender in peer table so reverse sync works even if UDP broadcasts are filtered.
                    let is_new_tcp_peer = {
                        let mut peers = self.peers.lock().await;
                        let already_ip = peers.values().any(|p| p.ip == peer_ip);
                        if !already_ip && sender_name != self.config.device_name {
                            peers.insert(
                                format!("tcp-{}", peer_ip),
                                PeerInfo {
                                    device_id: format!("tcp-{}", peer_ip),
                                    device_name: sender_name.clone(),
                                    ip: peer_ip,
                                    tcp_port: self.config.listen_port,
                                    role: SyncRole::Both,
                                    last_seen: Instant::now(),
                                },
                            );
                            self.snapshot.lock().await.peer_count = peers.len();
                            true
                        } else {
                            false
                        }
                    };
                    if is_new_tcp_peer && matches!(self.role().await, SyncRole::Both) {
                        let reverse_peer = PeerInfo {
                            device_id: format!("tcp-{}", peer_ip),
                            device_name: sender_name.clone(),
                            ip: peer_ip,
                            tcp_port: self.config.listen_port,
                            role: SyncRole::Both,
                            last_seen: Instant::now(),
                        };
                        let me = self.clone();
                        tokio::spawn(async move {
                            let _ = me.push_all_local_to_peer(&reverse_peer).await;
                        });
                    }

                    let staged = self.storage.create_staging_path();
                    let mut out_file = File::create(&staged).await?;
                    let mut remaining = size;
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut read_ok = true;

                    while remaining > 0 {
                        let to_read = (remaining as usize).min(buf.len());
                        match stream.read_exact(&mut buf[..to_read]).await {
                            Ok(_) => {
                                out_file.write_all(&buf[..to_read]).await?;
                                remaining -= to_read as u64;
                            }
                            Err(_) => {
                                read_ok = false;
                                break;
                            }
                        }
                    }
                    out_file.flush().await?;
                    drop(out_file);

                    if !read_ok {
                        let _ = std::fs::remove_file(&staged);
                        let _ = write_frame(
                            &mut stream,
                            &Frame::Error {
                                message: "Transfer terputus".to_string(),
                            },
                        )
                        .await;
                        break;
                    }

                    // Accept uploads on Host and Both; Receiver accepts downloads/pushes too.
                    match self
                        .storage
                        .commit_staged_file(&staged, &rel_path, size, &sha256, &sender_name)
                        .await
                    {
                        Ok(outcome) => {
                            let status = outcome.status_code().to_string();
                            let saved_as = outcome.saved_as().to_string();
                            let display_name = Path::new(&saved_as)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| saved_as.clone());

                            match status.as_str() {
                                "ok" => self.set_activity(format!("Diterima: {}", display_name)).await,
                                "conflict_renamed" => {
                                    self.set_activity(format!("Konflik aman: {}", display_name))
                                        .await
                                }
                                _ => {}
                            }

                            write_frame(&mut stream, &Frame::Ack { status, saved_as }).await?;
                        }
                        Err(_) => {
                            let _ = std::fs::remove_file(&staged);
                            write_frame(
                                &mut stream,
                                &Frame::Error {
                                    message: "File ditolak".to_string(),
                                },
                            )
                            .await?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub async fn push_all_local_to_peer(&self, peer: &PeerInfo) -> io::Result<()> {
        let local_files = self
            .storage
            .scan_local_files(&self.config.device_name)
            .await?;
        for meta in local_files {
            let _ = self.push_file_to_peer(peer, &meta).await;
        }
        Ok(())
    }

    pub async fn push_file_to_peer(&self, peer: &PeerInfo, meta: &FileMeta) -> io::Result<String> {
        let abs = self.storage.resolve_safe_path(&meta.rel_path)?;
        if !abs.exists() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "File tidak ditemukan"));
        }

        let addr = SocketAddr::new(peer.ip, peer.tcp_port);
        let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Koneksi batas waktu"))??;
        let _ = stream.set_nodelay(true);

        write_frame(
            &mut stream,
            &Frame::FilePush {
                rel_path: meta.rel_path.clone(),
                size: meta.size,
                sha256: meta.sha256.clone(),
                sender_name: self.config.device_name.clone(),
            },
        )
        .await?;

        let mut file = File::open(&abs).await?;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            stream.write_all(&buf[..n]).await?;
        }
        stream.flush().await?;

        match read_frame(&mut stream).await? {
            Frame::Ack { status, saved_as } => {
                if status == "ok" || status == "conflict_renamed" {
                    let display_name = Path::new(&saved_as)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or(saved_as);
                    self.set_activity(format!("Terkirim: {}", display_name)).await;
                }
                Ok(status)
            }
            Frame::Error { message } => Err(io::Error::new(io::ErrorKind::Other, message)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Respon tidak valid",
            )),
        }
    }

    pub async fn fetch_peer_files(&self, peer: &PeerInfo) -> io::Result<Vec<FileMeta>> {
        let addr = SocketAddr::new(peer.ip, peer.tcp_port);
        let mut stream = tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(addr))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Koneksi batas waktu"))??;
        let _ = stream.set_nodelay(true);
        write_frame(&mut stream, &Frame::ListRequest).await?;
        match read_frame(&mut stream).await? {
            Frame::ListResponse { files } => Ok(files),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "Respon tidak valid")),
        }
    }

    pub async fn download_file_from_peer(&self, peer: &PeerInfo, rel_path: &str) -> io::Result<(String, String)> {
        let addr = SocketAddr::new(peer.ip, peer.tcp_port);
        let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Koneksi batas waktu"))??;
        let _ = stream.set_nodelay(true);
        write_frame(
            &mut stream,
            &Frame::FileRequest {
                rel_path: rel_path.to_string(),
            },
        )
        .await?;

        match read_frame(&mut stream).await? {
            Frame::FilePush {
                rel_path: resp_rel,
                size,
                sha256,
                sender_name,
            } => {
                let staged = self.storage.create_staging_path();
                let mut out_file = File::create(&staged).await?;
                let mut remaining = size;
                let mut buf = vec![0u8; 64 * 1024];
                while remaining > 0 {
                    let to_read = (remaining as usize).min(buf.len());
                    stream.read_exact(&mut buf[..to_read]).await?;
                    out_file.write_all(&buf[..to_read]).await?;
                    remaining -= to_read as u64;
                }
                out_file.flush().await?;
                drop(out_file);

                let outcome = self
                    .storage
                    .commit_staged_file(&staged, &resp_rel, size, &sha256, &sender_name)
                    .await?;
                self.set_activity(format!("Diunduh: {}", outcome.saved_as())).await;
                Ok((outcome.status_code().to_string(), outcome.saved_as().to_string()))
            }
            Frame::Error { message } => Err(io::Error::new(io::ErrorKind::Other, message)),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "Respon tidak valid")),
        }
    }

    pub async fn find_peer_by_name(&self, name: &str) -> Option<PeerInfo> {
        let peers = self.list_peers().await;
        peers.into_iter().find(|p| p.device_name.eq_ignore_ascii_case(name))
    }

    pub async fn find_host_peer(&self) -> Option<PeerInfo> {
        let peers = self.list_peers().await;
        peers
            .iter()
            .find(|p| matches!(p.role, SyncRole::Host))
            .cloned()
            .or_else(|| peers.into_iter().next())
    }
}

fn detect_subnet_broadcast(port: u16) -> Option<SocketAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = sock.connect("8.8.8.8:80");
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => {
            let o = ip.octets();
            Some(SocketAddr::new(
                IpAddr::V4(std::net::Ipv4Addr::new(o[0], o[1], o[2], 255)),
                port,
            ))
        }
        _ => None,
    }
}
