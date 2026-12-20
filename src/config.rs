use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const APP_NAME: &str = "LANBox";
pub const INTERNAL_DIR: &str = ".lanbox";
pub const ARCHIVE_DIR: &str = "archive";
pub const STAGING_DIR: &str = "staging";
pub const CONFIG_FILE: &str = "config.json";

pub const DEFAULT_TCP_PORT: u16 = 47831;
pub const DEFAULT_UDP_PORT: u16 = 47830;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncRole {
    Both,
    Host,
    Receiver,
}

impl Default for SyncRole {
    fn default() -> Self {
        SyncRole::Both
    }
}

impl SyncRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            SyncRole::Both => "both",
            SyncRole::Host => "host",
            SyncRole::Receiver => "receiver",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            SyncRole::Both => "Dua Arah",
            SyncRole::Host => "Host",
            SyncRole::Receiver => "Receiver",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "host" | "sender" => SyncRole::Host,
            "receiver" | "recv" => SyncRole::Receiver,
            _ => SyncRole::Both,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub device_id: String,
    pub device_name: String,
    pub sync_dir: PathBuf,
    pub listen_port: u16,
    pub discovery_port: u16,
    pub drive_letter: Option<char>,
    pub explorer_pinned: bool,
    #[serde(default)]
    pub role: SyncRole,
    #[serde(default)]
    pub auto_startup: bool,
}

impl AppConfig {
    pub fn default_sync_dir() -> PathBuf {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            return PathBuf::from(profile).join(APP_NAME);
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(APP_NAME);
        }
        PathBuf::from(".").join(APP_NAME)
    }

    pub fn detect_device_name() -> String {
        let raw = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "PC-Local".to_string());
        sanitize_label(&raw)
    }

    pub fn internal_dir(&self) -> PathBuf {
        self.sync_dir.join(INTERNAL_DIR)
    }

    pub fn archive_dir(&self) -> PathBuf {
        self.internal_dir().join(ARCHIVE_DIR)
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.internal_dir().join(STAGING_DIR)
    }

    pub fn config_path(&self) -> PathBuf {
        self.internal_dir().join(CONFIG_FILE)
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.sync_dir)?;
        fs::create_dir_all(self.internal_dir())?;
        fs::create_dir_all(self.archive_dir())?;
        fs::create_dir_all(self.staging_dir())?;
        hide_internal_dir(&self.internal_dir());
        Ok(())
    }

    pub fn load_or_create() -> std::io::Result<Self> {
        let base_dir = Self::default_sync_dir();
        Self::load_or_create_in(base_dir)
    }

    pub fn load_or_create_in(sync_dir: PathBuf) -> std::io::Result<Self> {
        let cfg_path = sync_dir.join(INTERNAL_DIR).join(CONFIG_FILE);
        if cfg_path.exists() {
            if let Ok(raw) = fs::read_to_string(&cfg_path) {
                if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&raw) {
                    cfg.sync_dir = sync_dir;
                    cfg.ensure_dirs()?;
                    return Ok(cfg);
                }
            }
        }

        let cfg = AppConfig {
            device_id: Uuid::new_v4().to_string(),
            device_name: Self::detect_device_name(),
            sync_dir,
            listen_port: DEFAULT_TCP_PORT,
            discovery_port: DEFAULT_UDP_PORT,
            drive_letter: None,
            explorer_pinned: false,
            role: SyncRole::Both,
            auto_startup: false,
        };
        cfg.ensure_dirs()?;
        cfg.save()?;
        Ok(cfg)
    }

    pub fn save(&self) -> std::io::Result<()> {
        fs::create_dir_all(self.internal_dir())?;
        let data = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = self.internal_dir().join("config.json.tmp");
        fs::write(&tmp, data)?;
        fs::rename(&tmp, self.config_path())?;
        Ok(())
    }
}

pub fn sanitize_label(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch.is_whitespace() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '_' || c == '.');
    if trimmed.is_empty() {
        "Peer".to_string()
    } else if trimmed.len() > 32 {
        trimmed[..32].to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(windows)]
fn hide_internal_dir(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, INVALID_FILE_ATTRIBUTES,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let attrs = GetFileAttributesW(wide.as_ptr());
        if attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_HIDDEN) == 0 {
            SetFileAttributesW(wide.as_ptr(), attrs | FILE_ATTRIBUTE_HIDDEN);
        }
    }
}

#[cfg(not(windows))]
fn hide_internal_dir(_path: &Path) {}
