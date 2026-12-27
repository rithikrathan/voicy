use std::collections::HashSet;
use std::fs;
use std::io::{self, BufReader, Read};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, AudioFrame,
    CoreMsg, SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(25);
const PCM_SAMPLE_BYTES: usize = 4;
const GENERIC_ERROR_CODE: u16 = 1;
const CANCELLED_ERROR_CODE: u16 = 499;
const MIN_CHUNK_SAMPLES: usize = 256;
const STDERR_CAP_BYTES: usize = 64 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn get_runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from("/tmp"),
    }
}

fn default_edge_bin() -> String {
    if let Ok(home) = std::env::var("HOME") {
        let candidate = Path::new(&home).join(".local/bin/edge-tts");
        if candidate.exists() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "edge-tts".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum MissingVoicePolicy {
    #[default]
    Fallback,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct EdgeSettings {
    edge_bin: String,
    ffmpeg_bin: String,
    voice: String,
    missing_voice_policy: MissingVoicePolicy,
    rate: String,
    max_retries: u32,
    retry_backoff_ms: u64,
    append_flush: bool,
    output_sample_rate: u32,
    chunk_samples: usize,
}

impl Default for EdgeSettings {
    fn default() -> Self {
        Self {
            edge_bin: default_edge_bin(),
            ffmpeg_bin: "ffmpeg".to_string(),
            voice: "en-US-AvaNeural".to_string(),
            missing_voice_policy: MissingVoicePolicy::default(),
            rate: "+5%".to_string(),
            max_retries: 3,
            retry_backoff_ms: 400,
            append_flush: false,
            output_sample_rate: 24_000,
            chunk_samples: 4096,
        }
    }
}

impl EdgeSettings {
    fn from_init_config(config: &Value) -> Self {
        let mut parsed = Self::default();
        if let Some(settings) = config.get("settings").and_then(Value::as_object) {
            if let Some(value) = parse_setting(settings, "edge_bin") {
                parsed.edge_bin = value;
            }
            if let Some(value) = parse_setting(settings, "ffmpeg_bin") {
                parsed.ffmpeg_bin = value;
            }
            if let Some(value) = parse_setting(settings, "voice") {
                parsed.voice = value;
            }
            if let Some(value) = parse_setting(settings, "missing_voice_policy") {
                parsed.missing_voice_policy = value;
            }
            if let Some(value) = parse_setting(settings, "rate") {
                parsed.rate = value;
            }
            if let Some(value) = parse_setting(settings, "max_retries") {
                parsed.max_retries = value;
            }
            if let Some(value) = parse_setting(settings, "retry_backoff_ms") {
                parsed.retry_backoff_ms = value;
            }
            if let Some(value) = parse_setting(settings, "append_flush") {
                parsed.append_flush = value;
            }
            if let Some(value) = parse_setting(settings, "output_sample_rate") {
                parsed.output_sample_rate = value;
            }
            if let Some(value) = parse_setting(settings, "chunk_samples") {
                parsed.chunk_samples = value;
            }
        }
        parsed.normalized()
    }

    fn normalized(mut self) -> Self {
        if self.edge_bin.trim().is_empty() {
            self.edge_bin = default_edge_bin();
        }
        if self.ffmpeg_bin.trim().is_empty() {
            self.ffmpeg_bin = "ffmpeg".to_string();
        }
        if self.voice.trim().is_empty() {
            self.voice = "en-US-AvaNeural".to_string();
        }
        if self.rate.trim().is_empty() {
            self.rate = "+5%".to_string();
        }
        if self.max_retries == 0 {
            self.max_retries = 1;
        }
        if self.output_sample_rate == 0 {
            self.output_sample_rate = 24_000;
        }
        if self.chunk_samples < MIN_CHUNK_SAMPLES {
            self.chunk_samples = MIN_CHUNK_SAMPLES;
        }
        self
    }
}

fn parse_setting<T: serde::de::DeserializeOwned>(
    settings: &serde_json::Map<String, Value>,
    key: &str,
) -> Option<T> {
    settings
        .get(key)
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestOptions {
    voice: String,
    rate: String,
    append_flush: bool,
}

fn resolve_request_options(settings: &EdgeSettings, meta: Option<&Value>) -> RequestOptions {
    let mut options = RequestOptions {
        voice: settings.voice.clone(),
        rate: settings.rate.clone(),
        append_flush: settings.append_flush,
    };
    let Some(meta) = meta.and_then(Value::as_object) else {
        return options;
    };

    if let Some(nested) = meta.get("options").and_then(Value::as_object) {
        if let Some(voice) = non_empty_str(nested.get("voice")) {
            options.voice = voice.to_string();
        }
        if let Some(rate) = non_empty_str(nested.get("rate")) {
            options.rate = rate.to_string();
        }
        if let Some(append_flush) = nested.get("append_flush").and_then(Value::as_bool) {
            options.append_flush = append_flush;
        }
    }
    if let Some(voice) = non_empty_str(meta.get("voice")) {
        options.voice = voice.to_string();
    }
    if let Some(rate) = non_empty_str(meta.get("rate")) {
        options.rate = rate.to_string();
    }

    options
}

fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn format_text_for_tts(text: &str, append_flush: bool) -> String {
    if append_flush {
        format!("The, {}", text)
    } else {
        text.to_string()
    }
}

struct TempFileGuard {
    txt: PathBuf,
    mp3: PathBuf,
}

impl TempFileGuard {
    fn new(req_id: u64) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        Self {
            txt: dir.join(format!("voicy_edge_tts_{}_{}_{}.txt", pid, req_id, nanos)),
            mp3: dir.join(format!("voicy_edge_tts_{}_{}_{}.mp3", pid, req_id, nanos)),
        }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.txt);
        let _ = fs::remove_file(&self.mp3);
    }
}

#[derive(Debug)]
struct PcmChunker {
    chunk_bytes: usize,
    pending: Vec<u8>,
}

impl PcmChunker {
    fn new(chunk_samples: usize) -> Self {
        let chunk_bytes = chunk_samples
            .max(1)
            .saturating_mul(PCM_SAMPLE_BYTES)
            .max(PCM_SAMPLE_BYTES);
        Self {
            chunk_bytes,
            pending: Vec::new(),
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.pending.extend_from_slice(bytes);
        let mut chunks = Vec::new();
        while self.pending.len() >= self.chunk_bytes {
            let rest = self.pending.split_off(self.chunk_bytes);
            chunks.push(std::mem::replace(&mut self.pending, rest));
        }
        chunks
    }

    fn finish(self) -> Vec<u8> {
        let mut pending = self.pending;
        let aligned_len = pending.len() - (pending.len() % PCM_SAMPLE_BYTES);
        pending.truncate(aligned_len);
        pending
    }
}

#[derive(Clone)]
struct WorkerContext {
    adapter: Arc<Mutex<Adapter>>,
    writer: Arc<Mutex<UnixStream>>,
    settings: Arc<Mutex<EdgeSettings>>,
    active_child: Arc<Mutex<Option<Child>>>,
    active_req_id: Arc<AtomicU64>,
    cancelled: Arc<Mutex<HashSet<u64>>>,
    shutdown: Arc<AtomicBool>,
    name: String,
}

struct ActiveRequestGuard {
    active_req_id: Arc<AtomicU64>,
}

impl ActiveRequestGuard {
    fn new(active_req_id: Arc<AtomicU64>, req_id: u64) -> Self {
        active_req_id.store(req_id, Ordering::SeqCst);
        Self { active_req_id }
    }
}

impl Drop for ActiveRequestGuard {
    fn drop(&mut self) {
        self.active_req_id.store(0, Ordering::SeqCst);
    }
}

fn should_kill_for_cancel(active_req_id: u64, cancel_req_id: u64) -> bool {
    active_req_id != 0 && active_req_id == cancel_req_id
}

enum WorkerTask {
    Ping,
    RequestText {
        req_id: u64,
        text: String,
        meta: Option<Value>,
    },
    Unsupported {
        req_id: u64,
        kind: &'static str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Interrupt {
    Cancelled,
    Shutdown,
}

#[derive(Debug, PartialEq, Eq)]
enum TaskOutcome {
    Completed,
    Cancelled,
    Shutdown,
    Failed(String),
}

impl From<Interrupt> for TaskOutcome {
    fn from(interrupt: Interrupt) -> Self {
        match interrupt {
            Interrupt::Cancelled => TaskOutcome::Cancelled,
            Interrupt::Shutdown => TaskOutcome::Shutdown,
        }
    }
}

enum WaitResult {
    Exited(ExitStatus),
    Interrupted(Interrupt),
    Missing,
}

enum EdgeAttempt {
    Exited { success: bool, detail: String },
    Interrupted(Interrupt),
    Failed(String),
}

fn send_adapter(writer: &Arc<Mutex<UnixStream>>, msg: &AdapterMsg) -> io::Result<()> {
    let mut writer = lock(writer);
    send_adapter_msg(&mut *writer, msg)
}

fn transition_if_state(
    adapter: &Arc<Mutex<Adapter>>,
    writer: &Arc<Mutex<UnixStream>>,
    expected: AdapterState,
    next: AdapterState,
) -> io::Result<bool> {
    let mut adapter = lock(adapter);
    if adapter.state != expected || !adapter.state.can_transition_to(next) {
        return Ok(false);
    }
    let mut writer = lock(writer);
    adapter.transition(next, &mut *writer)?;
    Ok(true)
}

fn transition_adapter_parts(
    adapter: &Arc<Mutex<Adapter>>,
    writer: &Arc<Mutex<UnixStream>>,
    next: AdapterState,
) -> io::Result<bool> {
    let mut adapter = lock(adapter);
    if !adapter.state.can_transition_to(next) {
        return Ok(false);
    }
    let mut writer = lock(writer);
    adapter.transition(next, &mut *writer)?;
    Ok(true)
}

fn transition_busy(
    adapter: &Arc<Mutex<Adapter>>,
    writer: &Arc<Mutex<UnixStream>>,
) -> io::Result<bool> {
    let mut adapter = lock(adapter);
    let mut writer = lock(writer);
    let mut changed = false;
    if adapter.state == AdapterState::SUSPEND && adapter.state.can_transition_to(AdapterState::IDLE)
    {
        adapter.transition(AdapterState::IDLE, &mut *writer)?;
        changed = true;
    }
    if adapter.state.can_transition_to(AdapterState::BUSY) {
        adapter.transition(AdapterState::BUSY, &mut *writer)?;
        changed = true;
    }
    Ok(changed)
}

fn check_interrupt(ctx: &WorkerContext, req_id: u64) -> Option<Interrupt> {
    if ctx.shutdown.load(Ordering::SeqCst) {
        Some(Interrupt::Shutdown)
    } else if lock(&ctx.cancelled).contains(&req_id) {
        Some(Interrupt::Cancelled)
    } else {
        None
    }
}

fn kill_active_child(active: &Arc<Mutex<Option<Child>>>) {
    let mut guard = lock(active);
    if let Some(child) = guard.as_mut() {
        let _ = child.kill();
    }
}

fn terminate_active_child(active: &Arc<Mutex<Option<Child>>>) {
    let child = lock(active).take();
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn wait_active_child(ctx: &WorkerContext, req_id: u64) -> io::Result<WaitResult> {
    loop {
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            terminate_active_child(&ctx.active_child);
            return Ok(WaitResult::Interrupted(interrupt));
        }

        let mut guard = lock(&ctx.active_child);
        match guard.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(status)) => {
                    *guard = None;
                    return Ok(WaitResult::Exited(status));
                }
                Ok(None) => {}
                Err(e) => {
                    if let Some(mut child) = guard.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    return Err(e);
                }
            },
            None => return Ok(WaitResult::Missing),
        }
        drop(guard);
        thread::sleep(WORKER_POLL_INTERVAL);
    }
}

fn drain_reader_capped<R: Read>(mut reader: R, cap: usize) -> String {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if kept.len() < cap {
                    let take = (cap - kept.len()).min(n);
                    kept.extend_from_slice(&buf[..take]);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

fn spawn_stderr_drain(stderr: Option<ChildStderr>) -> Option<JoinHandle<String>> {
    let stderr = stderr?;
    Some(thread::spawn(move || {
        drain_reader_capped(stderr, STDERR_CAP_BYTES)
    }))
}

fn join_stderr_drain(handle: Option<JoinHandle<String>>) -> String {
    handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

fn sleep_interruptible(ctx: &WorkerContext, req_id: u64, total_ms: u64) -> Option<Interrupt> {
    let total = Duration::from_millis(total_ms);
    let start = std::time::Instant::now();
    loop {
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            return Some(interrupt);
        }
        let elapsed = start.elapsed();
        if elapsed >= total {
            return None;
        }
        thread::sleep((total - elapsed).min(WORKER_POLL_INTERVAL));
    }
}

fn send_audio_chunk(
    ctx: &WorkerContext,
    req_id: u64,
    sample_rate: u32,
    samples: Vec<u8>,
    flags: u8,
) -> io::Result<()> {
    send_adapter(
        &ctx.writer,
        &AdapterMsg::ResponseAudio {
            req_id,
            audio: AudioFrame {
                sample_rate,
                channels: 1,
                format: SampleFormat::F32LE,
                samples,
            },
            meta: None,
            flags,
        },
    )
}

fn run_edge_attempt(
    ctx: &WorkerContext,
    req_id: u64,
    settings: &EdgeSettings,
    options: &RequestOptions,
    guard: &TempFileGuard,
) -> EdgeAttempt {
    let mut command = Command::new(&settings.edge_bin);
    command
        .arg("--file")
        .arg(&guard.txt)
        .arg("--voice")
        .arg(&options.voice)
        .arg("--rate")
        .arg(&options.rate)
        .arg("--write-media")
        .arg(&guard.mp3)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            return EdgeAttempt::Failed(format!(
                "failed to spawn edge-tts '{}': {}",
                settings.edge_bin, e
            ));
        }
    };
    let mut stderr_drain = spawn_stderr_drain(child.stderr.take());
    *lock(&ctx.active_child) = Some(child);
    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        terminate_active_child(&ctx.active_child);
        let _ = join_stderr_drain(stderr_drain.take());
        return EdgeAttempt::Interrupted(interrupt);
    }

    let wait_result = wait_active_child(ctx, req_id);
    let stderr_text = join_stderr_drain(stderr_drain.take());
    match wait_result {
        Ok(WaitResult::Exited(status)) => {
            if status.success() {
                EdgeAttempt::Exited {
                    success: true,
                    detail: String::new(),
                }
            } else {
                let detail = if stderr_text.trim().is_empty() {
                    format!("edge-tts exited with {}", status)
                } else {
                    format!("edge-tts exited with {}: {}", status, stderr_text.trim())
                };
                EdgeAttempt::Exited {
                    success: false,
                    detail,
                }
            }
        }
        Ok(WaitResult::Interrupted(interrupt)) => EdgeAttempt::Interrupted(interrupt),
        Ok(WaitResult::Missing) => EdgeAttempt::Failed("edge-tts child disappeared".to_string()),
        Err(e) => EdgeAttempt::Failed(format!("failed waiting for edge-tts: {}", e)),
    }
}

fn run_ffmpeg_stream(
    ctx: &WorkerContext,
    req_id: u64,
    settings: &EdgeSettings,
    guard: &TempFileGuard,
) -> TaskOutcome {
    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        return interrupt.into();
    }

    let mut command = Command::new(&settings.ffmpeg_bin);
    command
        .arg("-v")
        .arg("error")
        .arg("-i")
        .arg(&guard.mp3)
        .arg("-f")
        .arg("f32le")
        .arg("-ac")
        .arg("1")
        .arg("-ar")
        .arg(settings.output_sample_rate.to_string())
        .arg("pipe:1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            return TaskOutcome::Failed(format!(
                "failed to spawn ffmpeg '{}': {}",
                settings.ffmpeg_bin, e
            ));
        }
    };
    let mut stderr_drain = spawn_stderr_drain(child.stderr.take());
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = join_stderr_drain(stderr_drain.take());
        return TaskOutcome::Failed("ffmpeg stdout was not piped".to_string());
    };
    *lock(&ctx.active_child) = Some(child);
    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        terminate_active_child(&ctx.active_child);
        let _ = join_stderr_drain(stderr_drain.take());
        return interrupt.into();
    }

    let mut chunker = PcmChunker::new(settings.chunk_samples);
    let mut read_buf = [0u8; 8192];
    let mut read_error: Option<String> = None;

    loop {
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            terminate_active_child(&ctx.active_child);
            let _ = join_stderr_drain(stderr_drain.take());
            return interrupt.into();
        }
        match stdout.read(&mut read_buf) {
            Ok(0) => break,
            Ok(n) => {
                for chunk in chunker.push(&read_buf[..n]) {
                    if let Some(interrupt) = check_interrupt(ctx, req_id) {
                        terminate_active_child(&ctx.active_child);
                        let _ = join_stderr_drain(stderr_drain.take());
                        return interrupt.into();
                    }
                    if let Err(e) = send_audio_chunk(
                        ctx,
                        req_id,
                        settings.output_sample_rate,
                        chunk,
                        FLAG_STREAM_CHUNK,
                    ) {
                        terminate_active_child(&ctx.active_child);
                        let _ = join_stderr_drain(stderr_drain.take());
                        return TaskOutcome::Failed(format!(
                            "failed to send ffmpeg audio chunk: {}",
                            e
                        ));
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                read_error = Some(e.to_string());
                kill_active_child(&ctx.active_child);
                break;
            }
        }
    }

    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        terminate_active_child(&ctx.active_child);
        let _ = join_stderr_drain(stderr_drain.take());
        return interrupt.into();
    }

    let wait_result = match wait_active_child(ctx, req_id) {
        Ok(result) => result,
        Err(e) => {
            terminate_active_child(&ctx.active_child);
            let _ = join_stderr_drain(stderr_drain.take());
            return TaskOutcome::Failed(format!("failed waiting for ffmpeg: {}", e));
        }
    };
    let stderr_text = join_stderr_drain(stderr_drain.take());
    match wait_result {
        WaitResult::Interrupted(interrupt) => interrupt.into(),
        WaitResult::Missing => TaskOutcome::Failed("ffmpeg child disappeared".to_string()),
        WaitResult::Exited(status) => {
            if let Some(interrupt) = check_interrupt(ctx, req_id) {
                return interrupt.into();
            }
            if !status.success() || read_error.is_some() {
                let mut message = format!("ffmpeg exited with {}", status);
                let trimmed = stderr_text.trim();
                if !trimmed.is_empty() {
                    message.push_str(": ");
                    message.push_str(trimmed);
                }
                if let Some(error) = read_error {
                    message.push_str(" (");
                    message.push_str(&error);
                    message.push_str(")");
                }
                return TaskOutcome::Failed(message);
            }
            let remainder = chunker.finish();
            if let Err(e) = send_audio_chunk(
                ctx,
                req_id,
                settings.output_sample_rate,
                remainder,
                FLAG_STREAM_END,
            ) {
                return TaskOutcome::Failed(format!(
                    "failed to send final ffmpeg audio chunk: {}",
                    e
                ));
            }
            TaskOutcome::Completed
        }
    }
}

fn is_missing_voice_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("no audio was received")
        || (lower.contains("voice")
            && (lower.contains("not found")
                || lower.contains("invalid")
                || lower.contains("unknown")
                || lower.contains("unsupported")
                || lower.contains("does not exist")))
}

fn process_request_text(
    ctx: &WorkerContext,
    req_id: u64,
    text: &str,
    meta: Option<&Value>,
) -> TaskOutcome {
    let settings = lock(&ctx.settings).clone();
    let mut options = resolve_request_options(&settings, meta);
    let formatted = format_text_for_tts(text, options.append_flush);
    let guard = TempFileGuard::new(req_id);

    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        return interrupt.into();
    }
    if let Err(e) = fs::write(&guard.txt, formatted.as_bytes()) {
        return TaskOutcome::Failed(format!("failed to write edge-tts input file: {}", e));
    }

    let mut last_detail = String::new();
    let mut synthesized = false;
    let mut fallback_used = false;
    let mut attempt = 1;
    while attempt <= settings.max_retries {
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            return interrupt.into();
        }
        let _ = fs::remove_file(&guard.mp3);
        match run_edge_attempt(ctx, req_id, &settings, &options, &guard) {
            EdgeAttempt::Exited {
                success: true,
                detail: _,
            } => {
                synthesized = true;
                break;
            }
            EdgeAttempt::Exited {
                success: false,
                detail,
            } => {
                if settings.missing_voice_policy == MissingVoicePolicy::Fallback
                    && !fallback_used
                    && options.voice != settings.voice
                    && is_missing_voice_error(&detail)
                {
                    fallback_used = true;
                    println!(
                        "[voicy_edge_tts_adapter] Warning: voice '{}' failed ({}); falling back to default voice '{}'",
                        options.voice, detail, settings.voice
                    );
                    options.voice = settings.voice.clone();
                    continue;
                }
                last_detail = detail;
            }
            EdgeAttempt::Failed(detail) => {
                last_detail = detail;
            }
            EdgeAttempt::Interrupted(interrupt) => return interrupt.into(),
        }
        if attempt < settings.max_retries {
            let backoff_ms = settings.retry_backoff_ms.saturating_mul(u64::from(attempt));
            if let Some(interrupt) = sleep_interruptible(ctx, req_id, backoff_ms) {
                return interrupt.into();
            }
        }
        attempt += 1;
    }

    if !synthesized {
        return TaskOutcome::Failed(format!(
            "edge-tts failed after {} attempt(s): {}",
            settings.max_retries, last_detail
        ));
    }
    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        return interrupt.into();
    }
    run_ffmpeg_stream(ctx, req_id, &settings, &guard)
}

fn send_request_error(ctx: &WorkerContext, req_id: u64, code: u16, message: impl Into<String>) {
    if let Err(e) = send_adapter(
        &ctx.writer,
        &AdapterMsg::Error {
            req_id: Some(req_id),
            code,
            message: message.into(),
        },
    ) {
        eprintln!("[edge_tts:{}] failed to send error: {}", ctx.name, e);
    }
}

fn run_worker(ctx: WorkerContext, rx: Receiver<WorkerTask>) {
    loop {
        if ctx.shutdown.load(Ordering::SeqCst) {
            let _ = transition_adapter_parts(&ctx.adapter, &ctx.writer, AdapterState::HALT);
            break;
        }

        let task = match rx.recv_timeout(WORKER_POLL_INTERVAL) {
            Ok(task) => task,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                if ctx.shutdown.load(Ordering::SeqCst) {
                    let _ = transition_adapter_parts(&ctx.adapter, &ctx.writer, AdapterState::HALT);
                }
                break;
            }
        };

        if ctx.shutdown.load(Ordering::SeqCst) {
            let _ = transition_adapter_parts(&ctx.adapter, &ctx.writer, AdapterState::HALT);
            break;
        }

        if let Err(e) = transition_busy(&ctx.adapter, &ctx.writer) {
            eprintln!(
                "[edge_tts:{}] failed to transition to BUSY: {}",
                ctx.name, e
            );
        }

        let outcome = match task {
            WorkerTask::Ping => {
                if let Err(e) = send_adapter(
                    &ctx.writer,
                    &AdapterMsg::Pong {
                        name: ctx.name.clone(),
                    },
                ) {
                    eprintln!("[edge_tts:{}] failed to send Pong: {}", ctx.name, e);
                }
                TaskOutcome::Completed
            }
            WorkerTask::Unsupported { req_id, kind } => {
                send_request_error(
                    &ctx,
                    req_id,
                    GENERIC_ERROR_CODE,
                    format!("Unsupported request type {} on edge_tts adapter", kind),
                );
                lock(&ctx.cancelled).remove(&req_id);
                TaskOutcome::Completed
            }
            WorkerTask::RequestText { req_id, text, meta } => {
                let outcome = {
                    let _active_guard =
                        ActiveRequestGuard::new(Arc::clone(&ctx.active_req_id), req_id);
                    process_request_text(&ctx, req_id, &text, meta.as_ref())
                };
                lock(&ctx.cancelled).remove(&req_id);
                if !ctx.shutdown.load(Ordering::SeqCst) {
                    match &outcome {
                        TaskOutcome::Cancelled => {
                            send_request_error(&ctx, req_id, CANCELLED_ERROR_CODE, "cancelled");
                        }
                        TaskOutcome::Failed(message) => {
                            send_request_error(&ctx, req_id, GENERIC_ERROR_CODE, message.clone());
                        }
                        TaskOutcome::Completed | TaskOutcome::Shutdown => {}
                    }
                }
                outcome
            }
        };

        if ctx.shutdown.load(Ordering::SeqCst) || matches!(outcome, TaskOutcome::Shutdown) {
            let _ = transition_adapter_parts(&ctx.adapter, &ctx.writer, AdapterState::HALT);
            break;
        }
        if let Err(e) = transition_adapter_parts(&ctx.adapter, &ctx.writer, AdapterState::IDLE) {
            eprintln!(
                "[edge_tts:{}] failed to transition to IDLE: {}",
                ctx.name, e
            );
        }
    }
}

fn main() -> io::Result<()> {
    let name = std::env::var("VOICY_ADAPTER_ID")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "edge_tts".to_string());
    println!("[edge_tts:{}] starting", name);

    let mut write_stream = UnixStream::connect(get_runtime_dir().join("voicyAdapter.sock"))?;
    let mut reader = BufReader::new(write_stream.try_clone()?);

    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::Hello {
            id: name.clone(),
            stage: AdapterStage::TTS,
        },
    )?;

    let adapter = Arc::new(Mutex::new(Adapter::new(
        name.clone(),
        AdapterStage::TTS,
        true,
    )));
    let writer = Arc::new(Mutex::new(write_stream));
    transition_adapter_parts(&adapter, &writer, AdapterState::IDLE)?;

    let settings = Arc::new(Mutex::new(EdgeSettings::default()));
    let active_child = Arc::new(Mutex::new(None));
    let active_req_id = Arc::new(AtomicU64::new(0));
    let cancelled = Arc::new(Mutex::new(HashSet::new()));
    let shutdown = Arc::new(AtomicBool::new(false));

    let ctx = WorkerContext {
        adapter,
        writer,
        settings: Arc::clone(&settings),
        active_child: Arc::clone(&active_child),
        active_req_id: Arc::clone(&active_req_id),
        cancelled: Arc::clone(&cancelled),
        shutdown: Arc::clone(&shutdown),
        name: name.clone(),
    };
    let worker_ctx = ctx.clone();
    let (task_tx, task_rx) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("edge-tts-worker".to_string())
        .spawn(move || run_worker(worker_ctx, task_rx))?;

    loop {
        let msg: CoreMsg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) => {
                eprintln!("[edge_tts:{}] invalid message: {}", name, e);
                continue;
            }
        };

        match msg {
            CoreMsg::Init { config } => {
                let parsed = EdgeSettings::from_init_config(&config);
                *lock(&settings) = parsed;
            }
            CoreMsg::Ping => {
                let _ = task_tx.send(WorkerTask::Ping);
            }
            CoreMsg::RequestText { req_id, text, meta } => {
                let _ = task_tx.send(WorkerTask::RequestText { req_id, text, meta });
            }
            CoreMsg::RequestAudio { req_id, .. } => {
                let _ = task_tx.send(WorkerTask::Unsupported {
                    req_id,
                    kind: "RequestAudio",
                });
            }
            CoreMsg::RequestJson { req_id, .. } => {
                let _ = task_tx.send(WorkerTask::Unsupported {
                    req_id,
                    kind: "RequestJson",
                });
            }
            CoreMsg::Cancel { req_id } => {
                lock(&cancelled).insert(req_id);
                if should_kill_for_cancel(active_req_id.load(Ordering::SeqCst), req_id) {
                    kill_active_child(&active_child);
                }
            }
            CoreMsg::Suspend => {
                if let Err(e) =
                    transition_adapter_parts(&ctx.adapter, &ctx.writer, AdapterState::SUSPEND)
                {
                    eprintln!("[edge_tts:{}] failed to transition to SUSPEND: {}", name, e);
                }
            }
            CoreMsg::Resume => {
                if let Err(e) = transition_if_state(
                    &ctx.adapter,
                    &ctx.writer,
                    AdapterState::SUSPEND,
                    AdapterState::IDLE,
                ) {
                    eprintln!("[edge_tts:{}] failed to transition to IDLE: {}", name, e);
                }
            }
            CoreMsg::Halt => {
                shutdown.store(true, Ordering::SeqCst);
                kill_active_child(&active_child);
                break;
            }
        }
    }

    shutdown.store(true, Ordering::SeqCst);
    kill_active_child(&active_child);
    drop(task_tx);
    if let Err(e) = worker.join() {
        eprintln!("[edge_tts:{}] worker thread panicked: {:?}", name, e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn expected_default_edge_bin() -> String {
        default_edge_bin()
    }

    #[test]
    fn settings_defaults_and_init_parsing() {
        let defaults = EdgeSettings::default();
        assert_eq!(defaults.edge_bin, expected_default_edge_bin());
        assert_eq!(defaults.ffmpeg_bin, "ffmpeg");
        assert_eq!(defaults.voice, "en-US-AvaNeural");
        assert_eq!(defaults.rate, "+5%");
        assert_eq!(defaults.max_retries, 3);
        assert_eq!(defaults.retry_backoff_ms, 400);
        assert!(!defaults.append_flush);
        assert_eq!(defaults.output_sample_rate, 24_000);
        assert_eq!(defaults.chunk_samples, 4096);

        let parsed = EdgeSettings::from_init_config(&json!({
            "settings": {
                "edge_bin": "/opt/edge-tts",
                "ffmpeg_bin": "/opt/ffmpeg",
                "voice": "en-GB-SoniaNeural",
                "rate": "-10%",
                "max_retries": 5,
                "retry_backoff_ms": 250,
                "append_flush": true,
                "output_sample_rate": 16000,
                "chunk_samples": 1024
            }
        }));
        assert_eq!(parsed.edge_bin, "/opt/edge-tts");
        assert_eq!(parsed.ffmpeg_bin, "/opt/ffmpeg");
        assert_eq!(parsed.voice, "en-GB-SoniaNeural");
        assert_eq!(parsed.rate, "-10%");
        assert_eq!(parsed.max_retries, 5);
        assert_eq!(parsed.retry_backoff_ms, 250);
        assert!(parsed.append_flush);
        assert_eq!(parsed.output_sample_rate, 16000);
        assert_eq!(parsed.chunk_samples, 1024);
    }

    #[test]
    fn settings_ignore_invalid_and_missing_keys_safely() {
        let from_null = EdgeSettings::from_init_config(&Value::Null);
        assert_eq!(from_null, EdgeSettings::default());

        let parsed = EdgeSettings::from_init_config(&json!({
            "settings": {
                "voice": "en-GB-SoniaNeural",
                "max_retries": 0,
                "retry_backoff_ms": "not-a-number",
                "append_flush": "yes",
                "output_sample_rate": 0,
                "chunk_samples": 10,
                "ffmpeg_bin": 42
            }
        }));
        assert_eq!(parsed.voice, "en-GB-SoniaNeural");
        assert_eq!(parsed.max_retries, 1);
        assert_eq!(parsed.retry_backoff_ms, 400);
        assert!(!parsed.append_flush);
        assert_eq!(parsed.output_sample_rate, 24_000);
        assert_eq!(parsed.chunk_samples, 256);
        assert_eq!(parsed.ffmpeg_bin, "ffmpeg");
        assert_eq!(parsed.rate, "+5%");
    }

    #[test]
    fn per_request_meta_overrides_voice_rate_and_append_flush() {
        let settings = EdgeSettings {
            voice: "base-voice".to_string(),
            rate: "+0%".to_string(),
            append_flush: false,
            ..EdgeSettings::default()
        };

        let nested = resolve_request_options(
            &settings,
            Some(&json!({
                "options": {
                    "voice": "nested-voice",
                    "rate": "+15%",
                    "append_flush": true,
                    "edge_bin": "/evil/edge",
                    "ffmpeg_bin": "/evil/ffmpeg"
                }
            })),
        );
        assert_eq!(
            nested,
            RequestOptions {
                voice: "nested-voice".to_string(),
                rate: "+15%".to_string(),
                append_flush: true,
            }
        );

        let top_level = resolve_request_options(
            &settings,
            Some(&json!({
                "voice": "meta-voice",
                "rate": "-5%",
                "edge_bin": "/evil/edge",
                "ffmpeg_bin": "/evil/ffmpeg"
            })),
        );
        assert_eq!(
            top_level,
            RequestOptions {
                voice: "meta-voice".to_string(),
                rate: "-5%".to_string(),
                append_flush: false,
            }
        );

        let direct_precedence = resolve_request_options(
            &settings,
            Some(&json!({
                "voice": "direct-voice",
                "rate": "+20%",
                "options": {
                    "voice": "nested-voice",
                    "rate": "-20%",
                    "append_flush": true
                }
            })),
        );
        assert_eq!(direct_precedence.voice, "direct-voice");
        assert_eq!(direct_precedence.rate, "+20%");
        assert!(direct_precedence.append_flush);
    }

    #[test]
    fn append_flush_formats_text_with_prefix() {
        assert_eq!(format_text_for_tts("Hello there.", false), "Hello there.");
        assert_eq!(
            format_text_for_tts("Hello there.", true),
            "The, Hello there."
        );
        assert_eq!(format_text_for_tts("", true), "The, ");
    }

    #[test]
    fn temp_file_guard_deletes_files_on_drop() {
        let guard = TempFileGuard::new(42);
        fs::write(&guard.txt, b"text").unwrap();
        fs::write(&guard.mp3, b"mp3").unwrap();
        let txt = guard.txt.clone();
        let mp3 = guard.mp3.clone();
        assert!(txt.exists());
        assert!(mp3.exists());
        drop(guard);
        assert!(!txt.exists());
        assert!(!mp3.exists());
    }

    #[test]
    fn pcm_chunker_keeps_sample_alignment_across_odd_reads() {
        let input: Vec<u8> = (0..29u8).collect();
        let mut chunker = PcmChunker::new(2);
        let mut chunks = Vec::new();
        let mut offset = 0;
        for read_len in [3usize, 7, 1, 5, 13] {
            chunks.extend(chunker.push(&input[offset..offset + read_len]));
            offset += read_len;
        }
        let remainder = chunker.finish();
        assert_eq!(offset, input.len());

        assert_eq!(chunks.len(), 3);
        for chunk in &chunks {
            assert_eq!(chunk.len() % PCM_SAMPLE_BYTES, 0);
            assert_eq!(chunk.len(), 8);
        }
        assert_eq!(remainder.len() % PCM_SAMPLE_BYTES, 0);
        assert_eq!(remainder.len(), 4);

        let mut reassembled = Vec::new();
        for chunk in chunks {
            reassembled.extend_from_slice(&chunk);
        }
        reassembled.extend_from_slice(&remainder);
        assert_eq!(reassembled, input[..28]);
    }

    #[test]
    fn pcm_chunker_emits_empty_remainder_when_exact_and_waits_for_sample() {
        let mut chunker = PcmChunker::new(1);
        assert!(chunker.push(&[1, 2, 3]).is_empty());
        assert_eq!(chunker.push(&[4]), vec![vec![1, 2, 3, 4]]);
        assert!(chunker.finish().is_empty());

        let mut chunker = PcmChunker::new(2);
        let mut chunks = chunker.push(&[0u8; 16]);
        chunks.push(chunker.finish());
        assert_eq!(chunks, vec![vec![0u8; 8], vec![0u8; 8], Vec::new()]);
    }

    #[test]
    fn should_kill_for_cancel_only_matches_active_request() {
        assert!(!should_kill_for_cancel(0, 0));
        assert!(!should_kill_for_cancel(0, 7));
        assert!(should_kill_for_cancel(7, 7));
        assert!(!should_kill_for_cancel(7, 8));
        assert!(!should_kill_for_cancel(8, 7));
    }

    #[test]
    fn stderr_drain_caps_text_and_drains_pipe() {
        let total = STDERR_CAP_BYTES * 2 + 17;
        let data = vec![b'a'; total];
        let mut cursor = io::Cursor::new(data);
        let text = drain_reader_capped(&mut cursor, STDERR_CAP_BYTES);
        assert_eq!(text.len(), STDERR_CAP_BYTES);
        assert!(text.bytes().all(|byte| byte == b'a'));
        assert_eq!(cursor.position(), total as u64);

        let mut short = io::Cursor::new(b"short error".to_vec());
        assert_eq!(drain_reader_capped(&mut short, 64), "short error");

        let mut empty = io::Cursor::new(Vec::<u8>::new());
        assert_eq!(drain_reader_capped(&mut empty, 64), "");
        assert_eq!(join_stderr_drain(None), "");
    }

    #[test]
    fn missing_voice_policy_defaults_to_fallback_and_parses_error() {
        assert_eq!(
            EdgeSettings::default().missing_voice_policy,
            MissingVoicePolicy::Fallback
        );
        let parsed = EdgeSettings::from_init_config(&json!({
            "settings": { "missing_voice_policy": "error" }
        }));
        assert_eq!(parsed.missing_voice_policy, MissingVoicePolicy::Error);
    }

    #[test]
    fn is_missing_voice_error_matches_known_patterns() {
        assert!(is_missing_voice_error(
            "edge_tts.exceptions.NoAudioReceived: No audio was received."
        ));
        assert!(is_missing_voice_error("Voice 'xx-YY-Foo' not found"));
        assert!(is_missing_voice_error("Invalid voice parameter"));
        assert!(!is_missing_voice_error("connection timed out"));
    }
}
