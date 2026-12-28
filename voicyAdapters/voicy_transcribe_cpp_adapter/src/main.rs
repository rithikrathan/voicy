use std::env;
use std::fs;
use std::io::{self, BufReader};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState, CoreMsg, SampleFormat,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AdapterConfig {
    #[serde(default = "default_model_path")]
    model_path: String,
    language: Option<String>,
    threads: Option<u32>,
    #[serde(default = "default_backend")]
    backend: String,
    #[serde(default)]
    preload: bool,
}

fn default_model_path() -> String {
    "models/ggml-model.bin".to_string()
}

fn default_backend() -> String {
    "auto".to_string()
}

enum WorkerCommand {
    Init {
        config: serde_json::Value,
    },
    Suspend,
    Halt,
    Cancel {
        req_id: u64,
    },
}

struct WorkerState {
    config: AdapterConfig,
    #[cfg(feature = "native")]
    model: Option<transcribe_cpp::Model>,
    #[cfg(not(feature = "native"))]
    model: Option<()>,
    cancelled_reqs: Arc<Mutex<Vec<u64>>>,
}

impl WorkerState {
    fn new() -> Self {
        Self {
            config: AdapterConfig {
                model_path: default_model_path(),
                language: None,
                threads: None,
                backend: default_backend(),
                preload: false,
            },
            model: None,
            cancelled_reqs: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn drop_model(&mut self) {
        self.model = None;
    }

    #[cfg(feature = "native")]
    fn ensure_model(&mut self) -> Result<&transcribe_cpp::Model, String> {
        if self.model.is_none() {
            let path = Path::new(&self.config.model_path);
            if !path.exists() {
                return Err(format!("Model file not found at: {}", self.config.model_path));
            }
            let model = transcribe_cpp::Model::load(path)
                .map_err(|e| format!("Failed to load transcribe-cpp model: {:?}", e))?;
            self.model = Some(model);
        }
        Ok(self.model.as_ref().unwrap())
    }

    #[cfg(not(feature = "native"))]
    fn ensure_model(&mut self) -> Result<&(), String> {
        Err("Adapter compiled without --features native. Rebuild with --features native to enable transcribe-cpp STT support.".to_string())
    }
}

fn convert_audio_to_f32_mono(
    audio: &[u8],
    channels: u16,
    format: SampleFormat,
) -> Result<Vec<f32>, String> {
    if channels == 0 {
        return Err("Invalid channel count: 0".to_string());
    }

    match format {
        SampleFormat::F32LE => {
            if audio.len() % 4 != 0 {
                return Err("Audio buffer length not a multiple of 4 for F32LE".to_string());
            }
            let total_samples = audio.len() / 4;
            let mut samples = vec![0.0f32; total_samples];
            for (i, chunk) in audio.chunks_exact(4).enumerate() {
                samples[i] = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            }
            downmix_and_mono(samples, channels)
        }
        SampleFormat::I16LE => {
            if audio.len() % 2 != 0 {
                return Err("Audio buffer length not a multiple of 2 for I16LE".to_string());
            }
            let total_samples = audio.len() / 2;
            let mut samples = vec![0.0f32; total_samples];
            for (i, chunk) in audio.chunks_exact(2).enumerate() {
                let val = i16::from_le_bytes([chunk[0], chunk[1]]);
                samples[i] = val as f32 / 32768.0f32;
            }
            downmix_and_mono(samples, channels)
        }
        _ => Err(format!("Unsupported sample format: {:?}", format)),
    }
}

fn downmix_and_mono(samples: Vec<f32>, channels: u16) -> Result<Vec<f32>, String> {
    if channels == 1 {
        return Ok(samples);
    }
    let ch = channels as usize;
    if samples.len() % ch != 0 {
        return Err("Sample count not divisible by channel count".to_string());
    }
    let frames = samples.len() / ch;
    let mut mono = Vec::with_capacity(frames);
    for i in 0..frames {
        let mut sum = 0.0f32;
        for c in 0..ch {
            sum += samples[i * ch + c];
        }
        mono.push(sum / ch as f32);
    }
    Ok(mono)
}

fn main() -> io::Result<()> {
    let adapter_id = env::var("VOICY_ADAPTER_ID")
        .unwrap_or_else(|_| "voicy_transcribe_cpp_adapter".to_string());
    let stage = AdapterStage::STT;

    let socket_path_str = env::var("XDG_RUNTIME_DIR")
        .map(|dir| format!("{}/voicyAdapter.sock", dir))
        .unwrap_or_else(|_| "/tmp/voicyAdapter.sock".to_string());
    let socket_path_str = if socket_path_str.trim().is_empty() {
        "/tmp/voicyAdapter.sock".to_string()
    } else {
        socket_path_str
    };

    let socket_path = Path::new(&socket_path_str);
    if socket_path.exists() {
        let _ = fs::remove_file(socket_path);
    }

    if let Some(parent) = socket_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let listener = UnixListener::bind(socket_path)?;

    // Channel to worker thread
    let (_tx, rx): (Sender<WorkerCommand>, Receiver<WorkerCommand>) = mpsc::channel();

    // Spawn worker thread
    let _worker_handle = thread::spawn(move || {
        let mut state = WorkerState::new();

        while let Ok(cmd) = rx.recv() {
            match cmd {
                WorkerCommand::Init { config } => {
                    if let Some(settings) = config.get("settings") {
                        if let Ok(cfg) = serde_json::from_value::<AdapterConfig>(settings.clone()) {
                            state.config = cfg;
                        }
                    }
                    if state.config.preload {
                        let _ = state.ensure_model();
                    }
                }
                WorkerCommand::Suspend => {
                    state.drop_model();
                }
                WorkerCommand::Halt => {
                    state.drop_model();
                    break;
                }
                WorkerCommand::Cancel { req_id } => {
                    if let Ok(mut list) = state.cancelled_reqs.lock() {
                        list.push(req_id);
                    }
                }
            }
        }
    });

    println!("Adapter listening on {}", socket_path_str);
    
    if let Ok((stream, _)) = listener.accept() {
        let stream_clone = stream.try_clone()?;
        let mut writer = stream_clone;
        let mut reader = BufReader::new(stream);

        // Send Hello
        send_adapter_msg(&mut writer, &AdapterMsg::Hello {
            id: adapter_id.clone(),
            stage,
        })?;
        send_adapter_msg(&mut writer, &AdapterMsg::StateChanged {
            state: AdapterState::IDLE,
        })?;

        let mut current_state = AdapterState::IDLE;
        let mut worker_state = WorkerState::new();

        while let Ok(Some(msg)) = recv_core_msg(&mut reader) {
            match msg {
                CoreMsg::Ping => {
                    send_adapter_msg(&mut writer, &AdapterMsg::Pong {
                        name: adapter_id.clone(),
                    })?;
                }
                CoreMsg::Init { config } => {
                    if let Some(settings) = config.get("settings") {
                        if let Ok(cfg) = serde_json::from_value::<AdapterConfig>(settings.clone()) {
                            worker_state.config = cfg;
                        }
                    }
                    if worker_state.config.preload {
                        let _ = worker_state.ensure_model();
                    }
                }
                CoreMsg::Suspend => {
                    if current_state != AdapterState::SUSPEND {
                        current_state = AdapterState::SUSPEND;
                        send_adapter_msg(&mut writer, &AdapterMsg::StateChanged {
                            state: current_state,
                        })?;
                    }
                    worker_state.drop_model();
                    send_adapter_msg(&mut writer, &AdapterMsg::StateChanged {
                        state: AdapterState::IDLE,
                    })?;
                    current_state = AdapterState::IDLE;
                }
                CoreMsg::Resume => {
                    if worker_state.config.preload {
                        let _ = worker_state.ensure_model();
                    }
                    send_adapter_msg(&mut writer, &AdapterMsg::StateChanged {
                        state: AdapterState::IDLE,
                    })?;
                    current_state = AdapterState::IDLE;
                }
                CoreMsg::Halt => {
                    worker_state.drop_model();
                    send_adapter_msg(&mut writer, &AdapterMsg::StateChanged {
                        state: AdapterState::HALT,
                    })?;
                    break;
                }
                CoreMsg::Cancel { req_id } => {
                    if let Ok(mut list) = worker_state.cancelled_reqs.lock() {
                        list.push(req_id);
                    }
                    send_adapter_msg(&mut writer, &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 499,
                        message: "Cancelled".to_string(),
                    })?;
                    send_adapter_msg(&mut writer, &AdapterMsg::StateChanged {
                        state: AdapterState::IDLE,
                    })?;
                    current_state = AdapterState::IDLE;
                }
                CoreMsg::RequestAudio {
                    req_id,
                    audio,
                    meta,
                } => {
                    // Transition to BUSY
                    current_state = AdapterState::BUSY;
                    send_adapter_msg(&mut writer, &AdapterMsg::StateChanged {
                        state: current_state,
                    })?;

                    // Check cancellation before start
                    let cancelled = {
                        if let Ok(list) = worker_state.cancelled_reqs.lock() {
                            list.contains(&req_id)
                        } else {
                            false
                        }
                    };

                    if cancelled {
                        send_adapter_msg(&mut writer, &AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: 499,
                            message: "Cancelled".to_string(),
                        })?;
                        send_adapter_msg(&mut writer, &AdapterMsg::StateChanged {
                            state: AdapterState::IDLE,
                        })?;
                        current_state = AdapterState::IDLE;
                        continue;
                    }

                    // Check model override in meta if present
                    let mut model_path_override = None;
                    if let Some(model_name) = meta.as_ref().and_then(|m| m.get("model")).and_then(|v| v.as_str()) {
                        if let Some(path) = config_model_path_from_meta(&serde_json::json!({}), model_name) {
                            model_path_override = Some(path);
                        }
                    }

                    if let Some(p) = model_path_override {
                        if p != worker_state.config.model_path {
                            worker_state.config.model_path = p;
                            worker_state.drop_model();
                        }
                    }

                    // Convert audio
                    let mono_result = convert_audio_to_f32_mono(&audio.samples, audio.channels, audio.format);
                    match mono_result {
                        Err(e) => {
                            send_adapter_msg(&mut writer, &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 400,
                                message: e,
                            })?;
                        }
                        Ok(samples) => {
                            // Ensure model and run transcription
                            match worker_state.ensure_model() {
                                Err(e) => {
                                    send_adapter_msg(&mut writer, &AdapterMsg::Error {
                                        req_id: Some(req_id),
                                        code: 501,
                                        message: e,
                                    })?;
                                }
                                Ok(_model) => {
                                    #[cfg(feature = "native")]
                                    {
                                        let mut session = match _model.session() {
                                            Ok(s) => s,
                                            Err(err) => {
                                                send_adapter_msg(&mut writer, &AdapterMsg::Error {
                                                    req_id: Some(req_id),
                                                    code: 500,
                                                    message: format!("Failed to create session: {:?}", err),
                                                })?;
                                                send_adapter_msg(&mut writer, &AdapterMsg::StateChanged {
                                                    state: AdapterState::IDLE,
                                                })?;
                                                current_state = AdapterState::IDLE;
                                                continue;
                                            }
                                        };

                                        if let Some(lang) = &worker_state.config.language {
                                            let _ = session.set_language(Some(lang));
                                        }
                                        if let Some(threads) = worker_state.config.threads {
                                            let _ = session.set_threads(threads as i32);
                                        }

                                        match session.run(&samples) {
                                            Ok(text) => {
                                                send_adapter_msg(&mut writer, &AdapterMsg::ResponseText {
                                                    req_id,
                                                    text,
                                                    meta: std::collections::HashMap::new(),
                                                    flags: 0,
                                                })?;
                                            }
                                            Err(err) => {
                                                send_adapter_msg(&mut writer, &AdapterMsg::Error {
                                                    req_id: Some(req_id),
                                                    code: 500,
                                                    message: format!("Inference error: {:?}", err),
                                                })?;
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "native"))]
                                    {
                                        let _ = _model;
                                    }
                                }
                            }
                        }
                    }

                    send_adapter_msg(&mut writer, &AdapterMsg::StateChanged {
                        state: AdapterState::IDLE,
                    })?;
                    current_state = AdapterState::IDLE;
                }
                CoreMsg::RequestText { req_id, .. } | CoreMsg::RequestJson { req_id, .. } => {
                    send_adapter_msg(
                        &mut writer,
                        &AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: 400,
                            message: "Expected RequestAudio for STT adapter".to_string(),
                        },
                    )?;
                }
            }
        }
    }

    Ok(())
}

fn config_model_path_from_meta(config: &serde_json::Value, model_name: &str) -> Option<String> {
    config
        .get("models")
        .and_then(|m| m.get(model_name))
        .and_then(|m| m.get("path"))
        .and_then(|p| p.as_str())
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_audio_conversion_i16() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&1000i16.to_le_bytes());
        bytes.extend_from_slice(&(-1000i16).to_le_bytes());

        let mono = convert_audio_to_f32_mono(&bytes, 2, SampleFormat::I16LE).unwrap();
        assert_eq!(mono.len(), 1);
        assert!((mono[0]).abs() < 1e-6);
    }

    #[test]
    fn test_audio_conversion_f32() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0.5f32.to_le_bytes());

        let mono = convert_audio_to_f32_mono(&bytes, 1, SampleFormat::F32LE).unwrap();
        assert_eq!(mono.len(), 1);
        assert!((mono[0] - 0.5f32).abs() < 1e-6);
    }

    #[test]
    fn test_suspend_drops_model() {
        let mut state = WorkerState::new();
        state.config.model_path = "nonexistent.bin".to_string();
        state.drop_model();
        assert!(state.model.is_none());
    }
}
