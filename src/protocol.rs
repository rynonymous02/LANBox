use crate::config::SyncRole;
use crate::storage::FileMeta;
use serde::{Deserialize, Serialize};
use std::io;
use std::net::IpAddr;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const DISCOVERY_MAGIC: &str = "LANBOX1";
pub const MAX_FRAME_SIZE: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryBeacon {
    pub magic: String,
    pub device_id: String,
    pub device_name: String,
    pub tcp_port: u16,
    #[serde(default)]
    pub role: SyncRole,
}

#[derive(Debug, Clone)]
pub struct PeerInfo {
    #[allow(dead_code)]
    pub device_id: String,
    pub device_name: String,
    pub ip: IpAddr,
    pub tcp_port: u16,
    pub role: SyncRole,
    pub last_seen: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Frame {
    Hello {
        device_id: String,
        device_name: String,
        #[serde(default)]
        tcp_port: u16,
        #[serde(default)]
        role: SyncRole,
    },
    ListRequest,
    ListResponse {
        files: Vec<FileMeta>,
    },
    FilePush {
        rel_path: String,
        size: u64,
        sha256: String,
        sender_name: String,
    },
    FileRequest {
        rel_path: String,
    },
    Ack {
        status: String,
        saved_as: String,
    },
    Error {
        message: String,
    },
}

pub async fn write_frame(stream: &mut TcpStream, frame: &Frame) -> io::Result<()> {
    let payload = serde_json::to_vec(frame)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if payload.len() > MAX_FRAME_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Frame melebihi batas",
        ));
    }
    let len = payload.len() as u32;
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(&payload).await?;
    stream.flush().await
}

pub async fn read_frame(stream: &mut TcpStream) -> io::Result<Frame> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Ukuran frame tidak valid",
        ));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    serde_json::from_slice(&payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
