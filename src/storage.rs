use crate::config::{sanitize_label, ARCHIVE_DIR, INTERNAL_DIR, STAGING_DIR};
use chrono::Local;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMeta {
    pub rel_path: String,
    pub size: u64,
    pub sha256: String,
    pub modified_unix: u64,
    pub sender: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveEntry {
    pub original_rel_path: String,
    pub archive_rel_path: String,
    pub sha256: String,
    pub size: u64,
    pub archived_at: String,
    pub incoming_sender: String,
    pub incoming_saved_as: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Manifest {
    pub files: BTreeMap<String, FileMeta>,
    pub archive: Vec<ArchiveEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Created { saved_as: String },
    SkippedIdentical { saved_as: String },
    ConflictRenamed { saved_as: String, archived_as: String },
}

impl SaveOutcome {
    pub fn saved_as(&self) -> &str {
        match self {
            SaveOutcome::Created { saved_as }
            | SaveOutcome::SkippedIdentical { saved_as }
            | SaveOutcome::ConflictRenamed { saved_as, .. } => saved_as,
        }
    }

    pub fn status_code(&self) -> &'static str {
        match self {
            SaveOutcome::Created { .. } => "ok",
            SaveOutcome::SkippedIdentical { .. } => "skip_identical",
            SaveOutcome::ConflictRenamed { .. } => "conflict_renamed",
        }
    }
}

#[derive(Clone)]
pub struct StorageEngine {
    pub sync_dir: PathBuf,
    internal_dir: PathBuf,
    archive_dir: PathBuf,
    staging_dir: PathBuf,
    manifest_path: PathBuf,
    manifest: Arc<Mutex<Manifest>>,
    path_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
}

impl StorageEngine {
    pub fn new(sync_dir: PathBuf) -> io::Result<Self> {
        let internal_dir = sync_dir.join(INTERNAL_DIR);
        let archive_dir = internal_dir.join(ARCHIVE_DIR);
        let staging_dir = internal_dir.join(STAGING_DIR);
        let manifest_path = internal_dir.join("manifest.json");

        fs::create_dir_all(&sync_dir)?;
        fs::create_dir_all(&internal_dir)?;
        fs::create_dir_all(&archive_dir)?;
        fs::create_dir_all(&staging_dir)?;

        let manifest = if manifest_path.exists() {
            fs::read_to_string(&manifest_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Manifest>(&s).ok())
                .unwrap_or_default()
        } else {
            Manifest::default()
        };

        Ok(Self {
            sync_dir,
            internal_dir,
            archive_dir,
            staging_dir,
            manifest_path,
            manifest: Arc::new(Mutex::new(manifest)),
            path_locks: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn create_staging_path(&self) -> PathBuf {
        self.staging_dir.join(format!("{}.part", Uuid::new_v4()))
    }

    async fn lock_for_path(&self, rel_key: &str) -> Arc<Mutex<()>> {
        let mut map = self.path_locks.lock().await;
        map.entry(rel_key.to_ascii_lowercase())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub async fn commit_staged_file(
        &self,
        staged_path: &Path,
        requested_rel: &str,
        expected_size: u64,
        expected_sha256: &str,
        sender_name: &str,
    ) -> io::Result<SaveOutcome> {
        let clean_rel = validate_rel_path(requested_rel)?;
        let path_lock = self.lock_for_path(&clean_rel).await;
        let _guard = path_lock.lock().await;

        let staged_meta = fs::metadata(staged_path)?;
        if staged_meta.len() != expected_size {
            let _ = fs::remove_file(staged_path);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Ukuran file tidak sesuai",
            ));
        }

        let actual_sha256 = compute_sha256(staged_path)?;
        if !actual_sha256.eq_ignore_ascii_case(expected_sha256) {
            let _ = fs::remove_file(staged_path);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Integritas file tidak sesuai",
            ));
        }

        let target_path = self.sync_dir.join(to_native_rel(&clean_rel));
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let timestamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
        let safe_sender = sanitize_label(sender_name);

        let outcome = if !target_path.exists() {
            move_atomic(staged_path, &target_path)?;
            self.record_file(&clean_rel, expected_size, &actual_sha256, &safe_sender)
                .await?;
            SaveOutcome::Created {
                saved_as: clean_rel,
            }
        } else {
            let existing_hash = compute_sha256(&target_path)?;
            if existing_hash.eq_ignore_ascii_case(&actual_sha256) {
                let _ = fs::remove_file(staged_path);
                self.record_file(&clean_rel, expected_size, &actual_sha256, &safe_sender)
                    .await?;
                SaveOutcome::SkippedIdentical {
                    saved_as: clean_rel,
                }
            } else {
                // Anti-overwrite:
                // 1) Archive a snapshot copy of the existing file.
                // 2) Keep the existing file untouched at its original path.
                // 3) Store the incoming file under a guaranteed-unique safe name:
                //    stem__sender__timestamp.ext
                let existing_size = fs::metadata(&target_path)?.len();
                let archive_rel =
                    self.make_unique_archive_rel(&clean_rel, "prev", &timestamp);
                let archive_abs = self.archive_dir.join(to_native_rel(&archive_rel));
                if let Some(parent) = archive_abs.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(&target_path, &archive_abs)?;

                let conflict_rel =
                    self.make_unique_sync_rel(&clean_rel, &safe_sender, &timestamp);
                let conflict_abs = self.sync_dir.join(to_native_rel(&conflict_rel));
                if let Some(parent) = conflict_abs.parent() {
                    fs::create_dir_all(parent)?;
                }
                move_atomic(staged_path, &conflict_abs)?;

                self.record_conflict(
                    &clean_rel,
                    &archive_rel,
                    &existing_hash,
                    existing_size,
                    &safe_sender,
                    &conflict_rel,
                    expected_size,
                    &actual_sha256,
                )
                .await?;

                SaveOutcome::ConflictRenamed {
                    saved_as: conflict_rel,
                    archived_as: archive_rel,
                }
            }
        };

        Ok(outcome)
    }

    pub async fn ingest_local_copy(
        &self,
        source_path: &Path,
        requested_rel: &str,
        sender_name: &str,
    ) -> io::Result<SaveOutcome> {
        let staging = self.create_staging_path();
        let (size, sha) = copy_with_sha256(source_path, &staging)?;
        self.commit_staged_file(&staging, requested_rel, size, &sha, sender_name)
            .await
    }

    pub async fn scan_local_files(&self, own_sender: &str) -> io::Result<Vec<FileMeta>> {
        let mut found = Vec::new();
        walk_dir_recursive(&self.sync_dir, &self.sync_dir, &mut found)?;

        let mut manifest = self.manifest.lock().await;
        let mut live_keys = std::collections::HashSet::new();
        let mut result = Vec::with_capacity(found.len());
        let mut changed = false;

        for (rel_path, size, modified_unix, abs_path) in found {
            live_keys.insert(rel_path.clone());
            let cached = manifest.files.get(&rel_path);
            let sha256 = if let Some(entry) = cached {
                if entry.size == size && entry.modified_unix == modified_unix {
                    entry.sha256.clone()
                } else {
                    changed = true;
                    compute_sha256(&abs_path)?
                }
            } else {
                changed = true;
                compute_sha256(&abs_path)?
            };

            let sender = cached
                .map(|c| c.sender.clone())
                .unwrap_or_else(|| own_sender.to_string());

            let meta = FileMeta {
                rel_path: rel_path.clone(),
                size,
                sha256,
                modified_unix,
                sender,
            };
            manifest.files.insert(rel_path, meta.clone());
            result.push(meta);
        }

        let before = manifest.files.len();
        manifest.files.retain(|k, _| live_keys.contains(k));
        if manifest.files.len() != before {
            changed = true;
        }

        if changed {
            self.save_manifest_locked(&manifest)?;
        }

        Ok(result)
    }

    pub async fn known_manifest(&self) -> Manifest {
        self.manifest.lock().await.clone()
    }

    pub fn resolve_safe_path(&self, rel_path: &str) -> io::Result<PathBuf> {
        let clean = validate_rel_path(rel_path)?;
        Ok(self.sync_dir.join(to_native_rel(&clean)))
    }

    pub fn cleanup_staging(&self) {
        if let Ok(entries) = fs::read_dir(&self.staging_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    fn make_unique_sync_rel(&self, rel_path: &str, sender: &str, timestamp: &str) -> String {
        let (dir, stem, ext) = split_rel_parts(rel_path);
        for counter in 0u32..10_000 {
            let suffix = if counter == 0 {
                format!("{}__{}__{}", stem, sender, timestamp)
            } else {
                format!("{}__{}__{}_{}", stem, sender, timestamp, counter + 1)
            };
            let file_name = if ext.is_empty() {
                suffix
            } else {
                format!("{}.{}", suffix, ext)
            };
            let candidate = if dir.is_empty() {
                file_name
            } else {
                format!("{}/{}", dir, file_name)
            };
            let abs = self.sync_dir.join(to_native_rel(&candidate));
            if !abs.exists() {
                return candidate;
            }
        }
        format!("{}/{}__{}.bak", dir, stem, Uuid::new_v4())
            .trim_start_matches('/')
            .to_string()
    }

    fn make_unique_archive_rel(&self, rel_path: &str, tag: &str, timestamp: &str) -> String {
        let (dir, stem, ext) = split_rel_parts(rel_path);
        for counter in 0u32..10_000 {
            let suffix = if counter == 0 {
                format!("{}__{}__{}", stem, tag, timestamp)
            } else {
                format!("{}__{}__{}_{}", stem, tag, timestamp, counter + 1)
            };
            let file_name = if ext.is_empty() {
                suffix
            } else {
                format!("{}.{}", suffix, ext)
            };
            let candidate = if dir.is_empty() {
                file_name
            } else {
                format!("{}/{}", dir, file_name)
            };
            let abs = self.archive_dir.join(to_native_rel(&candidate));
            if !abs.exists() {
                return candidate;
            }
        }
        format!("{}__{}", Uuid::new_v4(), tag)
    }

    async fn record_file(
        &self,
        rel_path: &str,
        size: u64,
        sha256: &str,
        sender: &str,
    ) -> io::Result<()> {
        let abs = self.sync_dir.join(to_native_rel(rel_path));
        let modified_unix = file_mtime_unix(&abs);
        let mut manifest = self.manifest.lock().await;
        manifest.files.insert(
            rel_path.to_string(),
            FileMeta {
                rel_path: rel_path.to_string(),
                size,
                sha256: sha256.to_string(),
                modified_unix,
                sender: sender.to_string(),
            },
        );
        self.save_manifest_locked(&manifest)
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_conflict(
        &self,
        original_rel: &str,
        archive_rel: &str,
        existing_hash: &str,
        existing_size: u64,
        sender: &str,
        new_rel: &str,
        new_size: u64,
        new_hash: &str,
    ) -> io::Result<()> {
        let abs = self.sync_dir.join(to_native_rel(new_rel));
        let modified_unix = file_mtime_unix(&abs);
        let mut manifest = self.manifest.lock().await;
        manifest.archive.push(ArchiveEntry {
            original_rel_path: original_rel.to_string(),
            archive_rel_path: archive_rel.to_string(),
            sha256: existing_hash.to_string(),
            size: existing_size,
            archived_at: Local::now().to_rfc3339(),
            incoming_sender: sender.to_string(),
            incoming_saved_as: new_rel.to_string(),
        });
        manifest.files.insert(
            new_rel.to_string(),
            FileMeta {
                rel_path: new_rel.to_string(),
                size: new_size,
                sha256: new_hash.to_string(),
                modified_unix,
                sender: sender.to_string(),
            },
        );
        self.save_manifest_locked(&manifest)
    }

    fn save_manifest_locked(&self, manifest: &Manifest) -> io::Result<()> {
        let tmp = self.internal_dir.join("manifest.json.tmp");
        let content = serde_json::to_string_pretty(manifest)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp, content)?;
        if self.manifest_path.exists() {
            let _ = fs::remove_file(&self.manifest_path);
        }
        fs::rename(&tmp, &self.manifest_path)?;
        Ok(())
    }
}

pub fn validate_rel_path(input: &str) -> io::Result<String> {
    let normalized = input.replace('\\', "/");
    let trimmed = normalized.trim_start_matches('/');
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Path file kosong",
        ));
    }

    let mut clean_parts = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(os) => {
                let seg = os
                    .to_str()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Nama tidak valid"))?;
                if seg.is_empty()
                    || seg.ends_with('.')
                    || seg.ends_with(' ')
                    || seg.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Karakter nama file tidak valid",
                    ));
                }
                if is_windows_reserved(seg) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Nama file dicadangkan sistem",
                    ));
                }
                if seg.eq_ignore_ascii_case(INTERNAL_DIR) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Path internal ditolak",
                    ));
                }
                clean_parts.push(seg.to_string());
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Path tidak diizinkan",
                ));
            }
        }
    }

    if clean_parts.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Path file kosong",
        ));
    }

    Ok(clean_parts.join("/"))
}

fn is_windows_reserved(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn should_ignore_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == INTERNAL_DIR
        || lower == "desktop.ini"
        || lower == "thumbs.db"
        || lower.starts_with("~$")
        || lower.ends_with(".tmp")
        || lower.ends_with(".part")
        || lower.ends_with(".crdownload")
}

fn walk_dir_recursive(
    root: &Path,
    current: &Path,
    out: &mut Vec<(String, u64, u64, PathBuf)>,
) -> io::Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let file_name = entry.file_name().to_string_lossy().to_string();
        if should_ignore_name(&file_name) {
            continue;
        }
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_dir() {
            walk_dir_recursive(root, &path, out)?;
        } else if meta.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                let modified_unix = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                out.push((rel_str, meta.len(), modified_unix, path));
            }
        }
    }
    Ok(())
}

fn split_rel_parts(rel_path: &str) -> (String, String, String) {
    let (dir, filename) = match rel_path.rsplit_once('/') {
        Some((d, f)) => (d.to_string(), f),
        None => (String::new(), rel_path),
    };
    match filename.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (dir, stem.to_string(), ext.to_string()),
        _ => (dir, filename.to_string(), String::new()),
    }
}

fn to_native_rel(rel_path: &str) -> PathBuf {
    let mut pb = PathBuf::new();
    for part in rel_path.split('/') {
        if !part.is_empty() {
            pb.push(part);
        }
    }
    pb
}

fn move_atomic(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

fn file_mtime_unix(path: &Path) -> u64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .or_else(|| SystemTime::now().duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn compute_sha256(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn copy_with_sha256(src: &Path, dst: &Path) -> io::Result<(u64, String)> {
    let mut reader = File::open(src)?;
    let mut writer = File::create(dst)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    writer.flush()?;
    Ok((total, hex::encode(hasher.finalize())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lanbox_test_{}_{}", label, Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn test_anti_overwrite_creates_sender_copy_and_archives_original() {
        let root = temp_dir("conflict");
        let engine = StorageEngine::new(root.clone()).unwrap();

        let src1 = root.join(".lanbox/staging/a.txt");
        let src2 = root.join(".lanbox/staging/b.txt");
        fs::write(&src1, b"versi pertama").unwrap();
        fs::write(&src2, b"versi kedua").unwrap();

        let (sz1, sha1) = {
            let s = fs::metadata(&src1).unwrap().len();
            let h = compute_sha256(&src1).unwrap();
            (s, h)
        };
        let out1 = engine
            .commit_staged_file(&src1, "laporan.txt", sz1, &sha1, "PC-Andi")
            .await
            .unwrap();
        assert!(matches!(out1, SaveOutcome::Created { .. }));

        let (sz2, sha2) = {
            let s = fs::metadata(&src2).unwrap().len();
            let h = compute_sha256(&src2).unwrap();
            (s, h)
        };
        let out2 = engine
            .commit_staged_file(&src2, "laporan.txt", sz2, &sha2, "PC-Budi")
            .await
            .unwrap();
        match out2 {
            SaveOutcome::ConflictRenamed {
                saved_as,
                archived_as,
            } => {
                assert!(saved_as.starts_with("laporan__PC-Budi__"));
                assert!(saved_as.ends_with(".txt"));
                assert_eq!(fs::read_to_string(root.join("laporan.txt")).unwrap(), "versi pertama");
                assert_eq!(fs::read_to_string(root.join(&saved_as)).unwrap(), "versi kedua");
                assert_eq!(
                    fs::read_to_string(root.join(".lanbox/archive").join(&archived_as)).unwrap(),
                    "versi pertama"
                );
            }
            other => panic!("Expected ConflictRenamed, got {:?}", other),
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn test_identical_file_is_skipped() {
        let root = temp_dir("dedup");
        let engine = StorageEngine::new(root.clone()).unwrap();

        let src1 = root.join(".lanbox/staging/a.txt");
        let src2 = root.join(".lanbox/staging/b.txt");
        fs::write(&src1, b"konten sama").unwrap();
        fs::write(&src2, b"konten sama").unwrap();

        let sz = fs::metadata(&src1).unwrap().len();
        let sha = compute_sha256(&src1).unwrap();

        let out1 = engine
            .commit_staged_file(&src1, "dok.txt", sz, &sha, "PC-A")
            .await
            .unwrap();
        assert!(matches!(out1, SaveOutcome::Created { .. }));

        let out2 = engine
            .commit_staged_file(&src2, "dok.txt", sz, &sha, "PC-B")
            .await
            .unwrap();
        assert!(matches!(out2, SaveOutcome::SkippedIdentical { .. }));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_validate_rel_path_blocks_traversal_and_reserved() {
        assert!(validate_rel_path("../secret.txt").is_err());
        assert!(validate_rel_path("C:\\Windows\\win.ini").is_err());
        assert!(validate_rel_path(".lanbox/config.json").is_err());
        assert!(validate_rel_path("CON.txt").is_err());
        assert!(validate_rel_path("sub/laporan 2026.pdf").is_ok());
    }
}
