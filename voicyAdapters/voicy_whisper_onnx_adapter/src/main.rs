use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sherpa_rs::whisper::{WhisperConfig as SherpaWhisperConfig, WhisperRecognizer};
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, AudioFrame,
    CoreMsg, SampleFormat, FLAG_STREAM_END,
};

const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(25);
const GENERIC_ERROR_CODE: u16 = 1;
const CANCELLED_ERROR_CODE: u16 = 499;
const EXPECTED_SAMPLE_RATE: u32 = 16_000;
const DEFAULT_NUM_THREADS: i32 = 4;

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct WhisperSettings {
    default_model: Option<String>,
    provider: Option<String>,
    num_threads: i32,
    tail_paddings: i32,
    debug: bool,
    default_language: String,
}

impl Default for WhisperSettings {
    fn default() -> Self {
        Self {
            default_model: None,
            provider: None,
            num_threads: DEFAULT_NUM_THREADS,
            tail_paddings: 0,
            debug: false,
            default_language: "en".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WhisperModelConfig {
    #[serde(alias = "model_dir")]
    path: PathBuf,
    #[serde(default)]
    encoder: Option<String>,
    #[serde(default)]
    decoder: Option<String>,
    #[serde(default)]
    tokens: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    num_threads: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
struct WhisperConfig {
    settings: WhisperSettings,
    models: BTreeMap<String, WhisperModelConfig>,
}

impl WhisperConfig {
    fn empty() -> Self {
        Self {
            settings: WhisperSettings::default(),
            models: BTreeMap::new(),
        }
    }

    fn parse_init_config(value: &Value) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| "init config must be a JSON object".to_string())?;

        let settings = match object.get("settings") {
            Some(raw) => {
                let parsed: WhisperSettings = serde_json::from_value(raw.clone())
                    .map_err(|e| format!("invalid settings: {}", e))?;
                validate_settings(parsed)?
            }
            None => WhisperSettings::default(),
        };

        let models_value = object
            .get("models")
            .ok_or_else(|| "init config is missing 'models'".to_string())?;
        let models_object = models_value
            .as_object()
            .ok_or_else(|| "init config 'models' must be an object".to_string())?;
        if models_object.is_empty() {
            return Err("no whisper models configured".to_string());
        }

        let mut models = BTreeMap::new();
        for (alias, raw) in models_object {
            if alias.trim().is_empty() {
                return Err("whisper model alias must not be empty".to_string());
            }
            let parsed: WhisperModelConfig = serde_json::from_value(raw.clone())
                .map_err(|e| format!("invalid whisper model '{}': {}", alias, e))?;
            let normalized = validate_model_config(alias, parsed)?;
            models.insert(alias.clone(), normalized);
        }

        if let Some(default_model) = settings.default_model.as_deref() {
            if !models.contains_key(default_model) {
                return Err(format!("unknown whisper default_model '{}'", default_model));
            }
        }

        Ok(Self { settings, models })
    }

    fn validate_model_files(&self) -> Result<(), String> {
        for (alias, model) in &self.models {
            resolve_model_files(model).map_err(|e| format!("whisper model '{}': {}", alias, e))?;
        }
        Ok(())
    }
}

fn validate_settings(mut settings: WhisperSettings) -> Result<WhisperSettings, String> {
    if settings.num_threads <= 0 {
        return Err("settings.num_threads must be greater than 0".to_string());
    }
    if settings.tail_paddings < 0 {
        return Err("settings.tail_paddings must not be negative".to_string());
    }

    settings.default_language = settings.default_language.trim().to_string();
    if settings.default_language.is_empty() {
        return Err("settings.default_language must not be empty".to_string());
    }

    if let Some(provider) = settings.provider.take() {
        let provider = provider.trim();
        if provider.is_empty() {
            return Err("settings.provider must not be empty".to_string());
        }
        settings.provider = Some(provider.to_string());
    }

    if let Some(default_model) = settings.default_model.take() {
        let default_model = default_model.trim();
        if default_model.is_empty() {
            return Err("settings.default_model must not be empty".to_string());
        }
        settings.default_model = Some(default_model.to_string());
    }

    Ok(settings)
}

fn validate_model_config(
    alias: &str,
    mut model: WhisperModelConfig,
) -> Result<WhisperModelConfig, String> {
    if model.path.as_os_str().is_empty() {
        return Err(format!("whisper model '{}' is missing 'path'", alias));
    }

    model.encoder = normalize_optional_string(alias, "encoder", model.encoder)?;
    model.decoder = normalize_optional_string(alias, "decoder", model.decoder)?;
    model.tokens = normalize_optional_string(alias, "tokens", model.tokens)?;
    model.language = normalize_optional_string(alias, "language", model.language)?;

    if let Some(num_threads) = model.num_threads {
        if num_threads <= 0 {
            return Err(format!(
                "whisper model '{}'.num_threads must be greater than 0",
                alias
            ));
        }
    }

    Ok(model)
}

fn normalize_optional_string(
    alias: &str,
    field: &str,
    value: Option<String>,
) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "whisper model '{}'.{} must not be empty",
            alias, field
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn find_model_file(dir: &Path, kind: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut best_int8 = None;
    let mut fallback = None;

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.ends_with(".onnx") && name.contains(kind) {
            if name.contains("int8") {
                best_int8 = Some(entry.path());
            } else if fallback.is_none() {
                fallback = Some(entry.path());
            }
        }
    }

    best_int8.or(fallback)
}

fn find_tokens_file(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.ends_with(".txt") && (name.contains("tokens") || name.contains("vocab")) {
            return Some(entry.path());
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedModelFiles {
    encoder: PathBuf,
    decoder: PathBuf,
    tokens: PathBuf,
}

fn resolve_model_files(model: &WhisperModelConfig) -> Result<ResolvedModelFiles, String> {
    let dir = &model.path;
    if !dir.is_dir() {
        return Err(format!(
            "whisper model directory does not exist: {}",
            dir.display()
        ));
    }

    let encoder = resolve_model_component(dir, model.encoder.as_deref(), "encoder")?;
    let decoder = resolve_model_component(dir, model.decoder.as_deref(), "decoder")?;
    let tokens = resolve_tokens_component(dir, model.tokens.as_deref())?;

    Ok(ResolvedModelFiles {
        encoder,
        decoder,
        tokens,
    })
}

fn resolve_model_component(
    dir: &Path,
    configured: Option<&str>,
    kind: &str,
) -> Result<PathBuf, String> {
    let path = match configured {
        Some(file) => dir.join(file),
        None => find_model_file(dir, kind)
            .ok_or_else(|| format!("could not find {} ONNX file in {}", kind, dir.display()))?,
    };
    if !path.is_file() {
        return Err(format!("missing whisper {} file: {}", kind, path.display()));
    }
    Ok(path)
}

fn resolve_tokens_component(dir: &Path, configured: Option<&str>) -> Result<PathBuf, String> {
    let path = match configured {
        Some(file) => dir.join(file),
        None => find_tokens_file(dir)
            .ok_or_else(|| format!("could not find tokens file in {}", dir.display()))?,
    };
    if !path.is_file() {
        return Err(format!("missing whisper tokens file: {}", path.display()));
    }
    Ok(path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestOptions {
    model: Option<String>,
    language: Option<String>,
    tail_paddings: Option<i32>,
}

fn resolve_request_options(settings: &WhisperSettings, meta: Option<&Value>) -> RequestOptions {
    let mut options = RequestOptions {
        model: settings.default_model.clone(),
        language: None,
        tail_paddings: None,
    };
    let Some(meta) = meta.and_then(Value::as_object) else {
        return options;
    };

    if let Some(nested) = meta.get("options").and_then(Value::as_object) {
        if let Some(model) = non_empty_str(nested.get("model")) {
            options.model = Some(model.to_string());
        }
        if let Some(language) = non_empty_str(nested.get("language")) {
            options.language = Some(language.to_string());
        }
        if let Some(tail_paddings) =
            parse_value::<i32>(nested.get("tail_paddings")).filter(|value| *value >= 0)
        {
            options.tail_paddings = Some(tail_paddings);
        }
    }
    if let Some(model) = non_empty_str(meta.get("model")) {
        options.model = Some(model.to_string());
    }
    if let Some(language) = non_empty_str(meta.get("language")) {
        options.language = Some(language.to_string());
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
    config: &WhisperConfig,
    requested: Option<&str>,
) -> Result<(String, WhisperModelConfig), String> {
    if let Some(alias) = requested.map(str::trim).filter(|alias| !alias.is_empty()) {
        return config
            .models
            .get(alias)
            .cloned()
            .map(|model| (alias.to_string(), model))
            .ok_or_else(|| format!("unknown whisper model alias '{}'", alias));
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
            .ok_or_else(|| format!("unknown whisper model alias '{}'", alias));
    }
    if config.models.len() == 1 {
        if let Some((alias, model)) = config.models.iter().next() {
            return Ok((alias.clone(), model.clone()));
        }
    }
    Err("no whisper model configured; set settings.default_model or request meta.model".to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LoadKey {
    model: String,
    language: String,
    tail_paddings: i32,
    provider: Option<String>,
    num_threads: i32,
    debug: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EffectiveRequest {
    model_key: String,
    model: WhisperModelConfig,
    language: String,
    tail_paddings: i32,
    provider: Option<String>,
    num_threads: i32,
    debug: bool,
}

impl EffectiveRequest {
    fn load_key(&self) -> LoadKey {
        LoadKey {
            model: self.model_key.clone(),
            language: self.language.clone(),
            tail_paddings: self.tail_paddings,
            provider: self.provider.clone(),
            num_threads: self.num_threads,
            debug: self.debug,
        }
    }

    fn model_files(&self) -> Result<ResolvedModelFiles, String> {
        resolve_model_files(&self.model)
            .map_err(|e| format!("whisper model '{}': {}", self.model_key, e))
    }
}

fn resolve_effective_request(
    config: &WhisperConfig,
    meta: Option<&Value>,
) -> Result<EffectiveRequest, String> {
    let options = resolve_request_options(&config.settings, meta);
    let (model_key, model) = resolve_model(config, options.model.as_deref())?;
    let language = options
        .language
        .or_else(|| model.language.clone())
        .unwrap_or_else(|| config.settings.default_language.clone());
    let tail_paddings = options
        .tail_paddings
        .unwrap_or(config.settings.tail_paddings);
    let num_threads = model.num_threads.unwrap_or(config.settings.num_threads);

    Ok(EffectiveRequest {
        model_key,
        model,
        language,
        tail_paddings,
        provider: config.settings.provider.clone(),
        num_threads,
        debug: config.settings.debug,
    })
}

fn build_recognizer(effective: &EffectiveRequest) -> Result<WhisperRecognizer, String> {
    let files = effective.model_files()?;
    let config = SherpaWhisperConfig {
        encoder: files.encoder.to_string_lossy().into_owned(),
        decoder: files.decoder.to_string_lossy().into_owned(),
        tokens: files.tokens.to_string_lossy().into_owned(),
        language: effective.language.clone(),
        bpe_vocab: None,
        tail_paddings: Some(effective.tail_paddings),
        provider: effective.provider.clone(),
        num_threads: Some(effective.num_threads),
        debug: effective.debug,
    };
    WhisperRecognizer::new(config).map_err(|e| {
        format!(
            "failed to load whisper model '{}': {}",
            effective.model_key, e
        )
    })
}

fn decode_audio_frame(audio: &AudioFrame) -> Result<Vec<f32>, String> {
    let sample_bytes = match audio.format {
        SampleFormat::F32LE => 4usize,
        SampleFormat::I16LE => 2usize,
    };

    if audio.channels == 0 {
        return Err("audio frame has 0 channels".to_string());
    }
    if audio.sample_rate != EXPECTED_SAMPLE_RATE {
        return Err(format!(
            "unsupported audio sample rate {} Hz; whisper_onnx requires 16000 Hz",
            audio.sample_rate
        ));
    }

    let channels = usize::from(audio.channels);
    let frame_bytes = sample_bytes * channels;
    if audio.samples.len() % frame_bytes != 0 {
        return Err(format!(
            "misaligned audio PCM: {} bytes is not a multiple of {} channel(s) of {}-byte samples",
            audio.samples.len(),
            channels,
            sample_bytes
        ));
    }

    let mut mono = Vec::with_capacity(audio.samples.len() / frame_bytes);
    for frame in audio.samples.chunks_exact(frame_bytes) {
        let mut sum = 0.0f32;
        for channel in 0..channels {
            let offset = channel * sample_bytes;
            let sample = match audio.format {
                SampleFormat::F32LE => {
                    let bytes = &frame[offset..offset + 4];
                    f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
                }
                SampleFormat::I16LE => {
                    let bytes = &frame[offset..offset + 2];
                    i16::from_le_bytes([bytes[0], bytes[1]]) as f32 / 32768.0
                }
            };
            sum += sample;
        }
        mono.push(sum / channels as f32);
    }
    Ok(mono)
}

struct LoadedModel {
    key: LoadKey,
    recognizer: WhisperRecognizer,
}

#[derive(Clone)]
struct WorkerContext {
    adapter: Arc<Mutex<Adapter>>,
    writer: Arc<Mutex<UnixStream>>,
    config: Arc<Mutex<WhisperConfig>>,
    loaded: Arc<Mutex<Option<LoadedModel>>>,
    cancelled: Arc<Mutex<HashSet<u64>>>,
    shutdown: Arc<AtomicBool>,
    name: String,
}

enum WorkerTask {
    Preload,
    Unload,
    Ping,
    RequestAudio {
        req_id: u64,
        audio: AudioFrame,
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

fn response_meta(effective: &EffectiveRequest) -> Value {
    json!({
        "language": effective.language.clone(),
        "model": effective.model_key.clone(),
    })
}

fn send_response_text(
    ctx: &WorkerContext,
    req_id: u64,
    text: String,
    meta: Value,
) -> io::Result<()> {
    send_adapter(
        &ctx.writer,
        &AdapterMsg::ResponseText {
            req_id,
            text,
            meta: Some(meta),
            flags: FLAG_STREAM_END,
        },
    )
}

fn process_request_audio(
    ctx: &WorkerContext,
    req_id: u64,
    audio: &AudioFrame,
    meta: Option<&Value>,
) -> TaskOutcome {
    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        return interrupt.into();
    }

    let config = lock(&ctx.config).clone();
    let effective = match resolve_effective_request(&config, meta) {
        Ok(effective) => effective,
        Err(e) => return TaskOutcome::Failed(e),
    };
    let samples = match decode_audio_frame(audio) {
        Ok(samples) => samples,
        Err(e) => return TaskOutcome::Failed(e),
    };
    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        return interrupt.into();
    }

    let meta_value = response_meta(&effective);
    if samples.is_empty() {
        if let Err(e) = send_response_text(ctx, req_id, String::new(), meta_value) {
            return TaskOutcome::Failed(format!("failed to send whisper response: {}", e));
        }
        return TaskOutcome::Completed;
    }

    let key = effective.load_key();
    let mut loaded_guard = lock(&ctx.loaded);
    let needs_reload = loaded_guard
        .as_ref()
        .map(|loaded| loaded.key != key)
        .unwrap_or(true);
    if needs_reload {
        *loaded_guard = None;
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            return interrupt.into();
        }
        let recognizer = match build_recognizer(&effective) {
            Ok(recognizer) => recognizer,
            Err(e) => return TaskOutcome::Failed(e),
        };
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            return interrupt.into();
        }
        *loaded_guard = Some(LoadedModel { key, recognizer });
    }

    let text = {
        let loaded = match loaded_guard.as_mut() {
            Some(loaded) => loaded,
            None => return TaskOutcome::Failed("whisper model was not loaded".to_string()),
        };
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            return interrupt.into();
        }
        let result = loaded.recognizer.transcribe(EXPECTED_SAMPLE_RATE, &samples);
        if let Some(interrupt) = check_interrupt(ctx, req_id) {
            return interrupt.into();
        }
        result.text.trim().to_string()
    };
    drop(loaded_guard);

    if let Some(interrupt) = check_interrupt(ctx, req_id) {
        return interrupt.into();
    }
    if let Err(e) = send_response_text(ctx, req_id, text, meta_value) {
        return TaskOutcome::Failed(format!("failed to send whisper response: {}", e));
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
        eprintln!("[whisper_onnx:{}] failed to send error: {}", ctx.name, e);
    }
}

fn should_preload(config: &WhisperConfig) -> bool {
    config.settings.default_model.is_some() || config.models.len() == 1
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
    let effective = match resolve_effective_request(&config, None) {
        Ok(effective) => effective,
        Err(e) => {
            eprintln!("[whisper_onnx:{}] cannot preload model: {}", ctx.name, e);
            return TaskOutcome::Completed;
        }
    };
    let recognizer = match build_recognizer(&effective) {
        Ok(recognizer) => recognizer,
        Err(e) => {
            eprintln!(
                "[whisper_onnx:{}] failed to preload model '{}': {}",
                ctx.name, effective.model_key, e
            );
            return TaskOutcome::Completed;
        }
    };
    if ctx.shutdown.load(Ordering::SeqCst) {
        return TaskOutcome::Shutdown;
    }
    *lock(&ctx.loaded) = Some(LoadedModel {
        key: effective.load_key(),
        recognizer,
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
            let adapter = lock(&ctx.adapter);
            if adapter.state == AdapterState::SUSPEND {
                *lock(&ctx.loaded) = None;
            }
            continue;
        }

        if let Err(e) = transition_busy(&ctx.adapter, &ctx.writer) {
            eprintln!(
                "[whisper_onnx:{}] failed to transition to BUSY: {}",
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
                    eprintln!("[whisper_onnx:{}] failed to send Pong: {}", ctx.name, e);
                }
                TaskOutcome::Completed
            }
            WorkerTask::Unsupported { req_id, kind } => {
                send_request_error(
                    &ctx,
                    req_id,
                    GENERIC_ERROR_CODE,
                    format!("Unsupported request type {} on whisper_onnx adapter", kind),
                );
                lock(&ctx.cancelled).remove(&req_id);
                TaskOutcome::Completed
            }
            WorkerTask::RequestAudio {
                req_id,
                audio,
                meta,
            } => {
                let outcome = process_request_audio(&ctx, req_id, &audio, meta.as_ref());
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
                "[whisper_onnx:{}] failed to transition to IDLE: {}",
                ctx.name, e
            );
        }
    }
}

fn main() -> io::Result<()> {
    let name = std::env::var("VOICY_ADAPTER_ID")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "whisper_onnx".to_string());
    println!("[whisper_onnx:{}] starting", name);

    let mut write_stream = UnixStream::connect(get_runtime_dir().join("voicyAdapter.sock"))?;
    let mut reader = BufReader::new(write_stream.try_clone()?);

    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::Hello {
            id: name.clone(),
            stage: AdapterStage::STT,
        },
    )?;

    let adapter = Arc::new(Mutex::new(Adapter::new(
        name.clone(),
        AdapterStage::STT,
        true,
    )));
    let writer = Arc::new(Mutex::new(write_stream));
    transition_adapter_parts(&adapter, &writer, AdapterState::IDLE)?;

    let config = Arc::new(Mutex::new(WhisperConfig::empty()));
    let loaded = Arc::new(Mutex::new(None));
    let cancelled = Arc::new(Mutex::new(HashSet::new()));
    let shutdown = Arc::new(AtomicBool::new(false));

    let ctx = WorkerContext {
        adapter,
        writer: Arc::clone(&writer),
        config: Arc::clone(&config),
        loaded: Arc::clone(&loaded),
        cancelled: Arc::clone(&cancelled),
        shutdown: Arc::clone(&shutdown),
        name: name.clone(),
    };
    let worker_ctx = ctx.clone();
    let (task_tx, task_rx) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("whisper-onnx-worker".to_string())
        .spawn(move || run_worker(worker_ctx, task_rx))?;

    loop {
        let msg: CoreMsg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) => {
                eprintln!("[whisper_onnx:{}] invalid message: {}", name, e);
                continue;
            }
        };

        match msg {
            CoreMsg::Init { config: value } => {
                let parsed = WhisperConfig::parse_init_config(&value).and_then(|parsed| {
                    parsed.validate_model_files()?;
                    Ok(parsed)
                });
                match parsed {
                    Ok(parsed) => {
                        *lock(&config) = parsed;
                        let _ = task_tx.send(WorkerTask::Preload);
                    }
                    Err(e) => {
                        eprintln!("[whisper_onnx:{}] invalid init config: {}", name, e);
                        if let Err(send_err) = send_adapter(
                            &writer,
                            &AdapterMsg::Error {
                                req_id: None,
                                code: GENERIC_ERROR_CODE,
                                message: format!("invalid whisper_onnx config: {}", e),
                            },
                        ) {
                            eprintln!(
                                "[whisper_onnx:{}] failed to send init error: {}",
                                name, send_err
                            );
                        }
                    }
                }
            }
            CoreMsg::Ping => {
                let _ = task_tx.send(WorkerTask::Ping);
            }
            CoreMsg::RequestAudio {
                req_id,
                audio,
                meta,
            } => {
                let _ = task_tx.send(WorkerTask::RequestAudio {
                    req_id,
                    audio,
                    meta,
                });
            }
            CoreMsg::RequestText { req_id, .. } => {
                let _ = task_tx.send(WorkerTask::Unsupported {
                    req_id,
                    kind: "RequestText",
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
                            "[whisper_onnx:{}] failed to transition to SUSPEND: {}",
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
                    eprintln!(
                        "[whisper_onnx:{}] failed to transition to IDLE: {}",
                        name, e
                    );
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
        eprintln!("[whisper_onnx:{}] worker thread panicked: {:?}", name, e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path =
                std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), id));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn model(path: &str) -> WhisperModelConfig {
        WhisperModelConfig {
            path: PathBuf::from(path),
            encoder: None,
            decoder: None,
            tokens: None,
            language: None,
            num_threads: None,
        }
    }

    fn f32_bytes(values: &[f32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn i16_bytes(values: &[i16]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn audio_frame(
        sample_rate: u32,
        channels: u16,
        format: SampleFormat,
        samples: Vec<u8>,
    ) -> AudioFrame {
        AudioFrame {
            sample_rate,
            channels,
            format,
            samples,
        }
    }

    #[test]
    fn settings_and_models_parse_with_path_and_model_dir_aliases() {
        let defaults = WhisperSettings::default();
        assert_eq!(defaults.default_model, None);
        assert_eq!(defaults.provider, None);
        assert_eq!(defaults.num_threads, 4);
        assert_eq!(defaults.tail_paddings, 0);
        assert!(!defaults.debug);
        assert_eq!(defaults.default_language, "en");

        let config = WhisperConfig::parse_init_config(&json!({
            "settings": {
                "default_model": " alpha ",
                "provider": " cpu ",
                "num_threads": 6,
                "tail_paddings": 2,
                "debug": true,
                "default_language": " fr "
            },
            "models": {
                "alpha": {
                    "path": "/models/alpha",
                    "encoder": "enc.onnx",
                    "decoder": "dec.onnx",
                    "tokens": "tokens.txt",
                    "language": " en ",
                    "num_threads": 3
                },
                "beta": {
                    "model_dir": "/models/beta"
                }
            }
        }))
        .unwrap();

        assert_eq!(config.settings.default_model.as_deref(), Some("alpha"));
        assert_eq!(config.settings.provider.as_deref(), Some("cpu"));
        assert_eq!(config.settings.num_threads, 6);
        assert_eq!(config.settings.tail_paddings, 2);
        assert!(config.settings.debug);
        assert_eq!(config.settings.default_language, "fr");

        let alpha = config.models.get("alpha").unwrap();
        assert_eq!(alpha.path, PathBuf::from("/models/alpha"));
        assert_eq!(alpha.encoder.as_deref(), Some("enc.onnx"));
        assert_eq!(alpha.decoder.as_deref(), Some("dec.onnx"));
        assert_eq!(alpha.tokens.as_deref(), Some("tokens.txt"));
        assert_eq!(alpha.language.as_deref(), Some("en"));
        assert_eq!(alpha.num_threads, Some(3));

        let beta = config.models.get("beta").unwrap();
        assert_eq!(beta.path, PathBuf::from("/models/beta"));
        assert_eq!(beta.encoder, None);
        assert_eq!(beta.decoder, None);
        assert_eq!(beta.tokens, None);
        assert_eq!(beta.language, None);
        assert_eq!(beta.num_threads, None);

        let bad_type = WhisperConfig::parse_init_config(&json!({
            "settings": { "num_threads": "four" },
            "models": { "a": { "path": "/a" } }
        }));
        assert!(bad_type.is_err());

        let zero_threads = WhisperConfig::parse_init_config(&json!({
            "settings": { "num_threads": 0 },
            "models": { "a": { "path": "/a" } }
        }));
        assert!(zero_threads.is_err());

        let missing_models = WhisperConfig::parse_init_config(&json!({
            "settings": {}
        }));
        assert!(missing_models.is_err());

        let unknown_default = WhisperConfig::parse_init_config(&json!({
            "settings": { "default_model": "missing" },
            "models": { "a": { "path": "/a" } }
        }))
        .unwrap_err();
        assert!(unknown_default.contains("unknown"));
        assert!(unknown_default.contains("missing"));
    }

    #[test]
    fn model_selection_precedence_and_unknown_alias_errors() {
        let mut config = WhisperConfig {
            settings: WhisperSettings::default(),
            models: BTreeMap::new(),
        };
        config
            .models
            .insert("alpha".to_string(), model("/models/alpha"));
        config
            .models
            .insert("beta".to_string(), model("/models/beta"));

        let error = resolve_model(&config, None).unwrap_err();
        assert!(error.contains("no whisper model configured"));

        let (key, selected) = resolve_model(&config, Some("beta")).unwrap();
        assert_eq!(key, "beta");
        assert_eq!(selected.path, PathBuf::from("/models/beta"));

        config.settings.default_model = Some("alpha".to_string());
        let (key, selected) = resolve_model(&config, None).unwrap();
        assert_eq!(key, "alpha");
        assert_eq!(selected.path, PathBuf::from("/models/alpha"));

        let (key, _) = resolve_model(&config, Some("beta")).unwrap();
        assert_eq!(key, "beta");

        let error = resolve_model(&config, Some("missing")).unwrap_err();
        assert!(error.contains("unknown"));
        assert!(error.contains("missing"));

        config.models.remove("alpha");
        config.settings.default_model = None;
        let (key, _) = resolve_model(&config, None).unwrap();
        assert_eq!(key, "beta");

        config.models.clear();
        let error = resolve_model(&config, None).unwrap_err();
        assert!(error.contains("no whisper model configured"));
    }

    #[test]
    fn model_file_discovery_prefers_int8_and_cleans_temp_dir() {
        let dir = TempDir::new("voicy_whisper_onnx_files");
        fs::write(dir.path().join("encoder.onnx"), b"x").unwrap();
        assert_eq!(
            find_model_file(dir.path(), "encoder"),
            Some(dir.path().join("encoder.onnx"))
        );

        fs::write(dir.path().join("encoder.int8.onnx"), b"x").unwrap();
        assert_eq!(
            find_model_file(dir.path(), "encoder"),
            Some(dir.path().join("encoder.int8.onnx"))
        );
        assert_eq!(find_model_file(dir.path(), "decoder"), None);

        fs::write(dir.path().join("decoder.int8.onnx"), b"x").unwrap();
        fs::write(dir.path().join("tokens.txt"), b"x").unwrap();
        assert_eq!(
            find_tokens_file(dir.path()),
            Some(dir.path().join("tokens.txt"))
        );

        let discovery_model = WhisperModelConfig {
            path: dir.path().to_path_buf(),
            encoder: None,
            decoder: None,
            tokens: None,
            language: None,
            num_threads: None,
        };
        let files = resolve_model_files(&discovery_model).unwrap();
        assert_eq!(files.encoder, dir.path().join("encoder.int8.onnx"));
        assert_eq!(files.decoder, dir.path().join("decoder.int8.onnx"));
        assert_eq!(files.tokens, dir.path().join("tokens.txt"));

        fs::remove_file(dir.path().join("tokens.txt")).unwrap();
        fs::write(dir.path().join("vocab.txt"), b"x").unwrap();
        assert_eq!(
            find_tokens_file(dir.path()),
            Some(dir.path().join("vocab.txt"))
        );

        let empty = TempDir::new("voicy_whisper_onnx_empty");
        let missing_model = model(empty.path().to_str().unwrap());
        let error = resolve_model_files(&missing_model).unwrap_err();
        assert!(error.contains("encoder"));

        let saved = dir.path().to_path_buf();
        drop(dir);
        assert!(!saved.exists());
    }

    #[test]
    fn pcm_decode_handles_formats_downmix_and_rejects_invalid_frames() {
        let mono_f32 = decode_audio_frame(&audio_frame(
            16_000,
            1,
            SampleFormat::F32LE,
            f32_bytes(&[0.5, -0.25]),
        ))
        .unwrap();
        assert_eq!(mono_f32, vec![0.5, -0.25]);

        let mono_i16 = decode_audio_frame(&audio_frame(
            16_000,
            1,
            SampleFormat::I16LE,
            i16_bytes(&[16384, -16384]),
        ))
        .unwrap();
        assert_eq!(mono_i16, vec![0.5, -0.5]);

        let stereo = decode_audio_frame(&audio_frame(
            16_000,
            2,
            SampleFormat::F32LE,
            f32_bytes(&[1.0, -1.0, 0.25, 0.75]),
        ))
        .unwrap();
        assert_eq!(stereo, vec![0.0, 0.5]);

        let zero_channels =
            decode_audio_frame(&audio_frame(16_000, 0, SampleFormat::F32LE, Vec::new()))
                .unwrap_err();
        assert!(zero_channels.contains("0 channels"));

        let misaligned_mono = decode_audio_frame(&audio_frame(
            16_000,
            1,
            SampleFormat::F32LE,
            vec![0, 1, 2, 3, 4],
        ))
        .unwrap_err();
        assert!(misaligned_mono.contains("misaligned"));

        let misaligned_stereo =
            decode_audio_frame(&audio_frame(16_000, 2, SampleFormat::I16LE, vec![0, 0, 0]))
                .unwrap_err();
        assert!(misaligned_stereo.contains("misaligned"));

        let bad_rate = decode_audio_frame(&audio_frame(
            44_100,
            1,
            SampleFormat::I16LE,
            i16_bytes(&[0]),
        ))
        .unwrap_err();
        assert!(bad_rate.contains("16000"));

        assert!(
            decode_audio_frame(&audio_frame(16_000, 1, SampleFormat::F32LE, Vec::new()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn per_request_meta_overrides_and_load_key_change_detection() {
        let mut config = WhisperConfig {
            settings: WhisperSettings::default(),
            models: BTreeMap::new(),
        };
        config.settings.default_model = Some("base".to_string());
        config.settings.provider = Some("cpu".to_string());
        config
            .models
            .insert("base".to_string(), model("/models/base"));
        let mut other = model("/models/other");
        other.language = Some("es".to_string());
        other.num_threads = Some(2);
        config.models.insert("other".to_string(), other);

        let base = resolve_effective_request(&config, None).unwrap();
        assert_eq!(base.model_key, "base");
        assert_eq!(base.language, "en");
        assert_eq!(base.num_threads, 4);
        assert_eq!(base.tail_paddings, 0);
        assert_eq!(base.provider.as_deref(), Some("cpu"));
        assert!(!base.debug);

        let nested = resolve_effective_request(
            &config,
            Some(&json!({
                "options": {
                    "model": "other",
                    "language": "fr",
                    "tail_paddings": 2
                }
            })),
        )
        .unwrap();
        assert_eq!(nested.model_key, "other");
        assert_eq!(nested.language, "fr");
        assert_eq!(nested.tail_paddings, 2);
        assert_eq!(nested.num_threads, 2);

        let direct = resolve_effective_request(
            &config,
            Some(&json!({
                "model": "other",
                "language": "de",
                "options": {
                    "model": "base",
                    "language": "fr",
                    "tail_paddings": 5
                }
            })),
        )
        .unwrap();
        assert_eq!(direct.model_key, "other");
        assert_eq!(direct.language, "de");
        assert_eq!(direct.tail_paddings, 5);
        assert_eq!(direct.num_threads, 2);
        assert_ne!(base.load_key(), direct.load_key());

        let base_again = resolve_effective_request(&config, None).unwrap();
        assert_eq!(base.load_key(), base_again.load_key());

        let mut changed = config.clone();
        changed.settings.provider = Some("cuda".to_string());
        assert_ne!(
            base.load_key(),
            resolve_effective_request(&changed, None)
                .unwrap()
                .load_key()
        );

        changed = config.clone();
        changed.settings.num_threads = 8;
        assert_ne!(
            base.load_key(),
            resolve_effective_request(&changed, None)
                .unwrap()
                .load_key()
        );

        changed = config.clone();
        changed.settings.debug = true;
        assert_ne!(
            base.load_key(),
            resolve_effective_request(&changed, None)
                .unwrap()
                .load_key()
        );

        changed = config.clone();
        changed.settings.tail_paddings = 4;
        assert_ne!(
            base.load_key(),
            resolve_effective_request(&changed, None)
                .unwrap()
                .load_key()
        );

        changed = config.clone();
        changed.settings.default_language = "fr".to_string();
        assert_ne!(
            base.load_key(),
            resolve_effective_request(&changed, None)
                .unwrap()
                .load_key()
        );
        let other_with_default_language =
            resolve_effective_request(&changed, Some(&json!({ "model": "other" }))).unwrap();
        assert_eq!(other_with_default_language.language, "es");
    }
}
