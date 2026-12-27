use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use ptts::checkpoint::read_config;
use ptts::preprocess::Lang;
use ptts::synth::{SpeechOptions, Synth};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, AudioFrame,
    CoreMsg, SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(25);
const GENERIC_ERROR_CODE: u16 = 1;
const CANCELLED_ERROR_CODE: u16 = 499;
const MIN_CHUNK_SAMPLES: usize = 256;
const DEFAULT_CHUNK_SAMPLES: usize = 4096;
const DEFAULT_SAMPLE_RATE: u32 = 24_000;
const PCM_SAMPLE_BYTES: usize = 4;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum MissingVoicePolicy {
    #[default]
    Fallback,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct PhononSettings {
    default_model: Option<String>,
    default_voice: Option<String>,
    missing_voice_policy: MissingVoicePolicy,
    temperature: Option<f32>,
    seed: Option<u64>,
    cfg_coef: Option<f32>,
    max_tokens_per_chunk: Option<usize>,
    chunk_samples: usize,
    model_dir: Option<PathBuf>,
}

impl Default for PhononSettings {
    fn default() -> Self {
        Self {
            default_model: None,
            default_voice: None,
            missing_voice_policy: MissingVoicePolicy::default(),
            temperature: None,
            seed: None,
            cfg_coef: None,
            max_tokens_per_chunk: None,
            chunk_samples: DEFAULT_CHUNK_SAMPLES,
            model_dir: None,
        }
    }
}

impl PhononSettings {
    fn from_init_config(config: &Value) -> Self {
        let mut settings = Self::default();
        if let Some(values) = config.get("settings").and_then(Value::as_object) {
            if let Some(value) = parse_setting::<String>(values, "default_model") {
                settings.default_model = trim_non_empty(value);
            }
            if let Some(value) = parse_setting::<String>(values, "default_voice") {
                settings.default_voice = trim_non_empty(value);
            }
            if let Some(value) = parse_setting::<MissingVoicePolicy>(values, "missing_voice_policy")
            {
                settings.missing_voice_policy = value;
            }
            if let Some(value) = parse_setting::<f32>(values, "temperature") {
                settings.temperature = Some(value);
            }
            if let Some(value) = parse_setting::<u64>(values, "seed") {
                settings.seed = Some(value);
            }
            if let Some(value) = parse_setting::<f32>(values, "cfg_coef") {
                settings.cfg_coef = Some(value);
            }
            if let Some(value) = parse_setting::<usize>(values, "max_tokens_per_chunk") {
                settings.max_tokens_per_chunk = Some(value);
            }
            if let Some(value) = parse_setting::<usize>(values, "chunk_samples") {
                settings.chunk_samples = value;
            }
            if let Some(value) = parse_setting::<PathBuf>(values, "model_dir") {
                if !value.as_os_str().is_empty() {
                    settings.model_dir = Some(value);
                }
            }
        }
        settings.normalized()
    }

    fn normalized(mut self) -> Self {
        if self.chunk_samples < MIN_CHUNK_SAMPLES {
            self.chunk_samples = MIN_CHUNK_SAMPLES;
        }
        self.default_model = self.default_model.and_then(trim_non_empty);
        self.default_voice = self.default_voice.and_then(trim_non_empty);
        self
    }
}

fn trim_non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_setting<T: serde::de::DeserializeOwned>(
    values: &serde_json::Map<String, Value>,
    key: &str,
) -> Option<T> {
    values
        .get(key)
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct PhononModelConfig {
    #[serde(alias = "path")]
    model_dir: PathBuf,
    config_file: String,
    model_file: String,
    tokenizer_file: String,
    default_voice_file: String,
    voices_dir: String,
}

impl Default for PhononModelConfig {
    fn default() -> Self {
        Self {
            model_dir: PathBuf::new(),
            config_file: "config.json".to_string(),
            model_file: "model.q8.gguf".to_string(),
            tokenizer_file: "tokenizer.json".to_string(),
            default_voice_file: "default-voice.safetensors".to_string(),
            voices_dir: "voices".to_string(),
        }
    }
}

impl PhononModelConfig {
    fn from_dir(model_dir: PathBuf) -> Self {
        Self {
            model_dir,
            ..Self::default()
        }
    }

    fn normalized(mut self) -> Self {
        if self.config_file.trim().is_empty() {
            self.config_file = "config.json".to_string();
        }
        if self.model_file.trim().is_empty() {
            self.model_file = "model.q8.gguf".to_string();
        }
        if self.tokenizer_file.trim().is_empty() {
            self.tokenizer_file = "tokenizer.json".to_string();
        }
        if self.default_voice_file.trim().is_empty() {
            self.default_voice_file = "default-voice.safetensors".to_string();
        }
        if self.voices_dir.trim().is_empty() {
            self.voices_dir = "voices".to_string();
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
struct PhononConfig {
    settings: PhononSettings,
    models: BTreeMap<String, PhononModelConfig>,
}

impl PhononConfig {
    fn from_init_config(config: &Value) -> Self {
        let settings = PhononSettings::from_init_config(config);
        let mut models = BTreeMap::new();
        if let Some(entries) = config.get("models").and_then(Value::as_object) {
            for (alias, value) in entries {
                let parsed = match serde_json::from_value::<PhononModelConfig>(value.clone()) {
                    Ok(parsed) => parsed,
                    Err(_) => continue,
                };
                if parsed.model_dir.as_os_str().is_empty() {
                    continue;
                }
                models.insert(alias.clone(), parsed.normalized());
            }
        }
        Self { settings, models }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct RequestOptions {
    model: Option<String>,
    voice: Option<String>,
    temperature: Option<f32>,
    seed: Option<u64>,
    cfg_coef: Option<f32>,
    max_tokens_per_chunk: Option<usize>,
}

fn resolve_request_options(settings: &PhononSettings, meta: Option<&Value>) -> RequestOptions {
    let mut options = RequestOptions {
        model: settings.default_model.clone(),
        voice: settings.default_voice.clone(),
        temperature: settings.temperature,
        seed: settings.seed,
        cfg_coef: settings.cfg_coef,
        max_tokens_per_chunk: settings.max_tokens_per_chunk,
    };
    let Some(meta) = meta.and_then(Value::as_object) else {
        return options;
    };

    if let Some(nested) = meta.get("options").and_then(Value::as_object) {
        if let Some(voice) = non_empty_str(nested.get("voice")) {
            options.voice = Some(voice.to_string());
        }
        if let Some(model) = non_empty_str(nested.get("model")) {
            options.model = Some(model.to_string());
        }
        if let Some(value) = parse_value::<f32>(nested.get("temperature")) {
            options.temperature = Some(value);
        }
        if let Some(value) = parse_value::<u64>(nested.get("seed")) {
            options.seed = Some(value);
        }
        if let Some(value) = parse_value::<f32>(nested.get("cfg_coef")) {
            options.cfg_coef = Some(value);
        }
        if let Some(value) = parse_value::<usize>(nested.get("max_tokens_per_chunk")) {
            options.max_tokens_per_chunk = Some(value);
        }
    }
    if let Some(voice) = non_empty_str(meta.get("voice")) {
        options.voice = Some(voice.to_string());
    }
    if let Some(model) = non_empty_str(meta.get("model")) {
        options.model = Some(model.to_string());
    }

    options
}

fn parse_value<T: serde::de::DeserializeOwned>(value: Option<&Value>) -> Option<T> {
    value
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
}

fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn resolve_model(
    config: &PhononConfig,
    requested: Option<&str>,
) -> Result<(String, PhononModelConfig), String> {
    if let Some(alias) = requested.map(str::trim).filter(|alias| !alias.is_empty()) {
        return config
            .models
            .get(alias)
            .cloned()
            .map(|model| (alias.to_string(), model))
            .ok_or_else(|| format!("unknown phonon model alias '{}'", alias));
    }
    if let Some(alias) = config
        .settings
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|alias| !alias.is_empty())
    {
        return config
            .models
            .get(alias)
            .cloned()
            .map(|model| (alias.to_string(), model))
            .ok_or_else(|| format!("unknown phonon model alias '{}'", alias));
    }
    if config.models.len() == 1 {
        if let Some((alias, model)) = config.models.iter().next() {
            return Ok((alias.clone(), model.clone()));
        }
    }
    if let Some(dir) = config.settings.model_dir.as_ref() {
        let key = format!("dir:{}", dir.display());
        return Ok((key, PhononModelConfig::from_dir(dir.clone())));
    }
    Err("no phonon model configured".to_string())
}

fn default_voice_for_model(model: &PhononModelConfig) -> String {
    if model.model_dir.join(&model.default_voice_file).exists() {
        "default".to_string()
    } else {
        "Alfie".to_string()
    }
}

fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\n' || ch == '\r' {
            push_sentence(&mut sentences, &mut current);
            continue;
        }
        current.push(ch);
        if matches!(ch, '.' | '!' | '?') {
            let boundary = match chars.peek() {
                None => true,
                Some(next) => next.is_whitespace(),
            };
            if boundary {
                push_sentence(&mut sentences, &mut current);
            }
        }
    }
    push_sentence(&mut sentences, &mut current);
    sentences
}

fn push_sentence(sentences: &mut Vec<String>, current: &mut String) {
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        sentences.push(trimmed.to_string());
    }
    current.clear();
}

fn samples_to_bytes(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * PCM_SAMPLE_BYTES);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

struct PcmChunker {
    chunk_samples: usize,
    pending: Vec<f32>,
}

impl PcmChunker {
    fn new(chunk_samples: usize) -> Self {
        Self {
            chunk_samples: chunk_samples.max(1),
            pending: Vec::new(),
        }
    }

    fn push(&mut self, samples: &[f32]) -> Vec<Vec<u8>> {
        self.pending.extend_from_slice(samples);
        let mut chunks = Vec::new();
        while self.pending.len() >= self.chunk_samples {
            let rest = self.pending.split_off(self.chunk_samples);
            let chunk = std::mem::replace(&mut self.pending, rest);
            chunks.push(samples_to_bytes(&chunk));
        }
        chunks
    }

    fn finish(self) -> Vec<u8> {
        samples_to_bytes(&self.pending)
    }
}

struct LoadedModel {
    key: String,
    synth: Synth,
    available_voices: Vec<String>,
}

#[derive(Clone)]
struct WorkerContext {
    adapter: Arc<Mutex<Adapter>>,
    writer: Arc<Mutex<UnixStream>>,
    config: Arc<Mutex<PhononConfig>>,
    loaded: Arc<Mutex<Option<LoadedModel>>>,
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

enum WorkerTask {
    Preload,
    Unload,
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

fn build_synth(model: &PhononModelConfig) -> Result<(Synth, Vec<String>), String> {
    let config_path = model.model_dir.join(&model.config_file);
    let model_path = model.model_dir.join(&model.model_file);
    let tokenizer_path = model.model_dir.join(&model.tokenizer_file);
    let default_voice_path = model.model_dir.join(&model.default_voice_file);
    let voices_dir = model.model_dir.join(&model.voices_dir);

    for (label, path) in [
        ("config", &config_path),
        ("model", &model_path),
        ("tokenizer", &tokenizer_path),
    ] {
        if !path.is_file() {
            return Err(format!("missing phonon {} file: {}", label, path.display()));
        }
    }

    let cfg = read_config(&config_path).map_err(|e| {
        format!(
            "failed to read phonon config '{}': {}",
            config_path.display(),
            e
        )
    })?;
    let mut builder = Synth::builder(cfg, &model_path, Lang::En).tokenizer_file(&tokenizer_path);
    let mut available_voices = Vec::new();

    if default_voice_path.exists() {
        builder = builder.add_voice("default", &default_voice_path);
        available_voices.push("default".to_string());
    }
    if voices_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&voices_dir) {
            let mut voice_paths: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("safetensors"))
                .collect();
            voice_paths.sort();
            for path in voice_paths {
                if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                    builder = builder.add_voice(stem, &path);
                    if !available_voices.iter().any(|existing| existing == stem) {
                        available_voices.push(stem.to_string());
                    }
                }
            }
        }
    }

    let synth = builder.build().map_err(|e| {
        format!(
            "failed to load phonon model '{}': {}",
            model.model_dir.display(),
            e
        )
    })?;
    Ok((synth, available_voices))
}

fn resolve_voice(
    requested: Option<&str>,
    available_voices: &[String],
    model_default_voice: &str,
    policy: MissingVoicePolicy,
) -> Result<String, String> {
    let candidate = requested
        .map(str::trim)
        .filter(|voice| !voice.is_empty())
        .unwrap_or(model_default_voice);

    if available_voices.iter().any(|voice| voice == candidate) {
        return Ok(candidate.to_string());
    }

    if available_voices.is_empty() {
        return match policy {
            MissingVoicePolicy::Fallback => Ok(candidate.to_string()),
            MissingVoicePolicy::Error => Err(format!(
                "requested voice '{}' is unavailable because no voices are loaded",
                candidate
            )),
        };
    }

    match policy {
        MissingVoicePolicy::Error => Err(format!(
            "voice '{}' is not available (available: {})",
            candidate,
            available_voices.join(", ")
        )),
        MissingVoicePolicy::Fallback => {
            let fallback = if available_voices.iter().any(|v| v == model_default_voice) {
                model_default_voice.to_string()
            } else if available_voices.iter().any(|v| v == "default") {
                "default".to_string()
            } else {
                available_voices[0].clone()
            };
            println!(
                "[voicy_phonon_tts_adapter] Warning: voice '{}' not found; falling back to '{}'",
                candidate, fallback
            );
            Ok(fallback)
        }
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

fn send_empty_audio(ctx: &WorkerContext, req_id: u64) -> TaskOutcome {
    let sample_rate = lock(&ctx.loaded)
        .as_ref()
        .map(|loaded| loaded.synth.sample_rate())
        .unwrap_or(DEFAULT_SAMPLE_RATE);
    if let Err(e) = send_audio_chunk(ctx, req_id, sample_rate, Vec::new(), FLAG_STREAM_END) {
        return TaskOutcome::Failed(format!("failed to send empty phonon audio chunk: {}", e));
    }
    TaskOutcome::Completed
}

fn process_request_text(
    ctx: &WorkerContext,
    req_id: u64,
    text: &str,
    meta: Option<&Value>,
) -> TaskOutcome {
    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        return interrupt.into();
    }

    let config = lock(&ctx.config).clone();
    let options = resolve_request_options(&config.settings, meta);
    let sentences = split_sentences(text);
    if sentences.is_empty() {
        return send_empty_audio(ctx, req_id);
    }

    let (model_key, model_cfg) = match resolve_model(&config, options.model.as_deref()) {
        Ok(resolved) => resolved,
        Err(e) => return TaskOutcome::Failed(e),
    };

    let mut loaded_guard = lock(&ctx.loaded);
    let needs_reload = loaded_guard
        .as_ref()
        .map(|loaded| loaded.key != model_key)
        .unwrap_or(true);
    if needs_reload {
        *loaded_guard = None;
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            return interrupt.into();
        }
        let (synth, available_voices) = match build_synth(&model_cfg) {
            Ok(built) => built,
            Err(e) => {
                return TaskOutcome::Failed(format!(
                    "failed to load phonon model '{}': {}",
                    model_key, e
                ));
            }
        };
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            return interrupt.into();
        }
        *loaded_guard = Some(LoadedModel {
            key: model_key.clone(),
            synth,
            available_voices,
        });
    }

    let loaded = match loaded_guard.as_ref() {
        Some(loaded) => loaded,
        None => return TaskOutcome::Failed("phonon model was not loaded".to_string()),
    };
    let sample_rate = loaded.synth.sample_rate();
    let default_voice = default_voice_for_model(&model_cfg);
    let voice = match resolve_voice(
        options.voice.as_deref(),
        &loaded.available_voices,
        &default_voice,
        config.settings.missing_voice_policy,
    ) {
        Ok(voice) => voice,
        Err(e) => return TaskOutcome::Failed(e),
    };
    let speech_options = SpeechOptions {
        voice: Some(voice),
        temperature: options.temperature,
        seed: options.seed,
        cfg_coef: options.cfg_coef,
        max_tokens_per_chunk: options.max_tokens_per_chunk,
        post_process: None,
    };
    let mut chunker = PcmChunker::new(config.settings.chunk_samples);

    for sentence in sentences {
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            return interrupt.into();
        }
        let stream = match loaded.synth.stream_with(&sentence, &speech_options) {
            Ok(stream) => stream,
            Err(e) => return TaskOutcome::Failed(format!("phonon synthesis failed: {}", e)),
        };
        for item in stream {
            if let Some(interrupt) = check_interrupt(ctx, req_id) {
                return interrupt.into();
            }
            let samples = match item {
                Ok(samples) => samples,
                Err(e) => return TaskOutcome::Failed(format!("phonon synthesis failed: {}", e)),
            };
            for chunk in chunker.push(&samples) {
                if let Some(interrupt) = check_interrupt(ctx, req_id) {
                    return interrupt.into();
                }
                if let Err(e) = send_audio_chunk(ctx, req_id, sample_rate, chunk, FLAG_STREAM_CHUNK)
                {
                    return TaskOutcome::Failed(format!(
                        "failed to send phonon audio chunk: {}",
                        e
                    ));
                }
            }
        }
    }

    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        return interrupt.into();
    }
    let remainder = chunker.finish();
    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        return interrupt.into();
    }
    if let Err(e) = send_audio_chunk(ctx, req_id, sample_rate, remainder, FLAG_STREAM_END) {
        return TaskOutcome::Failed(format!("failed to send final phonon audio chunk: {}", e));
    }
    TaskOutcome::Completed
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
        eprintln!("[phonon_tts:{}] failed to send error: {}", ctx.name, e);
    }
}

fn should_preload(config: &PhononConfig) -> bool {
    config.settings.default_model.is_some()
        || config.models.len() == 1
        || config.settings.model_dir.is_some()
}

fn preload_model(ctx: &WorkerContext) -> TaskOutcome {
    let config = lock(&ctx.config).clone();
    *lock(&ctx.loaded) = None;
    if ctx.shutdown.load(Ordering::SeqCst) {
        return TaskOutcome::Shutdown;
    }
    if !should_preload(&config) {
        return TaskOutcome::Completed;
    }
    let (model_key, model_cfg) = match resolve_model(&config, None) {
        Ok(resolved) => resolved,
        Err(e) => {
            eprintln!("[phonon_tts:{}] cannot preload model: {}", ctx.name, e);
            return TaskOutcome::Completed;
        }
    };
    let (synth, available_voices) = match build_synth(&model_cfg) {
        Ok(built) => built,
        Err(e) => {
            eprintln!(
                "[phonon_tts:{}] failed to preload model '{}': {}",
                ctx.name, model_key, e
            );
            return TaskOutcome::Completed;
        }
    };
    if ctx.shutdown.load(Ordering::SeqCst) {
        return TaskOutcome::Shutdown;
    }
    *lock(&ctx.loaded) = Some(LoadedModel {
        key: model_key,
        synth,
        available_voices,
    });
    TaskOutcome::Completed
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

        if matches!(task, WorkerTask::Unload) {
            if lock(&ctx.adapter).state == AdapterState::SUSPEND {
                *lock(&ctx.loaded) = None;
            }
            continue;
        }

        if let Err(e) = transition_busy(&ctx.adapter, &ctx.writer) {
            eprintln!(
                "[phonon_tts:{}] failed to transition to BUSY: {}",
                ctx.name, e
            );
        }

        let outcome = match task {
            WorkerTask::Preload => preload_model(&ctx),
            WorkerTask::Unload => TaskOutcome::Completed,
            WorkerTask::Ping => {
                if let Err(e) = send_adapter(
                    &ctx.writer,
                    &AdapterMsg::Pong {
                        name: ctx.name.clone(),
                    },
                ) {
                    eprintln!("[phonon_tts:{}] failed to send Pong: {}", ctx.name, e);
                }
                TaskOutcome::Completed
            }
            WorkerTask::Unsupported { req_id, kind } => {
                send_request_error(
                    &ctx,
                    req_id,
                    GENERIC_ERROR_CODE,
                    format!("Unsupported request type {} on phonon_tts adapter", kind),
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
                "[phonon_tts:{}] failed to transition to IDLE: {}",
                ctx.name, e
            );
        }
    }
}

fn main() -> io::Result<()> {
    let name = std::env::var("VOICY_ADAPTER_ID")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "phonon_tts".to_string());
    println!("[phonon_tts:{}] starting", name);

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

    let config = Arc::new(Mutex::new(PhononConfig {
        settings: PhononSettings::default(),
        models: BTreeMap::new(),
    }));
    let loaded = Arc::new(Mutex::new(None));
    let active_req_id = Arc::new(AtomicU64::new(0));
    let cancelled = Arc::new(Mutex::new(HashSet::new()));
    let shutdown = Arc::new(AtomicBool::new(false));

    let ctx = WorkerContext {
        adapter,
        writer,
        config: Arc::clone(&config),
        loaded: Arc::clone(&loaded),
        active_req_id: Arc::clone(&active_req_id),
        cancelled: Arc::clone(&cancelled),
        shutdown: Arc::clone(&shutdown),
        name: name.clone(),
    };
    let worker_ctx = ctx.clone();
    let (task_tx, task_rx) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("phonon-tts-worker".to_string())
        .spawn(move || run_worker(worker_ctx, task_rx))?;

    loop {
        let msg: CoreMsg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) => {
                eprintln!("[phonon_tts:{}] invalid message: {}", name, e);
                continue;
            }
        };

        match msg {
            CoreMsg::Init { config: value } => {
                let parsed = PhononConfig::from_init_config(&value);
                *lock(&config) = parsed;
                let _ = task_tx.send(WorkerTask::Preload);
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
            }
            CoreMsg::Suspend => {
                match transition_if_state(
                    &ctx.adapter,
                    &ctx.writer,
                    AdapterState::IDLE,
                    AdapterState::SUSPEND,
                ) {
                    Ok(true) => {
                        let _ = task_tx.send(WorkerTask::Unload);
                    }
                    Ok(false) => {}
                    Err(e) => {
                        eprintln!(
                            "[phonon_tts:{}] failed to transition to SUSPEND: {}",
                            name, e
                        );
                    }
                }
            }
            CoreMsg::Resume => {
                if let Err(e) = transition_if_state(
                    &ctx.adapter,
                    &ctx.writer,
                    AdapterState::SUSPEND,
                    AdapterState::IDLE,
                ) {
                    eprintln!("[phonon_tts:{}] failed to transition to IDLE: {}", name, e);
                }
            }
            CoreMsg::Halt => {
                shutdown.store(true, Ordering::SeqCst);
                break;
            }
        }
    }

    shutdown.store(true, Ordering::SeqCst);
    drop(task_tx);
    if let Err(e) = worker.join() {
        eprintln!("[phonon_tts:{}] worker thread panicked: {:?}", name, e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settings_defaults_and_models_parsing() {
        let defaults = PhononSettings::default();
        assert_eq!(defaults.default_model, None);
        assert_eq!(defaults.default_voice, None);
        assert_eq!(defaults.temperature, None);
        assert_eq!(defaults.seed, None);
        assert_eq!(defaults.cfg_coef, None);
        assert_eq!(defaults.max_tokens_per_chunk, None);
        assert_eq!(defaults.chunk_samples, 4096);
        assert_eq!(defaults.model_dir, None);

        let config = PhononConfig::from_init_config(&json!({
            "settings": {
                "default_model": "alpha",
                "default_voice": "Bob",
                "temperature": 0.75,
                "seed": 1234,
                "cfg_coef": 1.5,
                "max_tokens_per_chunk": 96,
                "chunk_samples": 10,
                "model_dir": "/fallback/models"
            },
            "models": {
                "alpha": {
                    "path": "/models/alpha",
                    "config_file": "cfg.json",
                    "model_file": "weights.gguf",
                    "tokenizer_file": "tok.json",
                    "default_voice_file": "dv.safetensors",
                    "voices_dir": "custom-voices"
                },
                "beta": {
                    "model_dir": "/models/beta"
                }
            }
        }));
        assert_eq!(config.settings.default_model.as_deref(), Some("alpha"));
        assert_eq!(config.settings.default_voice.as_deref(), Some("Bob"));
        assert_eq!(config.settings.temperature, Some(0.75));
        assert_eq!(config.settings.seed, Some(1234));
        assert_eq!(config.settings.cfg_coef, Some(1.5));
        assert_eq!(config.settings.max_tokens_per_chunk, Some(96));
        assert_eq!(config.settings.chunk_samples, 256);
        assert_eq!(
            config.settings.model_dir,
            Some(PathBuf::from("/fallback/models"))
        );

        let alpha = config.models.get("alpha").unwrap();
        assert_eq!(alpha.model_dir, PathBuf::from("/models/alpha"));
        assert_eq!(alpha.config_file, "cfg.json");
        assert_eq!(alpha.model_file, "weights.gguf");
        assert_eq!(alpha.tokenizer_file, "tok.json");
        assert_eq!(alpha.default_voice_file, "dv.safetensors");
        assert_eq!(alpha.voices_dir, "custom-voices");

        let beta = config.models.get("beta").unwrap();
        assert_eq!(beta.model_dir, PathBuf::from("/models/beta"));
        assert_eq!(beta.config_file, "config.json");
        assert_eq!(beta.model_file, "model.q8.gguf");
        assert_eq!(beta.tokenizer_file, "tokenizer.json");
        assert_eq!(beta.default_voice_file, "default-voice.safetensors");
        assert_eq!(beta.voices_dir, "voices");
    }

    #[test]
    fn invalid_settings_and_model_entries_are_ignored_safely() {
        let from_null = PhononConfig::from_init_config(&Value::Null);
        assert_eq!(from_null.settings, PhononSettings::default());
        assert!(from_null.models.is_empty());

        let config = PhononConfig::from_init_config(&json!({
            "settings": {
                "default_model": 42,
                "default_voice": "   ",
                "temperature": "hot",
                "seed": -1,
                "cfg_coef": true,
                "max_tokens_per_chunk": -5,
                "chunk_samples": "many",
                "model_dir": 7,
                "unrelated": "ignored"
            },
            "models": {
                "missing_dir": { "config_file": "x.json" },
                "empty_dir": { "model_dir": "" },
                "wrong_type": "not-an-object",
                "valid": {
                    "model_dir": "/models/valid",
                    "config_file": "  ",
                    "extra_field": 123
                }
            }
        }));
        assert_eq!(config.settings.default_model, None);
        assert_eq!(config.settings.default_voice, None);
        assert_eq!(config.settings.temperature, None);
        assert_eq!(config.settings.seed, None);
        assert_eq!(config.settings.cfg_coef, None);
        assert_eq!(config.settings.max_tokens_per_chunk, None);
        assert_eq!(config.settings.chunk_samples, 4096);
        assert_eq!(config.settings.model_dir, None);
        assert_eq!(config.models.len(), 1);
        let valid = config.models.get("valid").unwrap();
        assert_eq!(valid.config_file, "config.json");
    }

    #[test]
    fn model_selection_precedence_and_unknown_alias_errors() {
        let mut config = PhononConfig {
            settings: PhononSettings::default(),
            models: BTreeMap::new(),
        };
        config.models.insert(
            "alpha".to_string(),
            PhononModelConfig::from_dir(PathBuf::from("/models/alpha")),
        );
        config.models.insert(
            "beta".to_string(),
            PhononModelConfig::from_dir(PathBuf::from("/models/beta")),
        );

        let (key, model) = resolve_model(&config, Some("alpha")).unwrap();
        assert_eq!(key, "alpha");
        assert_eq!(model.model_dir, PathBuf::from("/models/alpha"));

        config.settings.default_model = Some("beta".to_string());
        let (key, model) = resolve_model(&config, None).unwrap();
        assert_eq!(key, "beta");
        assert_eq!(model.model_dir, PathBuf::from("/models/beta"));

        let explicit_err = resolve_model(&config, Some("missing")).unwrap_err();
        assert!(explicit_err.contains("missing"));
        assert!(explicit_err.contains("unknown"));

        config.settings.default_model = Some("absent".to_string());
        let default_err = resolve_model(&config, None).unwrap_err();
        assert!(default_err.contains("absent"));
        assert!(default_err.contains("unknown"));

        config.settings.default_model = None;
        config.settings.model_dir = Some(PathBuf::from("/fallback"));
        let (key, model) = resolve_model(&config, None).unwrap();
        assert_eq!(key, "dir:/fallback");
        assert_eq!(model.model_dir, PathBuf::from("/fallback"));

        config.models.remove("beta");
        config.settings.model_dir = Some(PathBuf::from("/ignored-fallback"));
        let (key, model) = resolve_model(&config, None).unwrap();
        assert_eq!(key, "alpha");
        assert_eq!(model.model_dir, PathBuf::from("/models/alpha"));

        config.models.clear();
        config.settings.model_dir = None;
        let error = resolve_model(&config, None).unwrap_err();
        assert!(error.contains("no phonon model configured"));
    }

    #[test]
    fn per_request_meta_overrides_voice_model_and_synth_options() {
        let settings = PhononSettings {
            default_model: Some("base-model".to_string()),
            default_voice: Some("base-voice".to_string()),
            temperature: Some(0.3),
            seed: Some(7),
            cfg_coef: Some(1.2),
            max_tokens_per_chunk: Some(64),
            ..PhononSettings::default()
        };

        let defaults = resolve_request_options(&settings, None);
        assert_eq!(defaults.model.as_deref(), Some("base-model"));
        assert_eq!(defaults.voice.as_deref(), Some("base-voice"));
        assert_eq!(defaults.temperature, Some(0.3));
        assert_eq!(defaults.seed, Some(7));
        assert_eq!(defaults.cfg_coef, Some(1.2));
        assert_eq!(defaults.max_tokens_per_chunk, Some(64));

        let nested = resolve_request_options(
            &settings,
            Some(&json!({
                "options": {
                    "voice": "nested-voice",
                    "model": "nested-model",
                    "temperature": 0.9,
                    "seed": 99,
                    "cfg_coef": 2.0,
                    "max_tokens_per_chunk": 128,
                    "unrelated": true
                },
                "edge_bin": "/ignored"
            })),
        );
        assert_eq!(
            nested,
            RequestOptions {
                model: Some("nested-model".to_string()),
                voice: Some("nested-voice".to_string()),
                temperature: Some(0.9),
                seed: Some(99),
                cfg_coef: Some(2.0),
                max_tokens_per_chunk: Some(128),
            }
        );

        let direct_precedence = resolve_request_options(
            &settings,
            Some(&json!({
                "voice": "direct-voice",
                "model": "direct-model",
                "temperature": 0.1,
                "options": {
                    "voice": "nested-voice",
                    "model": "nested-model",
                    "temperature": 0.8,
                    "seed": 11
                }
            })),
        );
        assert_eq!(direct_precedence.model.as_deref(), Some("direct-model"));
        assert_eq!(direct_precedence.voice.as_deref(), Some("direct-voice"));
        assert_eq!(direct_precedence.temperature, Some(0.8));
        assert_eq!(direct_precedence.seed, Some(11));

        let invalid_values = resolve_request_options(
            &settings,
            Some(&json!({
                "voice": "  ",
                "model": 5,
                "options": {
                    "temperature": "warm",
                    "seed": -3,
                    "cfg_coef": false,
                    "max_tokens_per_chunk": "lots"
                }
            })),
        );
        assert_eq!(invalid_values.model.as_deref(), Some("base-model"));
        assert_eq!(invalid_values.voice.as_deref(), Some("base-voice"));
        assert_eq!(invalid_values.temperature, Some(0.3));
        assert_eq!(invalid_values.seed, Some(7));
        assert_eq!(invalid_values.cfg_coef, Some(1.2));
        assert_eq!(invalid_values.max_tokens_per_chunk, Some(64));
    }

    #[test]
    fn split_sentences_handles_punctuation_whitespace_and_empty_text() {
        assert_eq!(
            split_sentences("Hello world. How are you? Fine!"),
            vec!["Hello world.", "How are you?", "Fine!"]
        );
        assert_eq!(
            split_sentences("  First line\n\n  Second line  "),
            vec!["First line", "Second line"]
        );
        assert_eq!(
            split_sentences("Wait... really? Yes."),
            vec!["Wait...", "really?", "Yes."]
        );
        assert_eq!(split_sentences("No punctuation"), vec!["No punctuation"]);
        assert_eq!(split_sentences("What?! Great."), vec!["What?!", "Great."]);
        assert!(split_sentences("").is_empty());
        assert!(split_sentences("   \n\t  ").is_empty());
    }

    #[test]
    fn f32_pcm_chunker_handles_exact_multiple_remainder_and_empty() {
        let mut exact = PcmChunker::new(2);
        let chunks = exact.push(&[1.0, -2.0, 3.5, 4.25]);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0], samples_to_bytes(&[1.0, -2.0]));
        assert_eq!(chunks[1], samples_to_bytes(&[3.5, 4.25]));
        assert!(exact.finish().is_empty());

        let mut remainder = PcmChunker::new(2);
        let chunks = remainder.push(&[1.0, 2.0, 3.0]);
        assert_eq!(chunks, vec![samples_to_bytes(&[1.0, 2.0])]);
        assert_eq!(remainder.finish(), samples_to_bytes(&[3.0]));

        let mut empty = PcmChunker::new(4);
        assert!(empty.push(&[]).is_empty());
        assert!(empty.finish().is_empty());
        assert_eq!(samples_to_bytes(&[1.0]).len(), 4);
    }

    #[test]
    fn missing_voice_policy_defaults_to_fallback_and_parses_error() {
        assert_eq!(
            PhononSettings::default().missing_voice_policy,
            MissingVoicePolicy::Fallback
        );
        let cfg = PhononConfig::from_init_config(&json!({
            "settings": { "missing_voice_policy": "error" }
        }));
        assert_eq!(cfg.settings.missing_voice_policy, MissingVoicePolicy::Error);
    }

    #[test]
    fn resolve_voice_handles_present_fallback_and_error_policies() {
        let voices = vec!["default".to_string(), "alice".to_string(), "bob".to_string()];

        assert_eq!(
            resolve_voice(Some("alice"), &voices, "default", MissingVoicePolicy::Error).unwrap(),
            "alice"
        );
        assert_eq!(
            resolve_voice(
                Some("missing"),
                &voices,
                "default",
                MissingVoicePolicy::Fallback
            )
            .unwrap(),
            "default"
        );
        assert_eq!(
            resolve_voice(
                Some("missing"),
                &["alice".to_string(), "bob".to_string()],
                "default",
                MissingVoicePolicy::Fallback
            )
            .unwrap(),
            "alice"
        );
        let err = resolve_voice(
            Some("missing"),
            &voices,
            "default",
            MissingVoicePolicy::Error,
        )
        .expect_err("Error policy must reject missing voice");
        assert!(err.contains("missing"));
    }
}
