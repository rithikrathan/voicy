use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::host::wav_meta::{
    bytes_to_lower_hex, validate_client_wav, validate_safe_id, ALLOWED_CLIENT_SAMPLE_RATES,
};
use crate::utils::mutex::MutexExt;

use super::protocol::{DaemonOutMessage, DatasetFailedEntry, DatasetVerifiedEntry};
use super::ClientSender;

pub const MAX_CHUNK_BYTES: u64 = 64 * 1024;
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_BATCH_FILES: u64 = 500;
pub const MAX_BATCH_BYTES: u64 = 500 * 1024 * 1024;
pub const MIN_FREE_HEADROOM_BYTES: u64 = 64 * 1024 * 1024;
pub const STAGING_TTL_SECS: u64 = 24 * 3600;

#[derive(Debug)]
pub(super) enum UploadCmd {
    Begin {
        dump_id: String,
        expected_count: u64,
        total_bytes: u64,
    },
    SampleBegin {
        dump_id: String,
        sample_id: String,
        source: String,
        filename: String,
        size_bytes: u64,
        file_sha256: String,
        sample_rate: u32,
        duration_ms: u64,
        created_at: String,
    },
    BinaryChunk(Vec<u8>),
    SampleEnd {
        dump_id: String,
        sample_id: String,
    },
    Commit {
        dump_id: String,
    },
    Abort {
        dump_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub sample_id: String,
    pub file_sha256: String,
    pub source: String,
    pub path: String,
    pub size_bytes: u64,
    pub sample_rate: u32,
    pub duration_ms: u64,
    pub created_at: String,
    pub committed_at: String,
}

#[derive(Debug, PartialEq, Eq)]
enum ExistingState {
    NotFound,
    AlreadyVerified,
    Conflict,
}

struct ActiveSample {
    sample_id: String,
    source: String,
    size_bytes: u64,
    expected_sha256: String,
    sample_rate: u32,
    duration_ms: u64,
    created_at: String,
    part_path: PathBuf,
    file: Option<File>,
    hasher: Sha256,
    bytes_written: u64,
    skip_reason: Option<SkipMode>,
}

#[derive(Debug, Clone)]
enum SkipMode {
    AlreadyVerified,
    Failed(String),
}

struct StagedSample {
    sample_id: String,
    source: String,
    staged_path: PathBuf,
    size_bytes: u64,
    file_sha256: String,
    sample_rate: u32,
    duration_ms: u64,
    created_at: String,
}

struct ActiveDump {
    dump_id: String,
    staging_dir: PathBuf,
    manifest: HashMap<String, ManifestEntry>,
    active_sample: Option<ActiveSample>,
    staged: Vec<StagedSample>,
    pre_verified: Vec<DatasetVerifiedEntry>,
    failed: Vec<DatasetFailedEntry>,
}

pub(super) struct DatasetUploadSession {
    base_dir: PathBuf,
    commit_lock: Arc<Mutex<()>>,
    tx_out: ClientSender,
    active_dump: Option<ActiveDump>,
}

impl Drop for DatasetUploadSession {
    fn drop(&mut self) {
        if let Some(dump) = self.active_dump.take() {
            if let Some(mut sample) = dump.active_sample {
                sample.file.take();
                let _ = fs::remove_file(&sample.part_path);
            }
        }
    }
}

pub(super) fn spawn_upload_worker(
    dataset_audio_dir: PathBuf,
    commit_lock: Arc<Mutex<()>>,
    tx_out: ClientSender,
) -> SyncSender<UploadCmd> {
    let (tx, rx): (SyncSender<UploadCmd>, Receiver<UploadCmd>) = mpsc::sync_channel(16);
    let base_dir = dataset_audio_dir.join("client");
    thread::spawn(move || {
        let mut session = DatasetUploadSession {
            base_dir,
            commit_lock,
            tx_out,
            active_dump: None,
        };
        while let Ok(cmd) = rx.recv() {
            session.handle(cmd);
        }
    });
    tx
}

fn send_out(tx: &ClientSender, msg: &DaemonOutMessage) {
    if let Ok(json) = serde_json::to_string(msg) {
        let _ = tx.send(json);
    }
}

fn now_iso8601_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;

    // Howard Hinnant civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, hour, min, sec)
}

fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn check_free_space(dir: &Path, needed_bytes: u64) -> Result<(), String> {
    let output = Command::new("df")
        .args(["-B1", "--output=avail"])
        .arg(dir)
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(avail_str) = stdout.lines().nth(1).map(str::trim) {
                if let Ok(avail) = avail_str.parse::<u64>() {
                    if avail < needed_bytes {
                        return Err(format!(
                            "insufficient disk space: avail={} needed={}",
                            avail, needed_bytes
                        ));
                    }
                    return Ok(());
                }
            }
            crate::log_warn!(
                "[voicy] [ws] [dataset] Could not parse df output for {}",
                dir.display()
            );
            Ok(())
        }
        Ok(out) => {
            crate::log_warn!(
                "[voicy] [ws] [dataset] df exited with status {} for {}",
                out.status,
                dir.display()
            );
            Ok(())
        }
        Err(e) => {
            crate::log_warn!("[voicy] [ws] [dataset] Failed to run df: {}", e);
            Ok(())
        }
    }
}

fn cleanup_stale_staging(base_dir: &Path) {
    let staging_root = base_dir.join(".staging");
    let entries = match fs::read_dir(&staging_root) {
        Ok(e) => e,
        Err(_) => return,
    };
    let max_age = Duration::from_secs(STAGING_TTL_SECS);
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let is_stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .map(|age| age > max_age)
            .unwrap_or(false);
        if is_stale {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

fn load_manifest_index(manifest_path: &Path) -> HashMap<String, ManifestEntry> {
    let mut map = HashMap::new();
    let content = match fs::read_to_string(manifest_path) {
        Ok(c) => c,
        Err(_) => return map,
    };
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<ManifestEntry>(trimmed) {
            Ok(entry) => {
                map.insert(entry.sample_id.clone(), entry);
            }
            Err(e) => {
                crate::log_warn!(
                    "[voicy] [ws] [dataset] Skipping corrupt manifest line {}: {}",
                    idx + 1,
                    e
                );
            }
        }
    }
    map
}

fn file_sha256_hex(path: &Path) -> Result<String, std::io::Error> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut f, &mut hasher)?;
    Ok(bytes_to_lower_hex(&hasher.finalize()))
}

fn check_existing_sample(
    base_dir: &Path,
    manifest: &HashMap<String, ManifestEntry>,
    sample_id: &str,
    file_sha256: &str,
) -> ExistingState {
    let entry = match manifest.get(sample_id) {
        Some(e) => e,
        None => return ExistingState::NotFound,
    };
    if !entry.file_sha256.eq_ignore_ascii_case(file_sha256) {
        return ExistingState::Conflict;
    }
    let disk_path = base_dir.join(&entry.path);
    match file_sha256_hex(&disk_path) {
        Ok(actual) if actual.eq_ignore_ascii_case(file_sha256) => ExistingState::AlreadyVerified,
        _ => ExistingState::NotFound,
    }
}

fn fsync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

impl DatasetUploadSession {
    fn handle(&mut self, cmd: UploadCmd) {
        match cmd {
            UploadCmd::Begin {
                dump_id,
                expected_count,
                total_bytes,
            } => self.handle_begin(dump_id, expected_count, total_bytes),
            UploadCmd::SampleBegin {
                dump_id,
                sample_id,
                source,
                filename,
                size_bytes,
                file_sha256,
                sample_rate,
                duration_ms,
                created_at,
            } => self.handle_sample_begin(
                dump_id,
                sample_id,
                source,
                filename,
                size_bytes,
                file_sha256,
                sample_rate,
                duration_ms,
                created_at,
            ),
            UploadCmd::BinaryChunk(chunk) => self.handle_binary_chunk(chunk),
            UploadCmd::SampleEnd { dump_id, sample_id } => {
                self.handle_sample_end(dump_id, sample_id)
            }
            UploadCmd::Commit { dump_id } => self.handle_commit(dump_id),
            UploadCmd::Abort { dump_id } => self.handle_abort(dump_id),
        }
    }

    fn send_begin_error(&self, msg: String) {
        send_out(
            &self.tx_out,
            &DaemonOutMessage::ActionResult {
                action: "dataset_dump_begin".to_string(),
                success: false,
                message: msg,
                request_id: None,
            },
        );
    }

    fn handle_begin(&mut self, dump_id: String, expected_count: u64, total_bytes: u64) {
        if let Err(e) = validate_safe_id(&dump_id) {
            self.send_begin_error(format!("invalid dump_id: {}", e));
            return;
        }
        if expected_count > MAX_BATCH_FILES {
            self.send_begin_error(format!(
                "expected_count {} exceeds max {}",
                expected_count, MAX_BATCH_FILES
            ));
            return;
        }
        if total_bytes > MAX_BATCH_BYTES {
            self.send_begin_error(format!(
                "total_bytes {} exceeds max {}",
                total_bytes, MAX_BATCH_BYTES
            ));
            return;
        }
        if let Err(e) = fs::create_dir_all(&self.base_dir) {
            self.send_begin_error(format!("failed to create client dataset dir: {}", e));
            return;
        }
        cleanup_stale_staging(&self.base_dir);
        let staging_dir = self.base_dir.join(".staging").join(&dump_id);
        if let Err(e) = fs::create_dir_all(&staging_dir) {
            self.send_begin_error(format!("failed to create staging dir: {}", e));
            return;
        }
        let needed = total_bytes.saturating_add(MIN_FREE_HEADROOM_BYTES);
        if let Err(e) = check_free_space(&staging_dir, needed) {
            let _ = fs::remove_dir_all(&staging_dir);
            self.send_begin_error(e);
            return;
        }

        let manifest = load_manifest_index(&self.base_dir.join("manifest.jsonl"));
        self.active_dump = Some(ActiveDump {
            dump_id: dump_id.clone(),
            staging_dir,
            manifest,
            active_sample: None,
            staged: Vec::new(),
            pre_verified: Vec::new(),
            failed: Vec::new(),
        });

        send_out(
            &self.tx_out,
            &DaemonOutMessage::DatasetDumpReady {
                dump_id,
                max_chunk_bytes: MAX_CHUNK_BYTES,
                max_file_bytes: MAX_FILE_BYTES,
                max_batch_files: MAX_BATCH_FILES,
                max_batch_bytes: MAX_BATCH_BYTES,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_sample_begin(
        &mut self,
        dump_id: String,
        sample_id: String,
        source: String,
        _filename: String,
        size_bytes: u64,
        file_sha256: String,
        sample_rate: u32,
        duration_ms: u64,
        created_at: String,
    ) {
        let Some(dump) = self.active_dump.as_mut() else {
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id,
                    sample_id,
                    status: "failed".to_string(),
                    reason: Some("no_active_dump".to_string()),
                },
            );
            return;
        };
        if dump.dump_id != dump_id {
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id,
                    sample_id,
                    status: "failed".to_string(),
                    reason: Some("dump_id_mismatch".to_string()),
                },
            );
            return;
        }

        let fail_sample = |dump: &mut ActiveDump, tx: &ClientSender, reason: String| {
            dump.failed.push(DatasetFailedEntry {
                sample_id: sample_id.clone(),
                reason: reason.clone(),
            });
            dump.active_sample = Some(ActiveSample {
                sample_id: sample_id.clone(),
                source: source.clone(),
                size_bytes,
                expected_sha256: file_sha256.clone(),
                sample_rate,
                duration_ms,
                created_at: created_at.clone(),
                part_path: dump.staging_dir.join("invalid.part"),
                file: None,
                hasher: Sha256::new(),
                bytes_written: 0,
                skip_reason: Some(SkipMode::Failed(reason.clone())),
            });
            send_out(
                tx,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id: dump_id.clone(),
                    sample_id: sample_id.clone(),
                    status: "failed".to_string(),
                    reason: Some(reason),
                },
            );
        };

        if let Err(e) = validate_safe_id(&sample_id) {
            fail_sample(dump, &self.tx_out, format!("invalid_sample_id: {}", e));
            return;
        }
        if source != "stt" && source != "tts" {
            fail_sample(dump, &self.tx_out, format!("invalid_source: {}", source));
            return;
        }
        if size_bytes == 0 || size_bytes > MAX_FILE_BYTES {
            fail_sample(dump, &self.tx_out, "invalid_size_bytes".to_string());
            return;
        }
        if !ALLOWED_CLIENT_SAMPLE_RATES.contains(&sample_rate) {
            fail_sample(
                dump,
                &self.tx_out,
                format!("disallowed_sample_rate: {}", sample_rate),
            );
            return;
        }
        if !is_hex_sha256(&file_sha256) {
            fail_sample(dump, &self.tx_out, "invalid_file_sha256".to_string());
            return;
        }

        match check_existing_sample(&self.base_dir, &dump.manifest, &sample_id, &file_sha256) {
            ExistingState::Conflict => {
                fail_sample(dump, &self.tx_out, "id_conflict".to_string());
                return;
            }
            ExistingState::AlreadyVerified => {
                dump.pre_verified.push(DatasetVerifiedEntry {
                    sample_id: sample_id.clone(),
                    file_sha256: file_sha256.to_lowercase(),
                    status: "already_exists_verified".to_string(),
                });
                dump.active_sample = Some(ActiveSample {
                    sample_id: sample_id.clone(),
                    source,
                    size_bytes,
                    expected_sha256: file_sha256,
                    sample_rate,
                    duration_ms,
                    created_at,
                    part_path: dump.staging_dir.join(format!("{}.wav.part", sample_id)),
                    file: None,
                    hasher: Sha256::new(),
                    bytes_written: 0,
                    skip_reason: Some(SkipMode::AlreadyVerified),
                });
                send_out(
                    &self.tx_out,
                    &DaemonOutMessage::DatasetSampleAck {
                        dump_id,
                        sample_id,
                        status: "already_exists_verified".to_string(),
                        reason: None,
                    },
                );
                return;
            }
            ExistingState::NotFound => {}
        }

        let part_path = dump.staging_dir.join(format!("{}.wav.part", sample_id));
        let file = match File::create(&part_path) {
            Ok(f) => f,
            Err(e) => {
                fail_sample(dump, &self.tx_out, format!("create_part_failed: {}", e));
                return;
            }
        };

        dump.active_sample = Some(ActiveSample {
            sample_id,
            source,
            size_bytes,
            expected_sha256: file_sha256,
            sample_rate,
            duration_ms,
            created_at,
            part_path,
            file: Some(file),
            hasher: Sha256::new(),
            bytes_written: 0,
            skip_reason: None,
        });
    }

    fn handle_binary_chunk(&mut self, chunk: Vec<u8>) {
        let Some(dump) = self.active_dump.as_mut() else {
            return;
        };
        let Some(sample) = dump.active_sample.as_mut() else {
            return;
        };
        if sample.skip_reason.is_some() {
            return;
        }
        let chunk_len = chunk.len() as u64;
        if chunk_len > MAX_CHUNK_BYTES {
            sample.file.take();
            let _ = fs::remove_file(&sample.part_path);
            sample.skip_reason = Some(SkipMode::Failed("chunk_too_large".to_string()));
            return;
        }
        if sample.bytes_written.saturating_add(chunk_len) > sample.size_bytes {
            sample.file.take();
            let _ = fs::remove_file(&sample.part_path);
            sample.skip_reason = Some(SkipMode::Failed("size_overflow".to_string()));
            return;
        }
        if let Some(ref mut file) = sample.file {
            if let Err(e) = file.write_all(&chunk) {
                sample.file.take();
                let _ = fs::remove_file(&sample.part_path);
                sample.skip_reason = Some(SkipMode::Failed(format!("write_failed: {}", e)));
                return;
            }
            sample.hasher.update(&chunk);
            sample.bytes_written += chunk_len;
        }
    }

    fn handle_sample_end(&mut self, dump_id: String, sample_id: String) {
        let Some(dump) = self.active_dump.as_mut() else {
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id,
                    sample_id,
                    status: "failed".to_string(),
                    reason: Some("no_active_dump".to_string()),
                },
            );
            return;
        };
        if dump.dump_id != dump_id {
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id,
                    sample_id,
                    status: "failed".to_string(),
                    reason: Some("dump_id_mismatch".to_string()),
                },
            );
            return;
        }
        let Some(mut sample) = dump.active_sample.take() else {
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id,
                    sample_id,
                    status: "failed".to_string(),
                    reason: Some("no_active_sample".to_string()),
                },
            );
            return;
        };
        if sample.sample_id != sample_id {
            sample.file.take();
            let _ = fs::remove_file(&sample.part_path);
            dump.failed.push(DatasetFailedEntry {
                sample_id: sample_id.clone(),
                reason: "sample_id_mismatch".to_string(),
            });
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id,
                    sample_id,
                    status: "failed".to_string(),
                    reason: Some("sample_id_mismatch".to_string()),
                },
            );
            return;
        }

        if let Some(skip) = sample.skip_reason {
            sample.file.take();
            if let SkipMode::Failed(reason) = skip {
                let _ = fs::remove_file(&sample.part_path);
                // Avoid double-pushing failures that were already emitted in SampleBegin.
                if !dump
                    .failed
                    .iter()
                    .any(|f| f.sample_id == sample_id && f.reason == reason)
                {
                    dump.failed.push(DatasetFailedEntry {
                        sample_id: sample_id.clone(),
                        reason: reason.clone(),
                    });
                    send_out(
                        &self.tx_out,
                        &DaemonOutMessage::DatasetSampleAck {
                            dump_id,
                            sample_id,
                            status: "failed".to_string(),
                            reason: Some(reason),
                        },
                    );
                }
            }
            return;
        }

        if let Some(mut file) = sample.file.take() {
            if let Err(e) = file.flush().and_then(|_| file.sync_all()) {
                let _ = fs::remove_file(&sample.part_path);
                let reason = format!("fsync_failed: {}", e);
                dump.failed.push(DatasetFailedEntry {
                    sample_id: sample_id.clone(),
                    reason: reason.clone(),
                });
                send_out(
                    &self.tx_out,
                    &DaemonOutMessage::DatasetSampleAck {
                        dump_id,
                        sample_id,
                        status: "failed".to_string(),
                        reason: Some(reason),
                    },
                );
                return;
            }
        }

        if sample.bytes_written != sample.size_bytes {
            let _ = fs::remove_file(&sample.part_path);
            let reason = format!(
                "size_mismatch: got {} expected {}",
                sample.bytes_written, sample.size_bytes
            );
            dump.failed.push(DatasetFailedEntry {
                sample_id: sample_id.clone(),
                reason: reason.clone(),
            });
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id,
                    sample_id,
                    status: "failed".to_string(),
                    reason: Some(reason),
                },
            );
            return;
        }

        let actual_sha = bytes_to_lower_hex(&sample.hasher.finalize());
        if !actual_sha.eq_ignore_ascii_case(&sample.expected_sha256) {
            let _ = fs::remove_file(&sample.part_path);
            let reason = format!(
                "sha256_mismatch: got {} expected {}",
                actual_sha, sample.expected_sha256
            );
            dump.failed.push(DatasetFailedEntry {
                sample_id: sample_id.clone(),
                reason: reason.clone(),
            });
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id,
                    sample_id,
                    status: "failed".to_string(),
                    reason: Some(reason),
                },
            );
            return;
        }

        if let Err(e) = validate_client_wav(
            &sample.part_path,
            &sample.source,
            &sample.sample_id,
            sample.sample_rate,
        ) {
            let _ = fs::remove_file(&sample.part_path);
            let reason = format!("invalid_wav: {}", e);
            dump.failed.push(DatasetFailedEntry {
                sample_id: sample_id.clone(),
                reason: reason.clone(),
            });
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id,
                    sample_id,
                    status: "failed".to_string(),
                    reason: Some(reason),
                },
            );
            return;
        }

        let staged_path = dump.staging_dir.join(format!("{}.wav", sample.sample_id));
        if let Err(e) = fs::rename(&sample.part_path, &staged_path) {
            let _ = fs::remove_file(&sample.part_path);
            let reason = format!("stage_rename_failed: {}", e);
            dump.failed.push(DatasetFailedEntry {
                sample_id: sample_id.clone(),
                reason: reason.clone(),
            });
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetSampleAck {
                    dump_id,
                    sample_id,
                    status: "failed".to_string(),
                    reason: Some(reason),
                },
            );
            return;
        }

        dump.staged.push(StagedSample {
            sample_id: sample.sample_id,
            source: sample.source,
            staged_path,
            size_bytes: sample.size_bytes,
            file_sha256: actual_sha,
            sample_rate: sample.sample_rate,
            duration_ms: sample.duration_ms,
            created_at: sample.created_at,
        });

        send_out(
            &self.tx_out,
            &DaemonOutMessage::DatasetSampleAck {
                dump_id,
                sample_id,
                status: "staged_verified".to_string(),
                reason: None,
            },
        );
    }

    fn handle_commit(&mut self, dump_id: String) {
        let Some(mut dump) = self.active_dump.take() else {
            send_out(
                &self.tx_out,
                &DaemonOutMessage::DatasetDumpAck {
                    dump_id,
                    verified: Vec::new(),
                    failed: Vec::new(),
                },
            );
            return;
        };
        if dump.dump_id != dump_id {
            self.active_dump = Some(dump);
            send_out(
                &self.tx_out,
                &DaemonOutMessage::ActionResult {
                    action: "dataset_dump_commit".to_string(),
                    success: false,
                    message: "dump_id_mismatch".to_string(),
                    request_id: None,
                },
            );
            return;
        }

        if let Some(mut s) = dump.active_sample.take() {
            s.file.take();
            let _ = fs::remove_file(&s.part_path);
        }

        let _guard = self.commit_lock.lock_recover();
        let manifest_path = self.base_dir.join("manifest.jsonl");
        let mut manifest = load_manifest_index(&manifest_path);

        let mut verified: Vec<DatasetVerifiedEntry> = Vec::new();
        let mut failed: Vec<DatasetFailedEntry> = dump.failed;

        for pv in dump.pre_verified {
            match check_existing_sample(&self.base_dir, &manifest, &pv.sample_id, &pv.file_sha256) {
                ExistingState::Conflict => failed.push(DatasetFailedEntry {
                    sample_id: pv.sample_id,
                    reason: "id_conflict".to_string(),
                }),
                _ => verified.push(pv),
            }
        }

        let mut manifest_file: Option<File> = None;
        for staged in dump.staged {
            match check_existing_sample(
                &self.base_dir,
                &manifest,
                &staged.sample_id,
                &staged.file_sha256,
            ) {
                ExistingState::Conflict => {
                    failed.push(DatasetFailedEntry {
                        sample_id: staged.sample_id,
                        reason: "id_conflict".to_string(),
                    });
                    continue;
                }
                ExistingState::AlreadyVerified => {
                    verified.push(DatasetVerifiedEntry {
                        sample_id: staged.sample_id,
                        file_sha256: staged.file_sha256,
                        status: "already_exists_verified".to_string(),
                    });
                    continue;
                }
                ExistingState::NotFound => {}
            }

            let target_dir = self.base_dir.join(&staged.source);
            if let Err(e) = fs::create_dir_all(&target_dir) {
                failed.push(DatasetFailedEntry {
                    sample_id: staged.sample_id,
                    reason: format!("mkdir_failed: {}", e),
                });
                continue;
            }
            let rel_path = format!("{}/{}.wav", staged.source, staged.sample_id);
            let final_path = target_dir.join(format!("{}.wav", staged.sample_id));
            if let Err(e) = fs::rename(&staged.staged_path, &final_path) {
                failed.push(DatasetFailedEntry {
                    sample_id: staged.sample_id,
                    reason: format!("commit_rename_failed: {}", e),
                });
                continue;
            }
            fsync_dir(&target_dir);

            let entry = ManifestEntry {
                sample_id: staged.sample_id.clone(),
                file_sha256: staged.file_sha256.clone(),
                source: staged.source,
                path: rel_path,
                size_bytes: staged.size_bytes,
                sample_rate: staged.sample_rate,
                duration_ms: staged.duration_ms,
                created_at: staged.created_at,
                committed_at: now_iso8601_utc(),
            };

            if manifest_file.is_none() {
                match OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&manifest_path)
                {
                    Ok(f) => manifest_file = Some(f),
                    Err(e) => {
                        failed.push(DatasetFailedEntry {
                            sample_id: staged.sample_id,
                            reason: format!("manifest_open_failed: {}", e),
                        });
                        continue;
                    }
                }
            }

            if let (Some(ref mut mf), Ok(line)) = (manifest_file.as_mut(), serde_json::to_string(&entry)) {
                if let Err(e) = mf
                    .write_all(line.as_bytes())
                    .and_then(|_| mf.write_all(b"\n"))
                    .and_then(|_| mf.flush())
                    .and_then(|_| mf.sync_all())
                {
                    failed.push(DatasetFailedEntry {
                        sample_id: staged.sample_id,
                        reason: format!("manifest_write_failed: {}", e),
                    });
                    continue;
                }
            }

            manifest.insert(entry.sample_id.clone(), entry);
            verified.push(DatasetVerifiedEntry {
                sample_id: staged.sample_id,
                file_sha256: staged.file_sha256,
                status: "committed".to_string(),
            });
        }

        let _ = fs::remove_dir_all(&dump.staging_dir);
        send_out(
            &self.tx_out,
            &DaemonOutMessage::DatasetDumpAck {
                dump_id,
                verified,
                failed,
            },
        );
    }

    fn handle_abort(&mut self, dump_id: String) {
        if let Some(dump) = self.active_dump.take() {
            if dump.dump_id == dump_id {
                let _ = fs::remove_dir_all(&dump.staging_dir);
            } else {
                self.active_dump = Some(dump);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::wav_meta::{sha256_hex, write_pcm16_wav, ClientIcmtMetadata, WavInfoTags};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(name: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "voicy_dataset_test_{}_{}_{}",
            std::process::id(),
            id,
            name
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_valid_wav_bytes(sample_id: &str, source_tag: &str, sample_rate: u32, pcm: &[u8]) -> (Vec<u8>, String) {
        let tmp_wav = temp_dir(&format!("wavgen_{}", sample_id)).join("s.wav");
        let icmt = ClientIcmtMetadata {
            schema_version: 1,
            sample_id: sample_id.to_string(),
            source: source_tag.to_string(),
            created_at: "2026-12-27T06:00:00Z".to_string(),
            raw_text: "hello".to_string(),
            final_text: "Hello world".to_string(),
            locale: None,
            voice: None,
            engine: None,
            target: None,
            session_id: None,
            sample_rate,
            channels: 1,
            bits_per_sample: 16,
            duration_ms: 100,
            pcm_sha256: sha256_hex(pcm),
            preprocessed: true,
        };
        let tags = WavInfoTags {
            inam: Some("Hello world".to_string()),
            iart: Some(source_tag.to_string()),
            icrd: Some("2026-12-27T06:00:00Z".to_string()),
            icmt: Some(serde_json::to_string(&icmt).unwrap()),
        };
        write_pcm16_wav(&tmp_wav, sample_rate, pcm, &tags).unwrap();
        let bytes = fs::read(&tmp_wav).unwrap();
        let sha = sha256_hex(&bytes);
        if let Some(parent) = tmp_wav.parent() {
            let _ = fs::remove_dir_all(parent);
        }
        (bytes, sha)
    }

    fn recv_msg(rx: &Receiver<String>) -> DaemonOutMessage {
        let raw = rx.recv_timeout(Duration::from_secs(5)).expect("timeout waiting for reply");
        serde_json::from_str(&raw).expect("valid DaemonOutMessage JSON")
    }

    #[test]
    fn happy_path_idempotent_retry_and_conflict() {
        let dir = temp_dir("happy_retry_conflict");
        let commit_lock = Arc::new(Mutex::new(()));
        let (tx_out, rx_out) = mpsc::channel();
        let upload_tx = spawn_upload_worker(dir.clone(), commit_lock, tx_out);

        let (wav_stt, sha_stt) = build_valid_wav_bytes("stt-1", "client_stt", 16000, &[1, 0, 2, 0, 3, 0, 4, 0]);
        let (wav_tts, sha_tts) = build_valid_wav_bytes("tts-1", "client_tts", 24000, &[5, 0, 6, 0, 7, 0, 8, 0]);

        upload_tx
            .send(UploadCmd::Begin {
                dump_id: "dump-1".to_string(),
                expected_count: 2,
                total_bytes: (wav_stt.len() + wav_tts.len()) as u64,
            })
            .unwrap();
        assert!(matches!(recv_msg(&rx_out), DaemonOutMessage::DatasetDumpReady { .. }));

        for (sid, src, bytes, sha, sr) in [
            ("stt-1", "stt", &wav_stt, &sha_stt, 16000),
            ("tts-1", "tts", &wav_tts, &sha_tts, 24000),
        ] {
            upload_tx
                .send(UploadCmd::SampleBegin {
                    dump_id: "dump-1".to_string(),
                    sample_id: sid.to_string(),
                    source: src.to_string(),
                    filename: format!("{}.wav", sid),
                    size_bytes: bytes.len() as u64,
                    file_sha256: sha.clone(),
                    sample_rate: sr,
                    duration_ms: 100,
                    created_at: "2026-12-27T06:00:00Z".to_string(),
                })
                .unwrap();
            for chunk in bytes.chunks(64 * 1024) {
                upload_tx.send(UploadCmd::BinaryChunk(chunk.to_vec())).unwrap();
            }
            upload_tx
                .send(UploadCmd::SampleEnd {
                    dump_id: "dump-1".to_string(),
                    sample_id: sid.to_string(),
                })
                .unwrap();
            match recv_msg(&rx_out) {
                DaemonOutMessage::DatasetSampleAck { status, .. } => {
                    assert_eq!(status, "staged_verified");
                }
                other => panic!("unexpected {:?}", other),
            }
        }

        upload_tx
            .send(UploadCmd::Commit {
                dump_id: "dump-1".to_string(),
            })
            .unwrap();
        match recv_msg(&rx_out) {
            DaemonOutMessage::DatasetDumpAck { verified, failed, .. } => {
                assert!(failed.is_empty());
                assert_eq!(verified.len(), 2);
                assert!(verified.iter().all(|v| v.status == "committed"));
            }
            other => panic!("unexpected {:?}", other),
        }

        assert!(dir.join("client/stt/stt-1.wav").exists());
        assert!(dir.join("client/tts/tts-1.wav").exists());
        let manifest_lines = fs::read_to_string(dir.join("client/manifest.jsonl")).unwrap();
        assert_eq!(manifest_lines.lines().count(), 2);

        // Idempotent retry + conflict in dump-2
        let (_wav_conflict, sha_conflict) = build_valid_wav_bytes("stt-1", "client_stt", 16000, &[9, 0, 9, 0]);
        upload_tx
            .send(UploadCmd::Begin {
                dump_id: "dump-2".to_string(),
                expected_count: 2,
                total_bytes: 1024,
            })
            .unwrap();
        assert!(matches!(recv_msg(&rx_out), DaemonOutMessage::DatasetDumpReady { .. }));

        upload_tx
            .send(UploadCmd::SampleBegin {
                dump_id: "dump-2".to_string(),
                sample_id: "stt-1".to_string(),
                source: "stt".to_string(),
                filename: "stt-1.wav".to_string(),
                size_bytes: wav_stt.len() as u64,
                file_sha256: sha_stt.clone(),
                sample_rate: 16000,
                duration_ms: 100,
                created_at: "2026-12-27T06:00:00Z".to_string(),
            })
            .unwrap();
        match recv_msg(&rx_out) {
            DaemonOutMessage::DatasetSampleAck { status, .. } => {
                assert_eq!(status, "already_exists_verified");
            }
            other => panic!("unexpected {:?}", other),
        }
        upload_tx
            .send(UploadCmd::SampleEnd {
                dump_id: "dump-2".to_string(),
                sample_id: "stt-1".to_string(),
            })
            .unwrap();

        upload_tx
            .send(UploadCmd::SampleBegin {
                dump_id: "dump-2".to_string(),
                sample_id: "stt-1".to_string(),
                source: "stt".to_string(),
                filename: "stt-1.wav".to_string(),
                size_bytes: wav_stt.len() as u64,
                file_sha256: sha_conflict,
                sample_rate: 16000,
                duration_ms: 100,
                created_at: "2026-12-27T06:00:00Z".to_string(),
            })
            .unwrap();
        match recv_msg(&rx_out) {
            DaemonOutMessage::DatasetSampleAck { status, reason, .. } => {
                assert_eq!(status, "failed");
                assert_eq!(reason.as_deref(), Some("id_conflict"));
            }
            other => panic!("unexpected {:?}", other),
        }
        upload_tx
            .send(UploadCmd::SampleEnd {
                dump_id: "dump-2".to_string(),
                sample_id: "stt-1".to_string(),
            })
            .unwrap();

        upload_tx
            .send(UploadCmd::Commit {
                dump_id: "dump-2".to_string(),
            })
            .unwrap();
        match recv_msg(&rx_out) {
            DaemonOutMessage::DatasetDumpAck { verified, failed, .. } => {
                assert_eq!(verified.len(), 1);
                assert_eq!(verified[0].status, "already_exists_verified");
                assert_eq!(failed.len(), 1);
                assert_eq!(failed[0].reason, "id_conflict");
            }
            other => panic!("unexpected {:?}", other),
        }

        // Manifest still has only 2 entries & original file preserved
        let manifest_lines = fs::read_to_string(dir.join("client/manifest.jsonl")).unwrap();
        assert_eq!(manifest_lines.lines().count(), 2);
        assert_eq!(file_sha256_hex(&dir.join("client/stt/stt-1.wav")).unwrap(), sha_stt);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_sha_traversal_source_mismatch_and_abort() {
        let dir = temp_dir("errors_and_abort");
        let commit_lock = Arc::new(Mutex::new(()));
        let (tx_out, rx_out) = mpsc::channel();
        let upload_tx = spawn_upload_worker(dir.clone(), commit_lock, tx_out);

        let (wav_stt, sha_stt) = build_valid_wav_bytes("s-ok", "client_stt", 16000, &[1, 0, 2, 0]);

        upload_tx
            .send(UploadCmd::Begin {
                dump_id: "dump-err".to_string(),
                expected_count: 3,
                total_bytes: 1024,
            })
            .unwrap();
        assert!(matches!(recv_msg(&rx_out), DaemonOutMessage::DatasetDumpReady { .. }));

        // Path traversal rejected
        upload_tx
            .send(UploadCmd::SampleBegin {
                dump_id: "dump-err".to_string(),
                sample_id: "../evil".to_string(),
                source: "stt".to_string(),
                filename: "evil.wav".to_string(),
                size_bytes: wav_stt.len() as u64,
                file_sha256: sha_stt.clone(),
                sample_rate: 16000,
                duration_ms: 100,
                created_at: "2026-12-27T06:00:00Z".to_string(),
            })
            .unwrap();
        assert!(matches!(
            recv_msg(&rx_out),
            DaemonOutMessage::DatasetSampleAck { status, .. } if status == "failed"
        ));
        upload_tx
            .send(UploadCmd::SampleEnd {
                dump_id: "dump-err".to_string(),
                sample_id: "../evil".to_string(),
            })
            .unwrap();

        // Bad SHA-256 removes .part
        upload_tx
            .send(UploadCmd::SampleBegin {
                dump_id: "dump-err".to_string(),
                sample_id: "s-bad-sha".to_string(),
                source: "stt".to_string(),
                filename: "s-bad-sha.wav".to_string(),
                size_bytes: wav_stt.len() as u64,
                file_sha256: "a".repeat(64),
                sample_rate: 16000,
                duration_ms: 100,
                created_at: "2026-12-27T06:00:00Z".to_string(),
            })
            .unwrap();
        upload_tx.send(UploadCmd::BinaryChunk(wav_stt.clone())).unwrap();
        upload_tx
            .send(UploadCmd::SampleEnd {
                dump_id: "dump-err".to_string(),
                sample_id: "s-bad-sha".to_string(),
            })
            .unwrap();
        assert!(matches!(
            recv_msg(&rx_out),
            DaemonOutMessage::DatasetSampleAck { status, .. } if status == "failed"
        ));
        assert!(!dir.join("client/.staging/dump-err/s-bad-sha.wav.part").exists());

        // Source mismatch (stt WAV declared as tts)
        upload_tx
            .send(UploadCmd::SampleBegin {
                dump_id: "dump-err".to_string(),
                sample_id: "s-ok".to_string(),
                source: "tts".to_string(),
                filename: "s-ok.wav".to_string(),
                size_bytes: wav_stt.len() as u64,
                file_sha256: sha_stt,
                sample_rate: 16000,
                duration_ms: 100,
                created_at: "2026-12-27T06:00:00Z".to_string(),
            })
            .unwrap();
        upload_tx.send(UploadCmd::BinaryChunk(wav_stt)).unwrap();
        upload_tx
            .send(UploadCmd::SampleEnd {
                dump_id: "dump-err".to_string(),
                sample_id: "s-ok".to_string(),
            })
            .unwrap();
        assert!(matches!(
            recv_msg(&rx_out),
            DaemonOutMessage::DatasetSampleAck { status, .. } if status == "failed"
        ));

        // Abort removes staging dir
        upload_tx
            .send(UploadCmd::Abort {
                dump_id: "dump-err".to_string(),
            })
            .unwrap();
        drop(upload_tx);
        thread::sleep(Duration::from_millis(50));
        assert!(!dir.join("client/.staging/dump-err").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
