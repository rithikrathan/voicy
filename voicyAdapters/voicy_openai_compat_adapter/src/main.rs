use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use voicy_protocol::{
    recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState,
    AudioFrame, CoreMsg, SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageChoice {
    Stt,
    Tts,
    TextPreprocess,
    TextPostprocess,
}

impl StageChoice {
    pub fn to_protocol_stage(&self) -> AdapterStage {
        match self {
            StageChoice::Stt => AdapterStage::STT,
            StageChoice::Tts => AdapterStage::TTS,
            StageChoice::TextPreprocess => AdapterStage::TextPreprocess,
            StageChoice::TextPostprocess => AdapterStage::TextPostprocess,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            StageChoice::Stt => "STT",
            StageChoice::Tts => "TTS",
            StageChoice::TextPreprocess => "TextPreprocess",
            StageChoice::TextPostprocess => "TextPostprocess",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let lower = s.to_lowercase();
        if lower == "stt" || lower == "speechtotext" {
            Some(StageChoice::Stt)
        } else if lower == "tts" || lower == "texttospeech" {
            Some(StageChoice::Tts)
        } else if lower == "textpreprocess" || lower == "preprocess" {
            Some(StageChoice::TextPreprocess)
        } else if lower == "textpostprocess" || lower == "postprocess" {
            Some(StageChoice::TextPostprocess)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAiCompatSettings {
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_api_key_env")]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "default_voice")]
    pub voice: String,
    #[serde(default = "default_response_format")]
    pub response_format: String,
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub extra_headers: HashMap<String, String>,
    #[serde(default)]
    pub speed: Option<f32>,
}

fn default_base_url() -> String {
    "https://api.openai.com/v1".to_string()
}
fn default_api_key_env() -> Option<String> {
    Some("OPENAI_API_KEY".to_string())
}
fn default_voice() -> String {
    "alloy".to_string()
}
fn default_response_format() -> String {
    "pcm".to_string()
}
fn default_sample_rate() -> u32 {
    24000
}
fn default_timeout_secs() -> u64 {
    60
}

impl Default for OpenAiCompatSettings {
    fn default() -> Self {
        Self {
            base_url: default_base_url(),
            api_key_env: default_api_key_env(),
            model: None,
            voice: default_voice(),
            response_format: default_response_format(),
            sample_rate: default_sample_rate(),
            language: None,
            prompt: None,
            system_prompt: None,
            temperature: None,
            timeout_secs: default_timeout_secs(),
            extra_headers: HashMap::new(),
            speed: None,
        }
    }
}

pub struct AdapterConfig {
    pub stage: StageChoice,
    pub settings: OpenAiCompatSettings,
}

// WAV Encoder helper
pub fn audio_frame_to_wav(frame: &AudioFrame, target_sample_rate: u32) -> Vec<u8> {
    let channels = frame.channels.max(1) as usize;
    let mut i16_samples = Vec::new();

    match &frame.format {
        SampleFormat::I16LE => {
            let chunks = frame.samples.chunks_exact(2);
            let mut channel_idx = 0;
            let mut current_frame_sum = 0i32;
            for chunk in chunks {
                let val = i16::from_le_bytes([chunk[0], chunk[1]]) as i32;
                current_frame_sum += val;
                channel_idx += 1;
                if channel_idx == channels {
                    let mono_val = (current_frame_sum / channels as i32) as i16;
                    i16_samples.push(mono_val);
                    current_frame_sum = 0;
                    channel_idx = 0;
                }
            }
        }
        SampleFormat::F32LE => {
            let chunks = frame.samples.chunks_exact(4);
            let mut channel_idx = 0;
            let mut current_frame_sum = 0.0f32;
            for chunk in chunks {
                let val = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                current_frame_sum += val;
                channel_idx += 1;
                if channel_idx == channels {
                    let mono_val = current_frame_sum / channels as f32;
                    let clamped = mono_val.clamp(-1.0, 1.0);
                    let sample_i16 = (clamped * 32767.0) as i16;
                    i16_samples.push(sample_i16);
                    current_frame_sum = 0.0;
                    channel_idx = 0;
                }
            }
        }
    }

    let data_len = i16_samples.len() * 2;
    let mut wav = Vec::with_capacity(44 + data_len);
    wav.extend_from_slice(b"RIFF");
    let file_size = (36 + data_len) as u32;
    wav.extend_from_slice(&file_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");

    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&target_sample_rate.to_le_bytes());
    let byte_rate = target_sample_rate * 1 * 2;
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());

    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data_len as u32).to_le_bytes());
    for sample in i16_samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }

    wav
}

// WAV Parser helper
pub struct ParsedWav {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub pcm_data: Vec<u8>,
}

pub fn parse_wav(data: &[u8]) -> Result<ParsedWav, String> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Ok(ParsedWav {
            sample_rate: 24000,
            channels: 1,
            bits_per_sample: 16,
            pcm_data: data.to_vec(),
        });
    }

    let mut sample_rate = 24000u32;
    let mut channels = 1u16;
    let mut bits_per_sample = 16u16;
    let mut pcm_data = Vec::new();

    let mut cursor = 12;
    while cursor + 8 <= data.len() {
        let chunk_id = &data[cursor..cursor + 4];
        let chunk_size = u32::from_le_bytes([
            data[cursor + 4],
            data[cursor + 5],
            data[cursor + 6],
            data[cursor + 7],
        ]) as usize;
        cursor += 8;

        let end_pos = cursor.checked_add(chunk_size).ok_or("WAV chunk overflow")?;
        if end_pos > data.len() {
            break;
        }

        if chunk_id == b"fmt " && chunk_size >= 16 {
            channels = u16::from_le_bytes([data[cursor + 2], data[cursor + 3]]);
            sample_rate = u32::from_le_bytes([
                data[cursor + 4],
                data[cursor + 5],
                data[cursor + 6],
                data[cursor + 7],
            ]);
            bits_per_sample = u16::from_le_bytes([data[cursor + 14], data[cursor + 15]]);
        } else if chunk_id == b"data" {
            pcm_data.extend_from_slice(&data[cursor..end_pos]);
        }

        cursor = end_pos;
        if cursor % 2 != 0 {
            cursor += 1;
        }
    }

    if pcm_data.is_empty() {
        pcm_data = data.to_vec();
    }

    Ok(ParsedWav {
        sample_rate,
        channels,
        bits_per_sample,
        pcm_data,
    })
}

// Multipart form builder helper
pub fn build_multipart_body(
    boundary: &str,
    fields: &[(&str, &str)],
    file_field: &str,
    file_name: &str,
    file_mime: &str,
    file_data: &[u8],
) -> Vec<u8> {
    let mut body = Vec::new();
    for (k, v) in fields {
        body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{}\"\r\n\r\n", k).as_bytes(),
        );
        body.extend_from_slice(v.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\n",
            file_field, file_name
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {}\r\n\r\n", file_mime).as_bytes());
    body.extend_from_slice(file_data);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());
    body
}

enum WorkerCommand {
    RequestAudio {
        req_id: u64,
        audio: AudioFrame,
        meta: Option<Value>,
    },
    RequestText {
        req_id: u64,
        text: String,
        meta: Option<Value>,
    },
    Cancel {
        req_id: u64,
    },
    Suspend,
    Halt,
}

fn main() {
    let adapter_id = env::var("VOICY_ADAPTER_ID")
        .unwrap_or_else(|_| "voicy_openai_compat_adapter".to_string());

    let mut stage_arg = None;
    let args: Vec<String> = env::args().collect();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--stage" && i + 1 < args.len() {
            stage_arg = Some(args[i + 1].clone());
            i += 2;
        } else {
            i += 1;
        }
    }

    let stage_str = stage_arg
        .or_else(|| env::var("VOICY_ADAPTER_STAGE").ok())
        .unwrap_or_else(|| "TTS".to_string());

    let stage = StageChoice::parse(&stage_str).unwrap_or_else(|| {
        eprintln!("Invalid stage '{}', defaulting to TTS", stage_str);
        StageChoice::Tts
    });

    let xdg_runtime = env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    let sock_path = if xdg_runtime.trim().is_empty() {
        "/tmp/voicyAdapter.sock".to_string()
    } else {
        format!("{}/voicyAdapter.sock", xdg_runtime)
    };

    if let Ok(metadata) = fs::metadata(&sock_path) {
        if metadata.file_type().is_socket() {
            let _ = fs::remove_file(&sock_path);
        }
    }

    let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap_or_else(|e| {
        eprintln!("Failed to bind unix socket at {}: {}", sock_path, e);
        std::process::exit(1);
    });

    for stream_result in listener.incoming() {
        match stream_result {
            Ok(stream) => {
                let adapter_id_clone = adapter_id.clone();
                thread::spawn(move || {
                    handle_client(stream, adapter_id_clone, stage);
                });
            }
            Err(e) => {
                eprintln!("Connection error: {}", e);
            }
        }
    }
}

fn handle_client(stream: UnixStream, adapter_id: String, default_stage: StageChoice) {
    let writer_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to clone stream for writer: {}", e);
            return;
        }
    };

    let writer = Arc::new(Mutex::new(writer_stream));
    let state = Arc::new(Mutex::new(AdapterState::LAZY));

    // Send Hello first
    {
        let mut w = writer.lock().unwrap();
        let hello_msg = AdapterMsg::Hello {
            id: adapter_id.clone(),
            stage: default_stage.to_protocol_stage(),
        };
        if let Err(e) = send_adapter_msg(&mut *w, &hello_msg) {
            eprintln!("Failed to send Hello: {}", e);
            return;
        }
        *state.lock().unwrap() = AdapterState::IDLE;
        let state_msg = AdapterMsg::StateChanged {
            state: AdapterState::IDLE,
        };
        let _ = send_adapter_msg(&mut *w, &state_msg);
    }

    let config_store = Arc::new(Mutex::new(AdapterConfig {
        stage: default_stage,
        settings: OpenAiCompatSettings::default(),
    }));

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let active_req_id = Arc::new(Mutex::new(None::<u64>));

    let (tx, rx): (Sender<WorkerCommand>, Receiver<WorkerCommand>) = mpsc::channel();

    let worker_writer = writer.clone();
    let worker_state = state.clone();
    let worker_config = config_store.clone();
    let worker_cancel = cancel_flag.clone();
    let worker_active_req = active_req_id.clone();

    thread::spawn(move || {
        worker_loop(
            rx,
            worker_writer,
            worker_state,
            worker_config,
            worker_cancel,
            worker_active_req,
        );
    });

    let reader_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to clone stream for reader: {}", e);
            return;
        }
    };

    let reader = reader_stream;
    let mut reader_buffered = io::BufReader::new(reader);

    loop {
        match recv_core_msg(&mut reader_buffered) {
            Ok(Some(core_msg)) => {
                match core_msg {
                    CoreMsg::Ping => {
                        let mut w = writer.lock().unwrap();
                        let _ = send_adapter_msg(&mut *w, &AdapterMsg::Pong { name: adapter_id.clone() });
                    }
                    CoreMsg::Init { config } => {
                        let mut cfg = config_store.lock().unwrap();
                        if let Some(settings_val) = config.get("settings") {
                            if let Ok(settings) = serde_json::from_value::<OpenAiCompatSettings>(settings_val.clone()) {
                                cfg.settings = settings;
                            }
                        }
                        if let Some(models_val) = config.get("models") {
                            if let Some(m_str) = models_val.as_str() {
                                cfg.settings.model = Some(m_str.to_string());
                            }
                        }
                    }
                    CoreMsg::Suspend => {
                        cancel_flag.store(true, Ordering::SeqCst);
                        let _ = tx.send(WorkerCommand::Suspend);
                        let mut w = writer.lock().unwrap();
                        let mut s = state.lock().unwrap();
                        if *s == AdapterState::IDLE || *s == AdapterState::BUSY {
                            *s = AdapterState::SUSPEND;
                            let _ = send_adapter_msg(
                                &mut *w,
                                &AdapterMsg::StateChanged {
                                    state: AdapterState::SUSPEND,
                                },
                            );
                        }
                    }
                    CoreMsg::Resume => {
                        let mut w = writer.lock().unwrap();
                        let mut s = state.lock().unwrap();
                        if *s == AdapterState::SUSPEND {
                            *s = AdapterState::IDLE;
                            let _ = send_adapter_msg(
                                &mut *w,
                                &AdapterMsg::StateChanged {
                                    state: AdapterState::IDLE,
                                },
                            );
                        }
                    }
                    CoreMsg::Halt => {
                        cancel_flag.store(true, Ordering::SeqCst);
                        let _ = tx.send(WorkerCommand::Halt);
                        let mut w = writer.lock().unwrap();
                        let mut s = state.lock().unwrap();
                        *s = AdapterState::HALT;
                        let _ = send_adapter_msg(
                            &mut *w,
                            &AdapterMsg::StateChanged {
                                state: AdapterState::HALT,
                            },
                        );
                        break;
                    }
                    CoreMsg::Cancel { req_id } => {
                        cancel_flag.store(true, Ordering::SeqCst);
                        let mut active = active_req_id.lock().unwrap();
                        if Some(req_id) == *active {
                            *active = None;
                        }
                        let _ = tx.send(WorkerCommand::Cancel { req_id });
                    }
                    CoreMsg::RequestAudio { req_id, audio, meta } => {
                        cancel_flag.store(false, Ordering::SeqCst);
                        *active_req_id.lock().unwrap() = Some(req_id);
                        let _ = tx.send(WorkerCommand::RequestAudio { req_id, audio, meta });
                    }
                    CoreMsg::RequestText { req_id, text, meta } => {
                        cancel_flag.store(false, Ordering::SeqCst);
                        *active_req_id.lock().unwrap() = Some(req_id);
                        let _ = tx.send(WorkerCommand::RequestText { req_id, text, meta });
                    }
                    CoreMsg::RequestJson { req_id, payload: _ } => {
                        let mut w = writer.lock().unwrap();
                        let _ = send_adapter_msg(
                            &mut *w,
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 400,
                                message: "RequestJson not supported".to_string(),
                            },
                        );
                    }
                }
            }
            Ok(None) => break, // EOF
            Err(e) => {
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }
    }
}

fn worker_loop(
    rx: Receiver<WorkerCommand>,
    writer: Arc<Mutex<UnixStream>>,
    state: Arc<Mutex<AdapterState>>,
    config_store: Arc<Mutex<AdapterConfig>>,
    cancel_flag: Arc<AtomicBool>,
    active_req_id: Arc<Mutex<Option<u64>>>,
) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            WorkerCommand::Suspend | WorkerCommand::Halt => continue,
            WorkerCommand::Cancel { req_id } => {
                let mut w = writer.lock().unwrap();
                let _ = send_adapter_msg(
                    &mut *w,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 499,
                        message: "Cancelled".to_string(),
                    },
                );
                *state.lock().unwrap() = AdapterState::IDLE;
                let _ = send_adapter_msg(
                    &mut *w,
                    &AdapterMsg::StateChanged {
                        state: AdapterState::IDLE,
                    },
                );
                let mut active = active_req_id.lock().unwrap();
                if *active == Some(req_id) {
                    *active = None;
                }
            }
            WorkerCommand::RequestAudio { req_id, audio, meta } => {
                {
                    let mut w = writer.lock().unwrap();
                    *state.lock().unwrap() = AdapterState::BUSY;
                    let _ = send_adapter_msg(
                        &mut *w,
                        &AdapterMsg::StateChanged {
                            state: AdapterState::BUSY,
                        },
                    );
                }

                let cfg = config_store.lock().unwrap();
                if cfg.stage != StageChoice::Stt {
                    let mut w = writer.lock().unwrap();
                    let _ = send_adapter_msg(
                        &mut *w,
                        &AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: 400,
                            message: format!("Stage is {:?}, expected STT", cfg.stage),
                        },
                    );
                    *state.lock().unwrap() = AdapterState::IDLE;
                    let _ = send_adapter_msg(
                        &mut *w,
                        &AdapterMsg::StateChanged {
                            state: AdapterState::IDLE,
                        },
                    );
                    continue;
                }

                let result = execute_stt(&cfg.settings, &audio, meta, &cancel_flag);
                let mut w = writer.lock().unwrap();
                match result {
                    Ok(text) => {
                        let model_name = cfg
                            .settings
                            .model
                            .clone()
                            .unwrap_or_else(|| "whisper-1".to_string());
                        let _ = send_adapter_msg(
                            &mut *w,
                            &AdapterMsg::ResponseText {
                                req_id,
                                text,
                                meta: Some(json!({"model": model_name})),
                                flags: 0,
                            },
                        );
                    }
                    Err((code, msg)) => {
                        let _ = send_adapter_msg(
                            &mut *w,
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code,
                                message: msg,
                            },
                        );
                    }
                }
                *state.lock().unwrap() = AdapterState::IDLE;
                let _ = send_adapter_msg(
                    &mut *w,
                    &AdapterMsg::StateChanged {
                        state: AdapterState::IDLE,
                    },
                );
                let mut active = active_req_id.lock().unwrap();
                if *active == Some(req_id) {
                    *active = None;
                }
            }
            WorkerCommand::RequestText { req_id, text, meta } => {
                {
                    let mut w = writer.lock().unwrap();
                    *state.lock().unwrap() = AdapterState::BUSY;
                    let _ = send_adapter_msg(
                        &mut *w,
                        &AdapterMsg::StateChanged {
                            state: AdapterState::BUSY,
                        },
                    );
                }

                let cfg = config_store.lock().unwrap();
                let stage = cfg.stage;

                match stage {
                    StageChoice::Tts => {
                        if cancel_flag.load(Ordering::SeqCst) {
                            let mut w = writer.lock().unwrap();
                            let _ = send_adapter_msg(
                                &mut *w,
                                &AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: 499,
                                    message: "Cancelled".to_string(),
                                },
                            );
                            *state.lock().unwrap() = AdapterState::IDLE;
                            let _ = send_adapter_msg(
                                &mut *w,
                                &AdapterMsg::StateChanged {
                                    state: AdapterState::IDLE,
                                },
                            );
                            continue;
                        }

                        let result = execute_tts(
                            req_id,
                            &cfg.settings,
                            &text,
                            meta,
                            &cancel_flag,
                            writer.clone(),
                        );
                        let mut w = writer.lock().unwrap();
                        if let Err((code, msg)) = result {
                            let _ = send_adapter_msg(
                                &mut *w,
                                &AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code,
                                    message: msg,
                                },
                            );
                        }
                        *state.lock().unwrap() = AdapterState::IDLE;
                        let _ = send_adapter_msg(
                            &mut *w,
                            &AdapterMsg::StateChanged {
                                state: AdapterState::IDLE,
                            },
                        );
                    }
                    StageChoice::TextPreprocess | StageChoice::TextPostprocess => {
                        let result = execute_chat_completion(
                            &cfg.settings,
                            stage,
                            &text,
                            meta,
                            &cancel_flag,
                        );
                        let mut w = writer.lock().unwrap();
                        match result {
                            Ok(res_text) => {
                                let model_name = cfg
                                    .settings
                                    .model
                                    .clone()
                                    .unwrap_or_else(|| "gpt-4o-mini".to_string());
                                let _ = send_adapter_msg(
                                    &mut *w,
                                    &AdapterMsg::ResponseText {
                                        req_id,
                                        text: res_text,
                                        meta: Some(
                                            json!({"model": model_name, "stage": stage.as_str()}),
                                        ),
                                        flags: 0,
                                    },
                                );
                            }
                            Err((code, msg)) => {
                                let _ = send_adapter_msg(
                                    &mut *w,
                                    &AdapterMsg::Error {
                                        req_id: Some(req_id),
                                        code,
                                        message: msg,
                                    },
                                );
                            }
                        }
                        *state.lock().unwrap() = AdapterState::IDLE;
                        let _ = send_adapter_msg(
                            &mut *w,
                            &AdapterMsg::StateChanged {
                                state: AdapterState::IDLE,
                            },
                        );
                    }
                    StageChoice::Stt => {
                        let mut w = writer.lock().unwrap();
                        let _ = send_adapter_msg(
                            &mut *w,
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 400,
                                message: "Stage is STT, expected audio frame".to_string(),
                            },
                        );
                        *state.lock().unwrap() = AdapterState::IDLE;
                        let _ = send_adapter_msg(
                            &mut *w,
                            &AdapterMsg::StateChanged {
                                state: AdapterState::IDLE,
                            },
                        );
                    }
                }

                let mut active = active_req_id.lock().unwrap();
                if *active == Some(req_id) {
                    *active = None;
                }
            }
        }
    }
}

fn get_auth_header(settings: &OpenAiCompatSettings) -> Option<String> {
    if let Some(env_name) = &settings.api_key_env {
        if !env_name.is_empty() {
            if let Ok(key) = env::var(env_name) {
                if !key.trim().is_empty() {
                    return Some(format!("Bearer {}", key.trim()));
                }
            }
        }
    }
    None
}

fn execute_stt(
    settings: &OpenAiCompatSettings,
    audio: &AudioFrame,
    meta: Option<Value>,
    cancel_flag: &AtomicBool,
) -> Result<String, (u16, String)> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }

    let wav_bytes = audio_frame_to_wav(audio, settings.sample_rate);
    let mut model = settings
        .model
        .clone()
        .unwrap_or_else(|| "whisper-1".to_string());

    if let Some(m) = meta.as_ref().and_then(|v| v.get("model")).and_then(|v| v.as_str()) {
        if !m.is_empty() {
            model = m.to_string();
        }
    }

    let base_url = settings.base_url.trim_end_matches('/');
    let url = format!("{}/audio/transcriptions", base_url);

    let mut fields = vec![("model", model.as_str())];
    if let Some(lang) = &settings.language {
        fields.push(("language", lang.as_str()));
    }
    if let Some(prompt) = &settings.prompt {
        fields.push(("prompt", prompt.as_str()));
    }
    fields.push(("response_format", "json"));

    let boundary = format!("----VoicyBoundary{:x}", rand_u64());
    let multipart_data = build_multipart_body(
        &boundary,
        &fields,
        "file",
        "audio.wav",
        "audio/wav",
        &wav_bytes,
    );

    if cancel_flag.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(settings.timeout_secs.max(1)))
        .build();

    let mut req = agent
        .post(&url)
        .set("Content-Type", &format!("multipart/form-data; boundary={}", boundary));

    if let Some(auth) = get_auth_header(settings) {
        req = req.set("Authorization", &auth);
    }

    for (k, v) in &settings.extra_headers {
        req = req.set(k, v);
    }

    let resp = req.send_bytes(&multipart_data);
    match resp {
        Ok(r) => {
            let status = r.status();
            let body_str = r.into_string().unwrap_or_default();
            if status >= 200 && status < 300 {
                if let Ok(json_val) = serde_json::from_str::<Value>(&body_str) {
                    if let Some(t) = json_val.get("text").and_then(|v| v.as_str()) {
                        return Ok(t.to_string());
                    }
                }
                Ok(body_str)
            } else {
                Err((status, body_str))
            }
        }
        Err(ureq::Error::Status(code, resp)) => {
            let err_body = resp.into_string().unwrap_or_default();
            Err((code, err_body))
        }
        Err(e) => Err((500, e.to_string())),
    }
}

fn execute_tts(
    req_id: u64,
    settings: &OpenAiCompatSettings,
    text: &str,
    meta: Option<Value>,
    cancel_flag: &AtomicBool,
    writer: Arc<Mutex<UnixStream>>,
) -> Result<(), (u16, String)> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }

    let trimmed_text = text.trim();
    if trimmed_text.is_empty() {
        let mut w = writer.lock().unwrap();
        let empty_frame = AudioFrame {
            sample_rate: settings.sample_rate,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: Vec::new(),
        };
        let _ = send_adapter_msg(
            &mut *w,
            &AdapterMsg::ResponseAudio {
                req_id,
                audio: empty_frame,
                meta: None,
                flags: FLAG_STREAM_END,
            },
        );
        return Ok(());
    }

    let mut model = settings
        .model
        .clone()
        .unwrap_or_else(|| "gpt-4o-mini-tts".to_string());
    if let Some(m) = meta.as_ref().and_then(|v| v.get("model")).and_then(|v| v.as_str()) {
        if !m.is_empty() {
            model = m.to_string();
        }
    }

    let mut voice = settings.voice.clone();
    if let Some(v_str) = meta.as_ref().and_then(|v| v.get("voice")).and_then(|v| v.as_str()) {
        if !v_str.is_empty() {
            voice = v_str.to_string();
        }
    }

    let base_url = settings.base_url.trim_end_matches('/');
    let url = format!("{}/audio/speech", base_url);

    let mut payload = json!({
        "model": model,
        "input": trimmed_text,
        "voice": voice,
        "response_format": settings.response_format,
    });
    if let Some(speed) = settings.speed {
        payload["speed"] = json!(speed);
    }

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(settings.timeout_secs.max(1)))
        .build();

    let req = agent.post(&url).set("Content-Type", "application/json");

    let mut req = if let Some(auth) = get_auth_header(settings) {
        req.set("Authorization", &auth)
    } else {
        req
    };

    for (k, v) in &settings.extra_headers {
        req = req.set(k, v);
    }

    if cancel_flag.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }

    let resp = match req.send_json(payload) {
        Ok(r) => r,
        Err(ureq::Error::Status(code, resp)) => {
            let err_body = resp.into_string().unwrap_or_default();
            return Err((code, err_body));
        }
        Err(e) => return Err((500, e.to_string())),
    };

    let status = resp.status();
    if status < 200 || status >= 300 {
        let err_body = resp.into_string().unwrap_or_default();
        return Err((status, err_body));
    }

    let mut reader = resp.into_reader();
    let is_wav = settings.response_format.to_lowercase() == "wav";

    let mut sample_rate = settings.sample_rate;
    let mut channels = 1u16;

    if is_wav {
        let mut header_buf = vec![0u8; 1024];
        let n = reader.read(&mut header_buf).unwrap_or(0);
        header_buf.truncate(n);
        if let Ok(parsed) = parse_wav(&header_buf) {
            sample_rate = parsed.sample_rate;
            channels = parsed.channels;
            if !parsed.pcm_data.is_empty() {
                if cancel_flag.load(Ordering::SeqCst) {
                    return Err((499, "Cancelled".to_string()));
                }
                let mut w = writer.lock().unwrap();
                let frame = AudioFrame {
                    sample_rate,
                    channels,
                    format: SampleFormat::I16LE,
                    samples: parsed.pcm_data,
                };
                let _ = send_adapter_msg(
                    &mut *w,
                    &AdapterMsg::ResponseAudio {
                        req_id,
                        audio: frame,
                        meta: None,
                        flags: FLAG_STREAM_CHUNK,
                    },
                );
            }
        }
    }

    let mut chunk_buf = vec![0u8; 8192];
    let mut remainder = Vec::new();

    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err((499, "Cancelled".to_string()));
        }

        match reader.read(&mut chunk_buf) {
            Ok(0) => {
                let mut w = writer.lock().unwrap();
                let frame = AudioFrame {
                    sample_rate,
                    channels,
                    format: SampleFormat::I16LE,
                    samples: remainder,
                };
                let _ = send_adapter_msg(
                    &mut *w,
                    &AdapterMsg::ResponseAudio {
                        req_id,
                        audio: frame,
                        meta: None,
                        flags: FLAG_STREAM_END,
                    },
                );
                break;
            }
            Ok(n) => {
                let mut data = remainder;
                data.extend_from_slice(&chunk_buf[0..n]);

                let remainder_len = data.len() % 2;
                if remainder_len != 0 {
                    remainder = data.split_off(data.len() - remainder_len);
                } else {
                    remainder = Vec::new();
                }

                if !data.is_empty() {
                    let mut w = writer.lock().unwrap();
                    let frame = AudioFrame {
                        sample_rate,
                        channels,
                        format: SampleFormat::I16LE,
                        samples: data,
                    };
                    let _ = send_adapter_msg(
                        &mut *w,
                        &AdapterMsg::ResponseAudio {
                            req_id,
                            audio: frame,
                            meta: None,
                            flags: FLAG_STREAM_CHUNK,
                        },
                    );
                }
            }
            Err(e) => {
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err((500, e.to_string()));
            }
        }
    }

    Ok(())
}

fn execute_chat_completion(
    settings: &OpenAiCompatSettings,
    stage: StageChoice,
    text: &str,
    meta: Option<Value>,
    cancel_flag: &AtomicBool,
) -> Result<String, (u16, String)> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }

    let mut model = settings
        .model
        .clone()
        .unwrap_or_else(|| "gpt-4o-mini".to_string());
    if let Some(m) = meta.as_ref().and_then(|v| v.get("model")).and_then(|v| v.as_str()) {
        if !m.is_empty() {
            model = m.to_string();
        }
    }

    let default_system = match stage {
        StageChoice::TextPostprocess => {
            "You are a text post-processor. Clean up dictated text, grammar, and punctuation without adding commentary or preamble."
        }
        StageChoice::TextPreprocess => {
            "You are a text pre-processor. Strip markdown formatting and code fences into concise speakable prose without commentary."
        }
        _ => "You are a helpful assistant.",
    };

    let system_prompt = settings
        .system_prompt
        .as_deref()
        .unwrap_or(default_system);

    let base_url = settings.base_url.trim_end_matches('/');
    let url = format!("{}/chat/completions", base_url);

    let mut payload = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": text}
        ]
    });

    if let Some(temp) = settings.temperature {
        payload["temperature"] = json!(temp);
    }

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(settings.timeout_secs.max(1)))
        .build();

    let req = agent.post(&url).set("Content-Type", "application/json");

    let mut req = if let Some(auth) = get_auth_header(settings) {
        req.set("Authorization", &auth)
    } else {
        req
    };

    for (k, v) in &settings.extra_headers {
        req = req.set(k, v);
    }

    if cancel_flag.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }

    let resp = req.send_json(payload);
    match resp {
        Ok(r) => {
            let status = r.status();
            let body_str = r.into_string().unwrap_or_default();
            if status >= 200 && status < 300 {
                if let Ok(json_val) = serde_json::from_str::<Value>(&body_str) {
                    if let Some(content) = json_val
                        .pointer("/choices/0/message/content")
                        .and_then(|v| v.as_str())
                    {
                        return Ok(content.trim().to_string());
                    }
                }
                Ok(body_str.trim().to_string())
            } else {
                Err((status, body_str))
            }
        }
        Err(ureq::Error::Status(code, resp)) => {
            let err_body = resp.into_string().unwrap_or_default();
            Err((code, err_body))
        }
        Err(e) => Err((500, e.to_string())),
    }
}

fn rand_u64() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn test_stage_parsing() {
        assert_eq!(StageChoice::parse("STT"), Some(StageChoice::Stt));
        assert_eq!(StageChoice::parse("stt"), Some(StageChoice::Stt));
        assert_eq!(StageChoice::parse("TTS"), Some(StageChoice::Tts));
        assert_eq!(StageChoice::parse("TextPreprocess"), Some(StageChoice::TextPreprocess));
        assert_eq!(StageChoice::parse("preprocess"), Some(StageChoice::TextPreprocess));
        assert_eq!(StageChoice::parse("TextPostprocess"), Some(StageChoice::TextPostprocess));
        assert_eq!(StageChoice::parse("postprocess"), Some(StageChoice::TextPostprocess));
        assert_eq!(StageChoice::parse("unknown"), None);
    }

    #[test]
    fn test_wav_encoding_roundtrip() {
        let frame = AudioFrame {
            sample_rate: 24000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: vec![0, 1, 2, 3, 4, 5],
        };
        let wav = audio_frame_to_wav(&frame, 24000);
        assert!(wav.len() > 44);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");

        let parsed = parse_wav(&wav).unwrap();
        assert_eq!(parsed.sample_rate, 24000);
        assert_eq!(parsed.channels, 1);
        assert_eq!(parsed.bits_per_sample, 16);
        assert_eq!(parsed.pcm_data.len(), 6);
    }

    #[test]
    fn test_wav_parsing_with_extra_chunk() {
        let mut data = Vec::new();
        data.extend_from_slice(b"RIFF");
        let file_size = (36 + 8 + 4 + 6) as u32;
        data.extend_from_slice(&file_size.to_le_bytes());
        data.extend_from_slice(b"WAVE");

        data.extend_from_slice(b"fmt ");
        data.extend_from_slice(&16u32.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&16000u32.to_le_bytes());
        data.extend_from_slice(&32000u32.to_le_bytes());
        data.extend_from_slice(&2u16.to_le_bytes());
        data.extend_from_slice(&16u16.to_le_bytes());

        data.extend_from_slice(b"LIST");
        data.extend_from_slice(&4u32.to_le_bytes());
        data.extend_from_slice(b"test");

        data.extend_from_slice(b"data");
        data.extend_from_slice(&6u32.to_le_bytes());
        data.extend_from_slice(&[1, 2, 3, 4, 5, 6]);

        let parsed = parse_wav(&data).unwrap();
        assert_eq!(parsed.sample_rate, 16000);
        assert_eq!(parsed.pcm_data.len(), 6);
    }

    #[test]
    fn test_multipart_builder() {
        let boundary = "boundary123";
        let fields = vec![("model", "whisper-1")];
        let body = build_multipart_body(
            boundary,
            &fields,
            "file",
            "audio.wav",
            "audio/wav",
            b"fakeaudio",
        );
        let body_str = String::from_utf8_lossy(&body);
        assert!(body_str.contains("name=\"model\""));
        assert!(body_str.contains("whisper-1"));
        assert!(body_str.contains("filename=\"audio.wav\""));
        assert!(body_str.contains("fakeaudio"));
    }

    #[test]
    fn test_http_server_mocks() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{}", addr);

        let server_thread = thread::spawn(move || {
            for stream_res in listener.incoming() {
                if let Ok(mut stream) = stream_res {
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let req_str = String::from_utf8_lossy(&buf);

                    let response_body: &[u8];
                    let content_type;
                    if req_str.contains("/audio/transcriptions") {
                        assert!(
                            req_str.contains("Authorization: Bearer test-key")
                                || !req_str.contains("Authorization:")
                        );
                        response_body = b"{\"text\": \"hello world\"}";
                        content_type = "application/json";
                    } else if req_str.contains("/audio/speech") {
                        response_body = b"RIFF$\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00D\xac\x00\x00\x88X\x01\x00\x02\x00\x10\x00data\x00\x00\x00\x00";
                        content_type = "audio/wav";
                    } else {
                        response_body =
                            b"{\"choices\": [{\"message\": {\"content\": \"processed text\"}}]}";
                        content_type = "application/json";
                    }

                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: {}\r\n\r\n",
                        response_body.len(),
                        content_type
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(response_body);
                }
                break;
            }
        });

        let mut settings = OpenAiCompatSettings::default();
        settings.base_url = base_url.clone();
        settings.api_key_env = Some("TEST_API_KEY".to_string());
        env::set_var("TEST_API_KEY", "test-key");

        let frame = AudioFrame {
            sample_rate: 24000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: vec![0, 0],
        };
        let res = execute_stt(&settings, &frame, None, &AtomicBool::new(false));
        assert_eq!(res.unwrap(), "hello world");

        let _ = server_thread.join();
    }
}
