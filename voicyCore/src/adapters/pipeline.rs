//! Cross-stage routing for Listen (STT) and Speak (TTS) pipelines.

use crate::adapters::adapter_config::AdapterEntry;
use crate::adapters::manager::{AdapterManager, HaltAfter, ResponseEvent, SpawnMode};
use crate::stt;
use crate::tts;
use crate::tts::playback::{PlaybackService, StreamPlaybackHandle};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use voicy_protocol::{
    AdapterMode, AdapterMsg, AdapterStage, AudioFrame, CoreMsg, SampleFormat, FLAG_STREAM_CHUNK,
    FLAG_STREAM_END,
};

#[derive(Debug, Clone)]
pub struct SpeakRequest {
    pub text: String,
    pub voice: Option<String>,
    pub volume: Option<f32>,
    pub adapter: Option<String>,
    pub oneshot: bool,
    pub model: Option<String>,
    pub options: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SttWord {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SttStreamEvent {
    pub kind: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub words: Option<Vec<SttWord>>,
    #[serde(default)]
    pub at: Option<f64>,
    #[serde(default)]
    pub p: Option<f64>,
}

impl SttStreamEvent {
    pub fn commit_text(&self) -> Option<String> {
        if self.kind != "commit" {
            return None;
        }
        if let Some(text) = self.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            return Some(text.to_string());
        }
        let joined = self
            .words
            .as_ref()?
            .iter()
            .map(|w| w.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        (!joined.is_empty()).then_some(joined)
    }
}

pub fn parse_stt_stream_event(payload: &Value) -> Result<SttStreamEvent, String> {
    serde_json::from_value(payload.clone()).map_err(|e| format!("invalid STT stream event: {}", e))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StageRoute {
    Explicit(String),
    Skip,
    Primary(String),
    Builtin,
}

fn decide_stage_route(
    explicit: Option<&str>,
    stage: AdapterStage,
    skip_stages: &[AdapterStage],
    active_primary: Option<&str>,
) -> StageRoute {
    if let Some(name) = explicit {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return StageRoute::Explicit(trimmed.to_string());
        }
    }
    if skip_stages.contains(&stage) {
        return StageRoute::Skip;
    }
    if let Some(id) = active_primary {
        return StageRoute::Primary(id.to_string());
    }
    StageRoute::Builtin
}

fn effective_mode(entry: &AdapterEntry) -> AdapterMode {
    entry.mode.unwrap_or(AdapterMode::Extend)
}

fn timeout_for_entry(entry: &AdapterEntry) -> Duration {
    Duration::from_secs(entry.request_timeout_secs.max(1))
}

struct ActiveTtsGuard {
    active: Arc<Mutex<Vec<(u64, String, u64)>>>,
    job_id: u64,
    id: String,
    req_id: u64,
}

impl ActiveTtsGuard {
    fn new(
        active: Arc<Mutex<Vec<(u64, String, u64)>>>,
        job_id: u64,
        id: String,
        req_id: u64,
    ) -> Self {
        active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((job_id, id.clone(), req_id));
        Self {
            active,
            job_id,
            id,
            req_id,
        }
    }
}

impl Drop for ActiveTtsGuard {
    fn drop(&mut self) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        active.retain(|(job_id, id, req_id)| {
            !(*job_id == self.job_id && id == &self.id && *req_id == self.req_id)
        });
    }
}

fn select_active_tts_request(
    active: &[(u64, String, u64)],
    active_job_id: u64,
) -> Option<(String, u64)> {
    if active_job_id == 0 {
        return None;
    }
    active
        .iter()
        .find(|(job_id, _, _)| *job_id == active_job_id)
        .map(|(_, id, req_id)| (id.clone(), *req_id))
}

struct ActiveSttGuard {
    active: Arc<Mutex<Option<(String, u64)>>>,
    id: String,
    req_id: u64,
}

impl ActiveSttGuard {
    fn new(active: Arc<Mutex<Option<(String, u64)>>>, id: String, req_id: u64) -> Self {
        *active.lock().unwrap_or_else(|e| e.into_inner()) = Some((id.clone(), req_id));
        Self { active, id, req_id }
    }
}

impl Drop for ActiveSttGuard {
    fn drop(&mut self) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let matches = active
            .as_ref()
            .map(|(id, req_id)| id == &self.id && *req_id == self.req_id)
            .unwrap_or(false);
        if matches {
            *active = None;
        }
    }
}

/// Cloneable write side of an active streaming STT request.
#[derive(Clone)]
pub struct SttStreamSender {
    manager: AdapterManager,
    adapter_id: String,
    req_id: u64,
}

impl SttStreamSender {
    fn audio_frame(samples: &[f32]) -> AudioFrame {
        AudioFrame {
            sample_rate: 16_000,
            channels: 1,
            format: SampleFormat::F32LE,
            samples: encode_f32_le(samples),
        }
    }

    pub fn adapter_id(&self) -> &str {
        &self.adapter_id
    }

    pub fn req_id(&self) -> u64 {
        self.req_id
    }

    pub fn send_chunk(&self, samples: &[f32]) -> Result<(), String> {
        self.manager
            .send_stream_audio_frame(
                &self.adapter_id,
                self.req_id,
                Self::audio_frame(samples),
                None,
                FLAG_STREAM_CHUNK,
            )
            .map_err(|e| format!("failed to send STT stream chunk: {}", e))
    }

    pub fn finish(&self) -> Result<(), String> {
        self.manager
            .send_stream_audio_frame(
                &self.adapter_id,
                self.req_id,
                Self::audio_frame(&[]),
                None,
                FLAG_STREAM_END,
            )
            .map_err(|e| format!("failed to finish STT stream: {}", e))
    }

    pub fn cancel(&self) -> Result<(), String> {
        let result = self
            .manager
            .cancel_request(&self.adapter_id, self.req_id)
            .map_err(|e| format!("failed to cancel STT stream: {}", e));
        self.manager.remove_pending(&self.adapter_id, self.req_id);
        result
    }
}

/// Handle for one active full-duplex streaming STT session.
pub struct SttStreamHandle {
    pub adapter_id: String,
    pub req_id: u64,
    pub rx: Receiver<ResponseEvent>,
    sender: SttStreamSender,
    _active: ActiveSttGuard,
}

impl SttStreamHandle {
    pub fn sender(&self) -> SttStreamSender {
        self.sender.clone()
    }

    pub fn send_chunk(&self, samples: &[f32]) -> Result<(), String> {
        self.sender.send_chunk(samples)
    }

    pub fn finish(&self) -> Result<(), String> {
        self.sender.finish()
    }

    pub fn cancel(&self) -> Result<(), String> {
        self.sender.cancel()
    }
}

/// Encodes mono f32 samples as little-endian 32-bit PCM bytes.
pub fn encode_f32_le(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

/// Decodes F32LE or I16LE PCM bytes and downmixes multi-channel audio to mono.
pub fn decode_pcm_mono(
    bytes: &[u8],
    channels: u16,
    format: SampleFormat,
) -> Result<Vec<f32>, String> {
    if channels == 0 {
        return Err("Audio channels must be non-zero".to_string());
    }
    let channels = channels as usize;
    let sample_bytes = match format {
        SampleFormat::F32LE => 4usize,
        SampleFormat::I16LE => 2usize,
    };
    let frame_bytes = sample_bytes * channels;
    if bytes.len() % frame_bytes != 0 {
        return Err(format!(
            "Audio payload length {} is not a multiple of {} bytes per frame",
            bytes.len(),
            frame_bytes
        ));
    }

    let frame_count = bytes.len() / frame_bytes;
    let mut out = Vec::with_capacity(frame_count);
    for frame in bytes.chunks_exact(frame_bytes) {
        let mut sum = 0.0f64;
        for ch in 0..channels {
            let offset = ch * sample_bytes;
            let value = match format {
                SampleFormat::F32LE => f32::from_le_bytes([
                    frame[offset],
                    frame[offset + 1],
                    frame[offset + 2],
                    frame[offset + 3],
                ]) as f64,
                SampleFormat::I16LE => {
                    let raw = i16::from_le_bytes([frame[offset], frame[offset + 1]]);
                    (raw as f64) / 32768.0
                }
            };
            sum += value;
        }
        out.push((sum / channels as f64) as f32);
    }
    Ok(out)
}

fn build_speak_meta(
    voice: Option<&str>,
    volume: Option<f32>,
    model: Option<&str>,
    options: Option<&Value>,
) -> Option<Value> {
    let mut map = serde_json::Map::new();
    if let Some(voice) = voice {
        let trimmed = voice.trim();
        if !trimmed.is_empty() {
            map.insert("voice".to_string(), Value::String(trimmed.to_string()));
        }
    }
    if let Some(volume) = volume {
        map.insert(
            "volume".to_string(),
            serde_json::Number::from_f64(volume as f64)
                .map(Value::Number)
                .unwrap_or(Value::Null),
        );
    }
    if let Some(model) = model {
        let trimmed = model.trim();
        if !trimmed.is_empty() {
            map.insert("model".to_string(), Value::String(trimmed.to_string()));
        }
    }
    if let Some(options) = options {
        if !options.is_null() {
            map.insert("options".to_string(), options.clone());
        }
    }
    if map.is_empty() {
        None
    } else {
        Some(Value::Object(map))
    }
}

fn request_text_adapter(
    manager: &AdapterManager,
    id: &str,
    text: &str,
    meta: Option<Value>,
    timeout: Duration,
) -> Result<String, String> {
    let (req_id, rx) = manager
        .request_text_stream(id, text, meta)
        .map_err(|e| e.to_string())?;
    collect_text_stream(manager, id, req_id, &rx, timeout)
}

fn collect_text_stream(
    manager: &AdapterManager,
    id: &str,
    req_id: u64,
    rx: &Receiver<ResponseEvent>,
    timeout: Duration,
) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    let mut out = String::new();
    loop {
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(remaining) if !remaining.is_zero() => remaining,
            _ => {
                let _ = manager.cancel_request(id, req_id);
                manager.remove_pending(id, req_id);
                return Err(format!("Request {} to adapter '{}' timed out", req_id, id));
            }
        };
        match rx.recv_timeout(remaining) {
            Ok(ResponseEvent::Chunk(AdapterMsg::ResponseText { text, .. })) => {
                out.push_str(&text);
            }
            Ok(ResponseEvent::Done(AdapterMsg::ResponseText { text, .. })) => {
                out.push_str(&text);
                return Ok(out);
            }
            Ok(ResponseEvent::Done(AdapterMsg::ResponseJson { payload, .. })) => {
                if let Some(text) = payload.as_str() {
                    return Ok(text.to_string());
                }
                if let Some(text) = payload.get("text").and_then(|v| v.as_str()) {
                    return Ok(text.to_string());
                }
                return Err(format!("Unexpected JSON response from adapter '{}'", id));
            }
            Ok(ResponseEvent::Err(e)) => return Err(e),
            Ok(ResponseEvent::Done(other)) => {
                return Err(format!(
                    "Unexpected response from adapter '{}': {:?}",
                    id, other
                ));
            }
            Ok(ResponseEvent::Chunk(other)) => {
                return Err(format!(
                    "Unexpected stream chunk from adapter '{}': {:?}",
                    id, other
                ));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = manager.cancel_request(id, req_id);
                manager.remove_pending(id, req_id);
                return Err(format!("Request {} to adapter '{}' timed out", req_id, id));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(format!("Adapter '{}' disconnected", id));
            }
        }
    }
}

fn request_audio_adapter(
    manager: &AdapterManager,
    id: &str,
    samples: &[f32],
    sample_rate: u32,
    meta: Option<Value>,
    timeout: Duration,
) -> Result<(Vec<f32>, Option<Value>), String> {
    let frame = AudioFrame {
        sample_rate,
        channels: 1,
        format: SampleFormat::F32LE,
        samples: encode_f32_le(samples),
    };
    let (req_id, rx) = manager
        .request_audio_stream(id, frame, meta)
        .map_err(|e| e.to_string())?;
    collect_audio_stream(manager, id, req_id, &rx, timeout)
}

fn collect_audio_stream(
    manager: &AdapterManager,
    id: &str,
    req_id: u64,
    rx: &Receiver<ResponseEvent>,
    timeout: Duration,
) -> Result<(Vec<f32>, Option<Value>), String> {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut response_meta = None;
    loop {
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(remaining) if !remaining.is_zero() => remaining,
            _ => {
                let _ = manager.cancel_request(id, req_id);
                manager.remove_pending(id, req_id);
                return Err(format!("Request {} to adapter '{}' timed out", req_id, id));
            }
        };
        match rx.recv_timeout(remaining) {
            Ok(ResponseEvent::Chunk(AdapterMsg::ResponseAudio { audio, meta, .. })) => {
                if meta.is_some() {
                    response_meta = meta;
                }
                let samples = decode_pcm_mono(&audio.samples, audio.channels, audio.format)?;
                out.extend(samples);
            }
            Ok(ResponseEvent::Done(AdapterMsg::ResponseAudio { audio, meta, .. })) => {
                if meta.is_some() {
                    response_meta = meta;
                }
                let samples = decode_pcm_mono(&audio.samples, audio.channels, audio.format)?;
                out.extend(samples);
                return Ok((out, response_meta));
            }
            Ok(ResponseEvent::Err(e)) => return Err(e),
            Ok(ResponseEvent::Done(other)) => {
                return Err(format!(
                    "Unexpected response from adapter '{}': {:?}",
                    id, other
                ));
            }
            Ok(ResponseEvent::Chunk(other)) => {
                return Err(format!(
                    "Unexpected stream chunk from adapter '{}': {:?}",
                    id, other
                ));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = manager.cancel_request(id, req_id);
                manager.remove_pending(id, req_id);
                return Err(format!("Request {} to adapter '{}' timed out", req_id, id));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(format!("Adapter '{}' disconnected", id));
            }
        }
    }
}

fn request_json_adapter(
    manager: &AdapterManager,
    id: &str,
    payload: Value,
    timeout: Duration,
) -> Result<Value, String> {
    match manager.request_id(id, CoreMsg::RequestJson { req_id: 0, payload }, timeout)? {
        AdapterMsg::ResponseJson { payload, .. } => Ok(payload),
        other => Err(format!(
            "Unexpected response from adapter '{}': {:?}",
            id, other
        )),
    }
}

/// Cloneable cross-stage router around the adapter manager and shared playback service.
#[derive(Clone)]
pub struct PipelineRouter {
    manager: AdapterManager,
    playback: PlaybackService,
    active_stt: Arc<Mutex<Option<(String, u64)>>>,
    active_tts: Arc<Mutex<Vec<(u64, String, u64)>>>,
}

impl PipelineRouter {
    pub fn new(manager: AdapterManager, playback: PlaybackService) -> Self {
        Self {
            manager,
            playback,
            active_stt: Arc::new(Mutex::new(None)),
            active_tts: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn stage_primary(
        &self,
        stage: AdapterStage,
        skip_stages: &[AdapterStage],
    ) -> Option<(String, AdapterEntry)> {
        let active = self.manager.active_entry_for_stage(stage);
        let active_id = active.as_ref().map(|(id, _)| id.as_str());
        match decide_stage_route(None, stage, skip_stages, active_id) {
            StageRoute::Primary(id) => active.filter(|(adapter_id, _)| adapter_id == &id),
            StageRoute::Explicit(id) => self.manager.entry_by_name(&id).map(|entry| (id, entry)),
            StageRoute::Skip | StageRoute::Builtin => None,
        }
    }

    pub fn skip_stages_for_stage(&self, stage: AdapterStage) -> Vec<AdapterStage> {
        self.manager
            .active_entry_for_stage(stage)
            .map(|(_, entry)| entry.skip_stages)
            .unwrap_or_default()
    }

    pub fn preprocess_audio(
        &self,
        samples: &[f32],
        cfg: &stt::preprocess::SilenceTrimConfig,
        skip_stages: &[AdapterStage],
    ) -> Vec<f32> {
        let builtin = stt::preprocess::process_audio(samples, cfg);
        let Some((id, entry)) = self.stage_primary(AdapterStage::AudioPreprocess, skip_stages)
        else {
            return builtin;
        };
        let mode = effective_mode(&entry);
        let input = match mode {
            AdapterMode::Extend => builtin.as_slice(),
            AdapterMode::Override => samples,
        };
        let meta = Some(serde_json::json!({
            "stage": "AudioPreprocess",
            "mode": mode,
        }));
        match request_audio_adapter(
            &self.manager,
            &id,
            input,
            16_000,
            meta,
            timeout_for_entry(&entry),
        ) {
            Ok((processed, _)) => processed,
            Err(e) => {
                println!(
                    "[voicy] [pipeline] AudioPreprocess adapter '{}' failed: {}; falling back to built-in",
                    id, e
                );
                builtin
            }
        }
    }

    pub fn transcribe(
        &self,
        samples: &[f32],
        task_id: u64,
        canceled_task_id: &AtomicU64,
    ) -> Option<Result<String, String>> {
        let (id, entry) = self.manager.active_entry_for_stage(AdapterStage::STT)?;
        let frame = AudioFrame {
            sample_rate: 16_000,
            channels: 1,
            format: SampleFormat::F32LE,
            samples: encode_f32_le(samples),
        };
        let (req_id, rx) = match self.manager.request_audio_stream(
            &id,
            frame,
            Some(serde_json::json!({ "stage": "STT" })),
        ) {
            Ok(pair) => pair,
            Err(e) => {
                return Some(Err(format!(
                    "Failed to send audio to STT adapter '{}': {}",
                    id, e
                )));
            }
        };
        let _guard = ActiveSttGuard::new(Arc::clone(&self.active_stt), id.clone(), req_id);
        let timeout = timeout_for_entry(&entry);
        let deadline = Instant::now() + timeout;
        let mut out = String::new();

        loop {
            if task_id <= canceled_task_id.load(Ordering::SeqCst) {
                let _ = self.manager.cancel_request(&id, req_id);
                self.manager.remove_pending(&id, req_id);
                return Some(Err("transcription canceled".to_string()));
            }
            let now = Instant::now();
            if now >= deadline {
                let _ = self.manager.cancel_request(&id, req_id);
                self.manager.remove_pending(&id, req_id);
                return Some(Err(format!(
                    "STT adapter '{}' timed out for request {}",
                    id, req_id
                )));
            }
            let wait = (deadline - now).min(Duration::from_millis(25));
            match rx.recv_timeout(wait) {
                Ok(ResponseEvent::Chunk(AdapterMsg::ResponseText { text, .. })) => {
                    out.push_str(&text);
                }
                Ok(ResponseEvent::Done(AdapterMsg::ResponseText { text, .. })) => {
                    out.push_str(&text);
                    return Some(Ok(out));
                }
                Ok(ResponseEvent::Done(AdapterMsg::ResponseJson { payload, .. })) => {
                    let text = payload.as_str().map(str::to_string).or_else(|| {
                        payload
                            .get("text")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                    });
                    return Some(text.ok_or_else(|| {
                        format!("Unexpected JSON response from STT adapter '{}'", id)
                    }));
                }
                Ok(ResponseEvent::Err(e)) => return Some(Err(e)),
                Ok(ResponseEvent::Done(other)) => {
                    return Some(Err(format!(
                        "Unexpected response from STT adapter '{}': {:?}",
                        id, other
                    )));
                }
                Ok(ResponseEvent::Chunk(other)) => {
                    return Some(Err(format!(
                        "Unexpected stream chunk from STT adapter '{}': {:?}",
                        id, other
                    )));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Some(Err(format!("STT adapter '{}' disconnected", id)));
                }
            }
        }
    }

    pub fn stt_supports_streaming(&self) -> bool {
        self.manager
            .has_capability_for_stage(AdapterStage::STT, "streaming_stt")
    }

    pub fn stt_supports_lang_control(&self) -> bool {
        self.manager
            .has_capability_for_stage(AdapterStage::STT, "lang_control")
    }

    pub fn open_stt_stream(&self, meta: Option<Value>) -> Result<SttStreamHandle, String> {
        let (adapter_id, _entry) = self
            .manager
            .active_entry_for_stage(AdapterStage::STT)
            .ok_or_else(|| "No active primary STT adapter available".to_string())?;
        let (req_id, rx) = self
            .manager
            .open_audio_stream(&adapter_id, meta)
            .map_err(|e| format!("Failed to open STT stream on adapter '{}': {}", adapter_id, e))?;
        let sender = SttStreamSender {
            manager: self.manager.clone(),
            adapter_id: adapter_id.clone(),
            req_id,
        };
        let active = ActiveSttGuard::new(
            Arc::clone(&self.active_stt),
            adapter_id.clone(),
            req_id,
        );
        Ok(SttStreamHandle {
            adapter_id,
            req_id,
            rx,
            sender,
            _active: active,
        })
    }

    pub fn stt_control(&self, payload: Value) -> Result<Value, String> {
        if !self.stt_supports_lang_control() {
            return Err(
                "Active STT adapter does not support language pack control (missing 'lang_control' capability)"
                    .to_string(),
            );
        }
        let (id, entry) = self
            .manager
            .active_entry_for_stage(AdapterStage::STT)
            .ok_or_else(|| "No active primary STT adapter available".to_string())?;
        self.manager
            .send_request_to_id(&id, payload, timeout_for_entry(&entry))
            .map_err(|e| format!("STT language control failed: {}", e))
    }

    pub fn postprocess_text(
        &self,
        text: &str,
        is_btw: bool,
        is_first: bool,
        skip_stages: &[AdapterStage],
    ) -> Option<String> {
        if is_btw || !is_first {
            return None;
        }
        let (id, entry) = self.stage_primary(AdapterStage::TextPostprocess, skip_stages)?;
        let builtin = stt::postprocess::post_process(text);
        let mode = effective_mode(&entry);
        let input = match mode {
            AdapterMode::Extend => builtin.clone(),
            AdapterMode::Override => text.to_string(),
        };
        let meta = Some(serde_json::json!({
            "stage": "TextPostprocess",
            "mode": mode,
        }));
        match request_text_adapter(&self.manager, &id, &input, meta, timeout_for_entry(&entry)) {
            Ok(result) => Some(result),
            Err(e) => {
                println!(
                    "[voicy] [pipeline] TextPostprocess adapter '{}' failed: {}; falling back to built-in",
                    id, e
                );
                Some(builtin)
            }
        }
    }

    pub fn dispatch_text(&self, text: &str, is_dictate: bool, is_btw: bool, target: Option<&str>) {
        let Some((id, entry)) = self.stage_primary(AdapterStage::Dispatch, &[]) else {
            return;
        };
        let payload = serde_json::json!({
            "text": text,
            "is_dictate": is_dictate,
            "is_btw": is_btw,
            "target": target,
        });
        let manager = self.manager.clone();
        let timeout = timeout_for_entry(&entry);
        let dispatch_id = id.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("dispatch-adapter".to_string())
            .spawn(move || {
                if let Err(e) = request_json_adapter(&manager, &dispatch_id, payload, timeout) {
                    println!(
                        "[voicy] [pipeline] Dispatch adapter '{}' failed: {}",
                        dispatch_id, e
                    );
                }
            })
        {
            println!(
                "[voicy] [pipeline] Failed to spawn Dispatch adapter '{}' thread: {}",
                id, e
            );
        }
    }

    pub fn preprocess_text_for_adapter(&self, text: &str, skip_stages: &[AdapterStage]) -> String {
        let builtin = tts::preprocess::strip_markdown(text);
        let Some((id, entry)) = self.stage_primary(AdapterStage::TextPreprocess, skip_stages)
        else {
            return builtin;
        };
        let mode = effective_mode(&entry);
        let input = match mode {
            AdapterMode::Extend => builtin.clone(),
            AdapterMode::Override => text.to_string(),
        };
        let meta = Some(serde_json::json!({
            "stage": "TextPreprocess",
            "mode": mode,
        }));
        match request_text_adapter(&self.manager, &id, &input, meta, timeout_for_entry(&entry)) {
            Ok(result) => result,
            Err(e) => {
                println!(
                    "[voicy] [pipeline] TextPreprocess adapter '{}' failed: {}; falling back to built-in",
                    id, e
                );
                builtin
            }
        }
    }

    pub fn speak(&self, req: SpeakRequest) -> Result<(), String> {
        let SpeakRequest {
            text,
            voice,
            volume,
            adapter,
            oneshot,
            model,
            options,
        } = req;

        let active_tts = self.manager.active_entry_for_stage(AdapterStage::TTS);
        let route = decide_stage_route(
            adapter.as_deref(),
            AdapterStage::TTS,
            &[],
            active_tts.as_ref().map(|(id, _)| id.as_str()),
        );
        let (adapter_name, skip_stages) = match route {
            StageRoute::Explicit(name) => {
                let skip_stages = self
                    .manager
                    .entry_by_name(&name)
                    .map(|entry| entry.skip_stages)
                    .unwrap_or_default();
                (name, skip_stages)
            }
            StageRoute::Primary(id) => {
                let skip_stages = active_tts
                    .as_ref()
                    .filter(|(adapter_id, _)| adapter_id == &id)
                    .map(|(_, entry)| entry.skip_stages.clone())
                    .unwrap_or_default();
                (id, skip_stages)
            }
            StageRoute::Skip | StageRoute::Builtin => {
                return Err(
                    "No active TTS adapter available. Configure a primary TTS adapter in adapters.toml or pass --adapter <name>."
                        .to_string(),
                );
            }
        };

        let processed_text = self.preprocess_text_for_adapter(&text, &skip_stages);
        let meta = build_speak_meta(voice.as_deref(), volume, model.as_deref(), options.as_ref());
        let msg = CoreMsg::RequestText {
            req_id: 0,
            text: processed_text,
            meta,
        };

        let (req_id, halt_instance, rx) = if oneshot {
            let (req_id, instance_id, rx) = self
                .manager
                .request_oneshot_stream(&adapter_name, msg, HaltAfter::AfterPlayback)
                .map_err(|e| {
                    format!(
                        "Failed to start one-shot TTS adapter '{}': {}",
                        adapter_name, e
                    )
                })?;
            (req_id, Some((adapter_name.clone(), instance_id)), rx)
        } else {
            self.manager
                .ensure_running(&adapter_name, SpawnMode::Auxiliary)
                .map_err(|e| format!("Failed to start TTS adapter '{}': {}", adapter_name, e))?;
            let (req_id, rx) = self
                .manager
                .request_stream_id(&adapter_name, msg)
                .map_err(|e| {
                    format!(
                        "Failed to send TTS request to adapter '{}': {}",
                        adapter_name, e
                    )
                })?;
            (req_id, None, rx)
        };

        let job_id = self.playback.next_job_id();
        let active_guard = ActiveTtsGuard::new(
            Arc::clone(&self.active_tts),
            job_id,
            adapter_name.clone(),
            req_id,
        );
        let manager = self.manager.clone();
        let playback = self.playback.clone();
        let halt_for_error = halt_instance.clone();
        let spawn_res = std::thread::Builder::new()
            .name("tts-adapter-stream".to_string())
            .spawn(move || {
                run_tts_stream(
                    manager,
                    playback,
                    job_id,
                    active_guard,
                    adapter_name,
                    req_id,
                    rx,
                    volume,
                    halt_instance,
                    skip_stages,
                );
            });
        if let Err(e) = spawn_res {
            if let Some((name, instance_id)) = halt_for_error {
                let _ = self.manager.halt_adapter_instance(&name, instance_id);
            }
            return Err(format!("Failed to spawn TTS streaming thread: {}", e));
        }
        Ok(())
    }

    pub fn cancel_stt(&self) {
        let active = self
            .active_stt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some((id, req_id)) = active {
            if let Err(e) = self.manager.cancel_request(&id, req_id) {
                println!(
                    "[voicy] [pipeline] Failed to cancel STT request {} on '{}': {}",
                    req_id, id, e
                );
            }
        }
    }

    pub fn cancel_tts_current(&self) {
        let active_job_id = self.playback.active_job_id();
        let selected = {
            let active = self.active_tts.lock().unwrap_or_else(|e| e.into_inner());
            select_active_tts_request(&active, active_job_id)
        };
        if let Some((id, req_id)) = selected {
            if let Err(e) = self.manager.cancel_request(&id, req_id) {
                println!(
                    "[voicy] [pipeline] Failed to cancel TTS request {} on '{}': {}",
                    req_id, id, e
                );
            }
        }
    }

    pub fn cancel_tts_all(&self) {
        let active: Vec<(u64, String, u64)> = self
            .active_tts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for (_, id, req_id) in active {
            if let Err(e) = self.manager.cancel_request(&id, req_id) {
                println!(
                    "[voicy] [pipeline] Failed to cancel TTS request {} on '{}': {}",
                    req_id, id, e
                );
            }
        }
    }
}

fn apply_audio_postprocess(
    manager: &AdapterManager,
    postprocess: &Option<(String, AdapterEntry)>,
    samples: Vec<f32>,
    sample_rate: u32,
    tts_adapter_id: &str,
) -> Vec<f32> {
    let Some((id, entry)) = postprocess else {
        return samples;
    };
    if id == tts_adapter_id {
        return samples;
    }
    let meta = Some(serde_json::json!({ "stage": "AudioPostprocess" }));
    match request_audio_adapter(
        manager,
        id,
        &samples,
        sample_rate,
        meta,
        timeout_for_entry(entry),
    ) {
        Ok((processed, _)) => processed,
        Err(e) => {
            println!(
                "[voicy] [pipeline] AudioPostprocess adapter '{}' failed: {}; passing audio through",
                id, e
            );
            samples
        }
    }
}

fn forward_tts_audio(
    manager: &AdapterManager,
    audio_postprocess: &Option<(String, AdapterEntry)>,
    handle: &StreamPlaybackHandle,
    adapter_id: &str,
    req_id: u64,
    audio: &voicy_protocol::AudioFrame,
) {
    match decode_pcm_mono(&audio.samples, audio.channels, audio.format) {
        Ok(samples) => {
            if samples.is_empty() {
                return;
            }
            let samples = apply_audio_postprocess(
                manager,
                audio_postprocess,
                samples,
                audio.sample_rate,
                adapter_id,
            );
            handle.push_chunk(samples, audio.sample_rate);
        }
        Err(e) => {
            println!(
                "[voicy] [pipeline] Failed to decode TTS chunk from '{}' (req {}): {}",
                adapter_id, req_id, e
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_tts_stream(
    manager: AdapterManager,
    playback: PlaybackService,
    job_id: u64,
    _active_guard: ActiveTtsGuard,
    adapter_id: String,
    req_id: u64,
    rx: Receiver<ResponseEvent>,
    volume: Option<f32>,
    halt_instance: Option<(String, u64)>,
    skip_stages: Vec<AdapterStage>,
) {
    let (done_tx, done_rx) = mpsc::channel();
    let handle = playback.begin_stream(job_id, volume, Some(done_tx));

    let audio_postprocess = if skip_stages.contains(&AdapterStage::AudioPostprocess) {
        None
    } else {
        manager.active_entry_for_stage(AdapterStage::AudioPostprocess)
    };

    loop {
        if playback.is_cancelled(job_id) {
            let _ = manager.cancel_request(&adapter_id, req_id);
            break;
        }
        match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(ResponseEvent::Chunk(AdapterMsg::ResponseAudio { audio, .. })) => {
                forward_tts_audio(
                    &manager,
                    &audio_postprocess,
                    &handle,
                    &adapter_id,
                    req_id,
                    &audio,
                );
            }
            Ok(ResponseEvent::Done(AdapterMsg::ResponseAudio { audio, .. })) => {
                forward_tts_audio(
                    &manager,
                    &audio_postprocess,
                    &handle,
                    &adapter_id,
                    req_id,
                    &audio,
                );
                break;
            }
            Ok(ResponseEvent::Err(e)) => {
                println!(
                    "[voicy] [pipeline] TTS adapter '{}' error for request {}: {}",
                    adapter_id, req_id, e
                );
                break;
            }
            Ok(ResponseEvent::Done(other)) => {
                println!(
                    "[voicy] [pipeline] Unexpected TTS response from '{}' (req {}): {:?}",
                    adapter_id, req_id, other
                );
                break;
            }
            Ok(ResponseEvent::Chunk(other)) => {
                println!(
                    "[voicy] [pipeline] Unexpected TTS stream chunk from '{}' (req {}): {:?}",
                    adapter_id, req_id, other
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    handle.finish();
    drop(handle);
    let _ = done_rx.recv();

    if let Some((name, instance_id)) = halt_instance {
        if let Err(e) = manager.halt_adapter_instance(&name, instance_id) {
            println!(
                "[voicy] [pipeline] Failed to halt one-shot TTS adapter '{}' (instance {}): {}",
                name, instance_id, e
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f32le_roundtrip() {
        let samples = vec![-1.0f32, -0.25, 0.0, 0.5, 1.0];
        let bytes = encode_f32_le(&samples);
        assert_eq!(bytes.len(), samples.len() * 4);
        let decoded = decode_pcm_mono(&bytes, 1, SampleFormat::F32LE).unwrap();
        assert_eq!(decoded, samples);
    }

    #[test]
    fn decode_i16le_samples() {
        let mut bytes = Vec::new();
        for sample in [i16::MIN, -16384, 0, 16384, i16::MAX] {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let decoded = decode_pcm_mono(&bytes, 1, SampleFormat::I16LE).unwrap();
        assert_eq!(decoded.len(), 5);
        assert!((decoded[0] + 1.0).abs() < 1e-4);
        assert!((decoded[1] + 0.5).abs() < 1e-4);
        assert_eq!(decoded[2], 0.0);
        assert!((decoded[3] - 0.5).abs() < 1e-4);
        assert!((decoded[4] - (32767.0 / 32768.0)).abs() < 1e-4);
    }

    #[test]
    fn decode_stereo_downmixes_to_mono() {
        let mut bytes = Vec::new();
        for sample in [0.5f32, -0.5, 1.0, 0.0] {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let decoded = decode_pcm_mono(&bytes, 2, SampleFormat::F32LE).unwrap();
        assert_eq!(decoded, vec![0.0, 0.5]);
    }

    #[test]
    fn decode_rejects_bad_length_and_zero_channels() {
        assert!(decode_pcm_mono(&[0u8; 3], 1, SampleFormat::F32LE).is_err());
        assert!(decode_pcm_mono(&[0u8; 4], 2, SampleFormat::F32LE).is_err());
        assert!(decode_pcm_mono(&[0u8; 4], 0, SampleFormat::F32LE).is_err());
        assert!(decode_pcm_mono(&[0u8; 1], 1, SampleFormat::I16LE).is_err());
        assert!(decode_pcm_mono(&[], 1, SampleFormat::F32LE)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn speak_meta_includes_only_present_fields() {
        assert_eq!(build_speak_meta(None, None, None, None), None);
        let meta = build_speak_meta(
            Some(" Alba "),
            Some(0.75),
            Some("small"),
            Some(&serde_json::json!({ "speed": 1.1 })),
        )
        .unwrap();
        assert_eq!(meta["voice"], "Alba");
        assert_eq!(meta["volume"], 0.75);
        assert_eq!(meta["model"], "small");
        assert_eq!(meta["options"]["speed"], 1.1);

        let partial = build_speak_meta(Some("  "), None, Some(""), None);
        assert_eq!(partial, None);
    }

    #[test]
    fn stage_route_precedence_is_explicit_skip_primary_builtin() {
        assert_eq!(
            decide_stage_route(
                Some(" custom "),
                AdapterStage::TextPreprocess,
                &[AdapterStage::TextPreprocess],
                Some("primary-adapter"),
            ),
            StageRoute::Explicit("custom".to_string())
        );
        assert_eq!(
            decide_stage_route(
                None,
                AdapterStage::TextPreprocess,
                &[AdapterStage::TextPreprocess],
                Some("primary-adapter"),
            ),
            StageRoute::Skip
        );
        assert_eq!(
            decide_stage_route(
                None,
                AdapterStage::TextPreprocess,
                &[AdapterStage::AudioPreprocess],
                Some("primary-adapter"),
            ),
            StageRoute::Primary("primary-adapter".to_string())
        );
        assert_eq!(
            decide_stage_route(None, AdapterStage::TextPreprocess, &[], None),
            StageRoute::Builtin
        );
    }

    #[test]
    fn active_tts_guard_clears_only_its_request() {
        let active = Arc::new(Mutex::new(vec![(7, "a".to_string(), 2)]));
        {
            let _guard = ActiveTtsGuard::new(Arc::clone(&active), 3, "a".to_string(), 1);
            assert_eq!(active.lock().unwrap().len(), 2);
        }
        assert_eq!(*active.lock().unwrap(), vec![(7, "a".to_string(), 2)]);
    }

    #[test]
    fn cancel_tts_current_selects_matching_job_id() {
        let active = vec![
            (5, "first".to_string(), 10),
            (7, "second".to_string(), 20),
            (9, "third".to_string(), 30),
        ];
        assert_eq!(
            select_active_tts_request(&active, 5),
            Some(("first".to_string(), 10))
        );
        assert_eq!(
            select_active_tts_request(&active, 7),
            Some(("second".to_string(), 20))
        );
        assert_eq!(
            select_active_tts_request(&active, 9),
            Some(("third".to_string(), 30))
        );
        assert_eq!(select_active_tts_request(&active, 8), None);
        assert_eq!(select_active_tts_request(&active, 0), None);
    }

    #[test]
    fn parses_stt_stream_event_and_commit_text() {
        let event = parse_stt_stream_event(&serde_json::json!({
            "kind": "commit",
            "text": " hello",
            "words": [{"text": "hello", "start": 0.1, "end": 0.4}]
        }))
        .unwrap();
        assert_eq!(event.kind, "commit");
        assert_eq!(event.commit_text().as_deref(), Some("hello"));
        let fallback = parse_stt_stream_event(&serde_json::json!({
            "kind": "commit",
            "words": [{"text": "hi", "start": 0.0, "end": 0.1}, {"text": "there", "start": 0.2, "end": 0.4}]
        }))
        .unwrap();
        assert_eq!(fallback.commit_text().as_deref(), Some("hi there"));
        let eou = parse_stt_stream_event(&serde_json::json!({"kind": "eou", "at": 1.2, "p": 0.9})).unwrap();
        assert_eq!(eou.at, Some(1.2));
        assert!(eou.commit_text().is_none());
    }
}
