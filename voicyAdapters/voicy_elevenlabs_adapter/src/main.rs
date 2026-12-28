use std::env;
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use voicy_protocol::{
    recv_core_msg, send_adapter_msg,
    AdapterMsg, AdapterStage, AdapterState, AudioFrame, CoreMsg, SampleFormat,
    FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

#[derive(Debug, Clone, Deserialize)]
struct ElevenLabsSettings {
    #[serde(default = "default_base_url")]
    base_url: String,
    #[serde(default = "default_api_key_env")]
    api_key_env: String,
    #[serde(default = "default_voice_id")]
    voice_id: String,
    #[serde(default = "default_tts_model")]
    tts_model: String,
    #[serde(default = "default_stt_model")]
    stt_model: String,
    language: Option<String>,
    #[serde(default = "default_output_format")]
    output_format: String,
    stability: Option<f32>,
    similarity_boost: Option<f32>,
    #[serde(default = "default_timeout_secs")]
    timeout_secs: u64,
}

fn default_base_url() -> String {
    "https://api.elevenlabs.io/v1".into()
}
fn default_api_key_env() -> String {
    "ELEVENLABS_API_KEY".into()
}
fn default_voice_id() -> String {
    "21m00Tcm4TlvDq8ikWAM".into()
}
fn default_tts_model() -> String {
    "eleven_flash_v2_5".into()
}
fn default_stt_model() -> String {
    "scribe_v1".into()
}
fn default_output_format() -> String {
    "pcm_24000".into()
}
fn default_timeout_secs() -> u64 {
    60
}

impl Default for ElevenLabsSettings {
    fn default() -> Self {
        Self {
            base_url: default_base_url(),
            api_key_env: default_api_key_env(),
            voice_id: default_voice_id(),
            tts_model: default_tts_model(),
            stt_model: default_stt_model(),
            language: None,
            output_format: default_output_format(),
            stability: None,
            similarity_boost: None,
            timeout_secs: default_timeout_secs(),
        }
    }
}

fn parse_sample_rate(format: &str) -> Result<u32, (u16, String)> {
    match format {
        "pcm_16000" => Ok(16000),
        "pcm_22050" => Ok(22050),
        "pcm_24000" => Ok(24000),
        "pcm_44100" => Ok(44100),
        other => Err((400, format!("Unsupported non-pcm or invalid format: {}", other))),
    }
}

fn convert_audio_to_wav(frame: &AudioFrame) -> io::Result<Vec<u8>> {
    let sample_rate = frame.sample_rate;
    let channels = frame.channels.max(1) as usize;
    let mut i16_samples = Vec::new();

    match frame.format {
        SampleFormat::I16LE => {
            let mut raw_i16 = Vec::new();
            for chunk in frame.samples.chunks_exact(2) {
                let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
                raw_i16.push(sample);
            }
            if channels > 1 {
                for chunk in raw_i16.chunks(channels) {
                    let sum: i32 = chunk.iter().map(|&s| s as i32).sum();
                    i16_samples.push((sum / channels as i32) as i16);
                }
            } else {
                i16_samples = raw_i16;
            }
        }
        SampleFormat::F32LE => {
            let mut raw_f32 = Vec::new();
            for chunk in frame.samples.chunks_exact(4) {
                let f = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                raw_f32.push(f);
            }
            let mono_f32 = if channels > 1 {
                let mut m = Vec::with_capacity(raw_f32.len() / channels);
                for chunk in raw_f32.chunks(channels) {
                    let sum: f32 = chunk.iter().sum();
                    m.push(sum / channels as f32);
                }
                m
            } else {
                raw_f32
            };

            for f in mono_f32 {
                let clamped = f.clamp(-1.0, 1.0);
                let scaled = (clamped * 32767.0) as i16;
                i16_samples.push(scaled);
            }
        }
    }

    let data_len = i16_samples.len() * 2;
    let mut wav = Vec::with_capacity(44 + data_len);
    // RIFF header
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    // fmt chunk
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1_u16.to_le_bytes()); // Mono = 1
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    let byte_rate = sample_rate * 1 * 2;
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    // data chunk
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data_len as u32).to_le_bytes());
    for sample in i16_samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }

    Ok(wav)
}

struct AdapterContext {
    state: AdapterState,
    stream: UnixStream,
}

impl AdapterContext {
    fn new(stream: UnixStream) -> Self {
        Self {
            state: AdapterState::LAZY,
            stream,
        }
    }

    fn transition(&mut self, new_state: AdapterState) -> io::Result<()> {
        let valid = match (self.state, new_state) {
            (AdapterState::LAZY, AdapterState::IDLE) => true,
            (AdapterState::LAZY, AdapterState::HALT) => true,
            (AdapterState::IDLE, AdapterState::BUSY) => true,
            (AdapterState::IDLE, AdapterState::SUSPEND) => true,
            (AdapterState::IDLE, AdapterState::HALT) => true,
            (AdapterState::BUSY, AdapterState::IDLE) => true,
            (AdapterState::BUSY, AdapterState::HALT) => true,
            (AdapterState::SUSPEND, AdapterState::IDLE) => true,
            (AdapterState::SUSPEND, AdapterState::HALT) => true,
            _ => self.state == new_state,
        };

        if !valid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Invalid state transition from {:?} to {:?}", self.state, new_state),
            ));
        }

        self.state = new_state;
        let msg = AdapterMsg::StateChanged { state: new_state };
        send_adapter_msg(&mut self.stream, &msg)?;
        Ok(())
    }

    fn send(&mut self, msg: &AdapterMsg) -> io::Result<()> {
        send_adapter_msg(&mut self.stream, msg)
    }
}

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    let mut stage = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--stage" && i + 1 < args.len() {
            match args[i + 1].to_uppercase().as_str() {
                "STT" => stage = Some(AdapterStage::STT),
                "TTS" => stage = Some(AdapterStage::TTS),
                _ => {}
            }
            i += 2;
        } else {
            i += 1;
        }
    }

    if stage.is_none() {
        if let Ok(env_stage) = env::var("VOICY_ADAPTER_STAGE") {
            match env_stage.to_uppercase().as_str() {
                "STT" => stage = Some(AdapterStage::STT),
                "TTS" => stage = Some(AdapterStage::TTS),
                _ => {}
            }
        }
    }

    let stage = stage.unwrap_or(AdapterStage::TTS);

    let adapter_id = env::var("VOICY_ADAPTER_ID")
        .unwrap_or_else(|_| format!("voicy_elevenlabs_{}", match stage {
            AdapterStage::TTS => "tts",
            AdapterStage::STT => "stt",
            _ => "adapter",
        }));

    let socket_path = match env::var("XDG_RUNTIME_DIR") {
        Ok(dir) if !dir.trim().is_empty() => format!("{}/voicyAdapter.sock", dir),
        _ => "/tmp/voicyAdapter.sock".into(),
    };

    let sock_stream = UnixStream::connect(&socket_path)?;
    let reader_stream = sock_stream.try_clone()?;
    
    let ctx = Arc::new(Mutex::new(AdapterContext::new(sock_stream)));

    {
        let mut guard = ctx.lock().unwrap();
        let hello = AdapterMsg::Hello {
            id: adapter_id,
            stage,
        };
        guard.send(&hello)?;
        guard.transition(AdapterState::IDLE)?;
    }

    let active_req_id = Arc::new(Mutex::new(None::<u64>));
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let current_settings = Arc::new(Mutex::new(ElevenLabsSettings::default()));

    let mut reader = reader_stream;
    let ctx_clone = ctx.clone();

    loop {
        match recv_core_msg(&mut reader) {
            Ok(Some(core_msg)) => {
                match core_msg {
                    CoreMsg::Ping => {
                        let mut guard = ctx_clone.lock().unwrap();
                        let _ = guard.send(&AdapterMsg::Pong { name: "elevenlabs".into() });
                    }
                    CoreMsg::Suspend => {
                        cancel_flag.store(true, Ordering::SeqCst);
                        let mut guard = ctx_clone.lock().unwrap();
                        let _ = guard.transition(AdapterState::SUSPEND);
                    }
                    CoreMsg::Resume => {
                        let mut guard = ctx_clone.lock().unwrap();
                        let _ = guard.transition(AdapterState::IDLE);
                    }
                    CoreMsg::Halt => {
                        cancel_flag.store(true, Ordering::SeqCst);
                        let mut guard = ctx_clone.lock().unwrap();
                        let _ = guard.transition(AdapterState::HALT);
                        break;
                    }
                    CoreMsg::Cancel { req_id } => {
                        let active = active_req_id.lock().unwrap().clone();
                        if active == Some(req_id) {
                            cancel_flag.store(true, Ordering::SeqCst);
                            let mut guard = ctx_clone.lock().unwrap();
                            let _ = guard.send(&AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 499,
                                message: "Cancelled".into(),
                            });
                            let _ = guard.transition(AdapterState::IDLE);
                        }
                    }
                    CoreMsg::Init { config } => {
                        if let Some(settings_val) = config.get("settings") {
                            if let Ok(settings) = serde_json::from_value::<ElevenLabsSettings>(settings_val.clone()) {
                                *current_settings.lock().unwrap() = settings;
                            }
                        }
                    }
                    CoreMsg::RequestText { req_id, text, meta } => {
                        if stage != AdapterStage::TTS {
                            let mut guard = ctx_clone.lock().unwrap();
                            let _ = guard.send(&AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 400,
                                message: "Adapter is configured for STT, not TTS".into(),
                            });
                            continue;
                        }

                        cancel_flag.store(false, Ordering::SeqCst);
                        *active_req_id.lock().unwrap() = Some(req_id);
                        {
                            let mut guard = ctx_clone.lock().unwrap();
                            let _ = guard.transition(AdapterState::BUSY);
                        }

                        let settings = current_settings.lock().unwrap().clone();
                        let ctx_worker = ctx_clone.clone();
                        let cancel_f = cancel_flag.clone();
                        let active_r = active_req_id.clone();

                        thread::spawn(move || {
                            let result = execute_tts(&settings, &text, meta, &cancel_f, &ctx_worker, req_id);
                            *active_r.lock().unwrap() = None;

                            let mut guard = ctx_worker.lock().unwrap();
                            let _ = guard.transition(AdapterState::IDLE);
                            if let Err(e) = result {
                                let _ = guard.send(&AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: e.0,
                                    message: e.1,
                                });
                            }
                        });
                    }
                    CoreMsg::RequestAudio { req_id, audio, meta } => {
                        if stage != AdapterStage::STT {
                            let mut guard = ctx_clone.lock().unwrap();
                            let _ = guard.send(&AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 400,
                                message: "Adapter is configured for TTS, not STT".into(),
                            });
                            continue;
                        }

                        cancel_flag.store(false, Ordering::SeqCst);
                        *active_req_id.lock().unwrap() = Some(req_id);
                        {
                            let mut guard = ctx_clone.lock().unwrap();
                            let _ = guard.transition(AdapterState::BUSY);
                        }

                        let settings = current_settings.lock().unwrap().clone();
                        let ctx_worker = ctx_clone.clone();
                        let cancel_f = cancel_flag.clone();
                        let active_r = active_req_id.clone();

                        thread::spawn(move || {
                            let result = execute_stt(&settings, &audio, meta, &cancel_f);
                            *active_r.lock().unwrap() = None;

                            let mut guard = ctx_worker.lock().unwrap();
                            let _ = guard.transition(AdapterState::IDLE);

                            match result {
                                Ok(transcript) => {
                                    let _ = guard.send(&AdapterMsg::ResponseText {
                                        req_id,
                                        text: transcript,
                                        meta: Some(json!({"model": settings.stt_model})),
                                        flags: 0,
                                    });
                                }
                                Err(e) => {
                                    let _ = guard.send(&AdapterMsg::Error {
                                        req_id: Some(req_id),
                                        code: e.0,
                                        message: e.1,
                                    });
                                }
                            }
                        });
                    }
                    CoreMsg::RequestJson { req_id, payload: _ } => {
                        let mut guard = ctx_clone.lock().unwrap();
                        let _ = guard.send(&AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: 400,
                            message: "RequestJson not supported by elevenlabs adapter".into(),
                        });
                    }
                }
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }

    Ok(())
}

fn execute_tts(
    settings: &ElevenLabsSettings,
    text: &str,
    meta: Option<Value>,
    cancel_flag: &AtomicBool,
    ctx: &Arc<Mutex<AdapterContext>>,
    req_id: u64,
) -> Result<(), (u16, String)> {
    let sample_rate = parse_sample_rate(&settings.output_format)?;

    if text.trim().is_empty() {
        let resp = AdapterMsg::ResponseAudio {
            req_id,
            audio: AudioFrame {
                sample_rate,
                channels: 1,
                format: SampleFormat::I16LE,
                samples: vec![],
            },
            meta: None,
            flags: FLAG_STREAM_END,
        };
        let mut guard = ctx.lock().unwrap();
        guard.send(&resp).map_err(|e| (500, e.to_string()))?;
        return Ok(());
    }

    let api_key = match std::env::var(&settings.api_key_env) {
        Ok(k) if !k.trim().is_empty() => k,
        _ => {
            return Err((
                401,
                format!("Missing API key in env var {}", settings.api_key_env),
            ))
        }
    };

    let mut voice_id = settings.voice_id.clone();
    let mut model_id = settings.tts_model.clone();

    if let Some(m) = meta {
        if let Some(v) = m.get("voice").and_then(|x| x.as_str()) {
            voice_id = v.to_string();
        }
        if let Some(mo) = m.get("model").and_then(|x| x.as_str()) {
            model_id = mo.to_string();
        }
    }

    let base = settings.base_url.trim_end_matches('/');
    let url = format!(
        "{}/text-to-speech/{}/stream?output_format={}",
        base, voice_id, settings.output_format
    );

    let mut body_json = json!({
        "text": text,
        "model_id": model_id,
    });

    if settings.stability.is_some() || settings.similarity_boost.is_some() {
        let mut vs = serde_json::Map::new();
        if let Some(s) = settings.stability {
            vs.insert("stability".into(), json!(s));
        }
        if let Some(sb) = settings.similarity_boost {
            vs.insert("similarity_boost".into(), json!(sb));
        }
        body_json["voice_settings"] = Value::Object(vs);
    }

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(settings.timeout_secs))
        .build();

    let resp = agent
        .post(&url)
        .set("xi-api-key", &api_key)
        .set("Content-Type", "application/json")
        .send_json(body_json)
        .map_err(|e| match e {
            ureq::Error::Status(code, r) => {
                let msg = r.into_string().unwrap_or_default();
                (code as u16, msg)
            }
            other => (500, other.to_string()),
        })?;

    let mut reader = resp.into_reader();
    let mut buf = vec![0u8; 8192];
    let mut remainder: Option<u8> = None;

    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err((499, "Cancelled".into()));
        }

        let n = reader.read(&mut buf).map_err(|e| (500, e.to_string()))?;
        if n == 0 {
            let resp = AdapterMsg::ResponseAudio {
                req_id,
                audio: AudioFrame {
                    sample_rate,
                    channels: 1,
                    format: SampleFormat::I16LE,
                    samples: remainder.map_or_else(Vec::new, |rem| vec![rem, 0]),
                },
                meta: None,
                flags: FLAG_STREAM_END,
            };
            let mut guard = ctx.lock().unwrap();
            guard.send(&resp).map_err(|e| (500, e.to_string()))?;
            break;
        }

        let mut chunk_bytes = Vec::with_capacity(n + 1);
        if let Some(rem) = remainder.take() {
            chunk_bytes.push(rem);
        }
        chunk_bytes.extend_from_slice(&buf[..n]);

        if chunk_bytes.len() % 2 != 0 {
            remainder = Some(chunk_bytes.pop().unwrap());
        }

        if !chunk_bytes.is_empty() {
            let resp = AdapterMsg::ResponseAudio {
                req_id,
                audio: AudioFrame {
                    sample_rate,
                    channels: 1,
                    format: SampleFormat::I16LE,
                    samples: chunk_bytes,
                },
                meta: None,
                flags: FLAG_STREAM_CHUNK,
            };
            let mut guard = ctx.lock().unwrap();
            guard.send(&resp).map_err(|e| (500, e.to_string()))?;
        }
    }

    Ok(())
}

fn execute_stt(
    settings: &ElevenLabsSettings,
    audio_frame: &AudioFrame,
    meta: Option<Value>,
    cancel_flag: &AtomicBool,
) -> Result<String, (u16, String)> {
    let api_key = match std::env::var(&settings.api_key_env) {
        Ok(k) if !k.trim().is_empty() => k,
        _ => {
            return Err((
                401,
                format!("Missing API key in env var {}", settings.api_key_env),
            ))
        }
    };

    let wav_bytes = convert_audio_to_wav(audio_frame).map_err(|e| (500, e.to_string()))?;

    let mut model_id = settings.stt_model.clone();
    let mut language_code = settings.language.clone();

    if let Some(m) = meta {
        if let Some(mo) = m.get("model").and_then(|x| x.as_str()) {
            model_id = mo.to_string();
        }
        if let Some(lc) = m.get("language").and_then(|x| x.as_str()) {
            language_code = Some(lc.to_string());
        }
    }

    let base = settings.base_url.trim_end_matches('/');
    let url = format!("{}/speech-to-text", base);

    let boundary = "----------------VoiCyElevenLabsBoundary314159265";
    let mut body = Vec::new();

    body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"model_id\"\r\n\r\n");
    body.extend_from_slice(model_id.as_bytes());
    body.extend_from_slice(b"\r\n");

    if let Some(ref lang) = language_code {
        body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        body.extend_from_slice(b"Content-Disposition: form-data; name=\"language_code\"\r\n\r\n");
        body.extend_from_slice(lang.as_bytes());
        body.extend_from_slice(b"\r\n");
    }

    body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n");
    body.extend_from_slice(b"Content-Type: audio/wav\r\n\r\n");
    body.extend_from_slice(&wav_bytes);
    body.extend_from_slice(b"\r\n");

    body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());

    if cancel_flag.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".into()));
    }

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(settings.timeout_secs))
        .build();

    let resp = agent
        .post(&url)
        .set("xi-api-key", &api_key)
        .set("Content-Type", &format!("multipart/form-data; boundary={}", boundary))
        .send_bytes(&body)
        .map_err(|e| match e {
            ureq::Error::Status(code, r) => {
                let msg = r.into_string().unwrap_or_default();
                (code as u16, msg)
            }
            other => (500, other.to_string()),
        })?;

    let json_resp: Value = resp.into_json().map_err(|e| (500, e.to_string()))?;
    let text = json_resp
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sample_rate_parsing() {
        assert_eq!(parse_sample_rate("pcm_16000"), Ok(16000));
        assert_eq!(parse_sample_rate("pcm_22050"), Ok(22050));
        assert_eq!(parse_sample_rate("pcm_24000"), Ok(24000));
        assert_eq!(parse_sample_rate("pcm_44100"), Ok(44100));
        assert!(parse_sample_rate("mp3").is_err());
    }

    #[test]
    fn test_wav_encoder() {
        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: vec![0, 0, 100, 0],
        };
        let wav = convert_audio_to_wav(&frame).unwrap();
        assert!(wav.starts_with(b"RIFF"));
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
    }

    #[test]
    fn test_settings_default() {
        let settings = ElevenLabsSettings::default();
        assert_eq!(settings.base_url, "https://api.elevenlabs.io/v1");
        assert_eq!(settings.api_key_env, "ELEVENLABS_API_KEY");
        assert_eq!(settings.output_format, "pcm_24000");
    }
}
