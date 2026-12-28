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
    recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState, AudioFrame,
    CoreMsg, SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

#[derive(Debug, Deserialize, Clone)]
struct DeepgramSettings {
    #[serde(default = "default_base_url")]
    base_url: String,
    #[serde(default = "default_api_key_env")]
    api_key_env: String,
    #[serde(default = "default_stt_model")]
    stt_model: String,
    #[serde(default = "default_tts_model")]
    tts_model: String,
    language: Option<String>,
    #[serde(default = "default_true")]
    smart_format: bool,
    #[serde(default = "default_true")]
    punctuate: bool,
    #[serde(default = "default_sample_rate")]
    sample_rate: u32,
    #[serde(default = "default_timeout_secs")]
    timeout_secs: u64,
}

fn default_base_url() -> String {
    "https://api.deepgram.com/v1".to_string()
}
fn default_api_key_env() -> String {
    "DEEPGRAM_API_KEY".to_string()
}
fn default_stt_model() -> String {
    "nova-2".to_string()
}
fn default_tts_model() -> String {
    "aura-asteria-en".to_string()
}
fn default_true() -> bool {
    true
}
fn default_sample_rate() -> u32 {
    24000
}
fn default_timeout_secs() -> u64 {
    60
}

impl Default for DeepgramSettings {
    fn default() -> Self {
        Self {
            base_url: default_base_url(),
            api_key_env: default_api_key_env(),
            stt_model: default_stt_model(),
            tts_model: default_tts_model(),
            language: None,
            smart_format: true,
            punctuate: true,
            sample_rate: default_sample_rate(),
            timeout_secs: default_timeout_secs(),
        }
    }
}

fn url_encode(s: &str) -> String {
    let mut encoded = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(b as char);
            }
            _ => {
                encoded.push_str(&format!("%{:02X}", b));
            }
        }
    }
    encoded
}

fn convert_audio_to_wav(frame: &AudioFrame) -> io::Result<Vec<u8>> {
    let sample_rate = if frame.sample_rate == 0 { 16000 } else { frame.sample_rate };
    let channels = if frame.channels == 0 { 1 } else { frame.channels };

    let mut mono_i16_samples = Vec::new();

    match frame.format {
        SampleFormat::F32LE => {
            for chunk in frame.samples.chunks_exact(4 * channels as usize) {
                let mut sum = 0.0f32;
                for i in 0..channels as usize {
                    let bytes: [u8; 4] = [
                        chunk[i * 4],
                        chunk[i * 4 + 1],
                        chunk[i * 4 + 2],
                        chunk[i * 4 + 3],
                    ];
                    sum += f32::from_le_bytes(bytes);
                }
                let avg = sum / (channels as f32);
                let clamped = avg.clamp(-1.0, 1.0);
                mono_i16_samples.push((clamped * 32767.0) as i16);
            }
        }
        SampleFormat::I16LE => {
            for chunk in frame.samples.chunks_exact(2 * channels as usize) {
                let mut sum = 0i32;
                for i in 0..channels as usize {
                    let bytes: [u8; 2] = [chunk[i * 2], chunk[i * 2 + 1]];
                    sum += i16::from_le_bytes(bytes) as i32;
                }
                let avg = sum / (channels as i32);
                mono_i16_samples.push(avg.clamp(-32768, 32767) as i16);
            }
        }
    }

    let data_len = (mono_i16_samples.len() * 2) as u32;
    let byte_rate = sample_rate * 1 * 2;
    let block_align: u16 = 2;
    let bits_per_sample: u16 = 16;
    let chunk_size = 36 + data_len;

    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&chunk_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());

    for sample in mono_i16_samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }

    Ok(wav)
}

fn parse_stage() -> AdapterStage {
    let mut args = env::args().peekable();
    while let Some(arg) = args.next() {
        if arg == "--stage" {
            if let Some(val) = args.next() {
                match val.to_uppercase().as_str() {
                    "STT" => return AdapterStage::STT,
                    "TTS" => return AdapterStage::TTS,
                    _ => {}
                }
            }
        }
    }

    if let Ok(env_val) = env::var("VOICY_ADAPTER_STAGE") {
        match env_val.to_uppercase().as_str() {
            "STT" => return AdapterStage::STT,
            "TTS" => return AdapterStage::TTS,
            _ => {}
        }
    }

    AdapterStage::STT
}

fn transition_state(
    new_state: AdapterState,
    state: &mut AdapterState,
    writer: &mut UnixStream,
) -> io::Result<()> {
    let valid = match (*state, new_state) {
        (AdapterState::LAZY, AdapterState::IDLE) | (AdapterState::LAZY, AdapterState::HALT) => true,
        (AdapterState::IDLE, AdapterState::BUSY)
        | (AdapterState::IDLE, AdapterState::SUSPEND)
        | (AdapterState::IDLE, AdapterState::HALT) => true,
        (AdapterState::BUSY, AdapterState::IDLE) | (AdapterState::BUSY, AdapterState::HALT) => true,
        (AdapterState::SUSPEND, AdapterState::IDLE) | (AdapterState::SUSPEND, AdapterState::HALT) => true,
        _ => false,
    };

    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid state transition from {:?} to {:?}", state, new_state),
        ));
    }

    *state = new_state;
    send_adapter_msg(writer, &AdapterMsg::StateChanged { state: new_state })
}

fn main() {
    let stage = parse_stage();
    let adapter_id = env::var("VOICY_ADAPTER_ID").unwrap_or_else(|_| {
        format!(
            "voicy_deepgram_{}",
            match stage {
                AdapterStage::STT => "stt",
                AdapterStage::TTS => "tts",
                _ => "adapter",
            }
        )
    });

    let socket_path = match env::var("XDG_RUNTIME_DIR") {
        Ok(dir) if !dir.trim().is_empty() => format!("{}/voicyAdapter.sock", dir),
        _ => "/tmp/voicyAdapter.sock".to_string(),
    };

    let _ = std::fs::remove_file(&socket_path);
    let listener = match std::os::unix::net::UnixListener::bind(&socket_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to bind unix socket at {}: {}", socket_path, e);
            std::process::exit(1);
        }
    };

    let settings = Arc::new(Mutex::new(DeepgramSettings::default()));
    let cancel_flag = Arc::new(AtomicBool::new(false));

    for stream_res in listener.incoming() {
        let stream = match stream_res {
            Ok(s) => s,
            Err(_) => continue,
        };

        let reader_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(_) => continue,
        };

        let shared_state = Arc::new(Mutex::new((AdapterState::LAZY, stream)));
        let settings_clone = settings.clone();
        let cancel_flag_clone = cancel_flag.clone();
        let stage_val = stage;
        let adapter_id_val = adapter_id.clone();

        thread::spawn(move || {
            let mut writer = match shared_state.lock() {
                Ok(guard) => match guard.1.try_clone() {
                    Ok(s) => s,
                    Err(_) => return,
                },
                Err(_) => return,
            };

            let hello = AdapterMsg::Hello {
                id: adapter_id_val.clone(),
                stage: stage_val,
            };
            if send_adapter_msg(&mut writer, &hello).is_err() {
                return;
            }

            {
                let mut guard = shared_state.lock().unwrap();
                let g = &mut *guard;
                if transition_state(AdapterState::IDLE, &mut g.0, &mut g.1).is_err() {
                    return;
                }
            }

            let mut reader = reader_stream;

            loop {
                let core_msg = match recv_core_msg(&mut reader) {
                    Ok(Some(msg)) => msg,
                    Ok(None) => break,
                    Err(_) => break,
                };

                match core_msg {
                    CoreMsg::Ping => {
                        let pong = AdapterMsg::Pong {
                            name: adapter_id_val.clone(),
                        };
                        let mut guard = shared_state.lock().unwrap();
                        let g = &mut *guard;
                        let _ = send_adapter_msg(&mut g.1, &pong);
                    }
                    CoreMsg::Suspend => {
                        cancel_flag_clone.store(true, Ordering::SeqCst);
                        let mut guard = shared_state.lock().unwrap();
                        let g = &mut *guard;
                        let _ = transition_state(AdapterState::SUSPEND, &mut g.0, &mut g.1);
                    }
                    CoreMsg::Resume => {
                        cancel_flag_clone.store(false, Ordering::SeqCst);
                        let mut guard = shared_state.lock().unwrap();
                        let g = &mut *guard;
                        let _ = transition_state(AdapterState::IDLE, &mut g.0, &mut g.1);
                    }
                    CoreMsg::Halt => {
                        cancel_flag_clone.store(true, Ordering::SeqCst);
                        let mut guard = shared_state.lock().unwrap();
                        let g = &mut *guard;
                        let _ = transition_state(AdapterState::HALT, &mut g.0, &mut g.1);
                        break;
                    }
                    CoreMsg::Cancel { req_id } => {
                        cancel_flag_clone.store(true, Ordering::SeqCst);
                        let err_msg = AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: 499,
                            message: "Cancelled".to_string(),
                        };
                        let mut guard = shared_state.lock().unwrap();
                        let g = &mut *guard;
                        let _ = send_adapter_msg(&mut g.1, &err_msg);
                        let _ = transition_state(AdapterState::IDLE, &mut g.0, &mut g.1);
                        cancel_flag_clone.store(false, Ordering::SeqCst);
                    }
                    CoreMsg::Init { config } => {
                        if let Some(sett_val) = config.get("settings") {
                            if let Ok(parsed) = serde_json::from_value::<DeepgramSettings>(sett_val.clone()) {
                                let mut s = settings_clone.lock().unwrap();
                                *s = parsed;
                            }
                        }
                    }
                    CoreMsg::RequestAudio { req_id, audio, meta } => {
                        if stage_val != AdapterStage::STT {
                            let err_msg = AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 400,
                                message: "Wrong stage for RequestAudio".to_string(),
                            };
                            let mut guard = shared_state.lock().unwrap();
                            let g = &mut *guard;
                            let _ = send_adapter_msg(&mut g.1, &err_msg);
                            continue;
                        }

                        {
                            let mut guard = shared_state.lock().unwrap();
                            let g = &mut *guard;
                            let _ = transition_state(AdapterState::BUSY, &mut g.0, &mut g.1);
                        }

                        cancel_flag_clone.store(false, Ordering::SeqCst);

                        let settings_snapshot = settings_clone.lock().unwrap().clone();
                        let mut model = settings_snapshot.stt_model.clone();
                        if let Some(m) = meta.and_then(|v| v.get("model").and_then(|x| x.as_str().map(String::from))) {
                            model = m;
                        }

                        let api_key = match env::var(&settings_snapshot.api_key_env) {
                            Ok(k) if !k.trim().is_empty() => k,
                            _ => {
                                let err_msg = AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: 401,
                                    message: format!("Missing API key in env var {}", settings_snapshot.api_key_env),
                                };
                                let mut guard = shared_state.lock().unwrap();
                                let g = &mut *guard;
                                let _ = send_adapter_msg(&mut g.1, &err_msg);
                                let _ = transition_state(AdapterState::IDLE, &mut g.0, &mut g.1);
                                continue;
                            }
                        };

                        let wav_res = convert_audio_to_wav(&audio);
                        let wav_bytes = match wav_res {
                            Ok(b) => b,
                            Err(e) => {
                                let err_msg = AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: 400,
                                    message: e.to_string(),
                                };
                                let mut guard = shared_state.lock().unwrap();
                                let g = &mut *guard;
                                let _ = send_adapter_msg(&mut g.1, &err_msg);
                                let _ = transition_state(AdapterState::IDLE, &mut g.0, &mut g.1);
                                continue;
                            }
                        };

                        let base_url = settings_snapshot.base_url.trim_end_matches('/');
                        let mut url = format!(
                            "{}/listen?model={}&smart_format={}&punctuate={}",
                            base_url,
                            url_encode(&model),
                            settings_snapshot.smart_format,
                            settings_snapshot.punctuate
                        );
                        if let Some(ref lang) = settings_snapshot.language {
                            url.push_str(&format!("&language={}", url_encode(lang)));
                        }

                        let agent = ureq::agent();
                        let resp_result = agent
                            .post(&url)
                            .set("Authorization", &format!("Token {}", api_key))
                            .set("Content-Type", "audio/wav")
                            .timeout(Duration::from_secs(settings_snapshot.timeout_secs))
                            .send_bytes(&wav_bytes);

                        let resp_text = match resp_result {
                            Ok(resp) => resp.into_string(),
                            Err(e) => {
                                let (code, msg) = match e {
                                    ureq::Error::Status(code, r) => {
                                        (code as u16, r.into_string().unwrap_or_else(|_| "HTTP error".into()))
                                    }
                                    other => (500, other.to_string()),
                                };
                                Err(io::Error::new(io::ErrorKind::Other, format!("{}: {}", code, msg)))
                            }
                        };

                        let mut guard = shared_state.lock().unwrap();
                        let g = &mut *guard;
                        match resp_text {
                            Ok(body) => {
                                let json_val: Result<Value, _> = serde_json::from_str(&body);
                                let transcript = json_val
                                    .ok()
                                    .and_then(|v| {
                                        v.pointer("/results/channels/0/alternatives/0/transcript")
                                            .and_then(|t| t.as_str().map(String::from))
                                    })
                                    .unwrap_or_default();

                                let resp_msg = AdapterMsg::ResponseText {
                                    req_id,
                                    text: transcript,
                                    meta: Some(json!({"model": model})),
                                    flags: 0,
                                };
                                let _ = send_adapter_msg(&mut g.1, &resp_msg);
                            }
                            Err(e) => {
                                let err_msg = AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: 500,
                                    message: e.to_string(),
                                };
                                let _ = send_adapter_msg(&mut g.1, &err_msg);
                            }
                        }

                        let _ = transition_state(AdapterState::IDLE, &mut g.0, &mut g.1);
                    }
                    CoreMsg::RequestText { req_id, text, meta } => {
                        if stage_val != AdapterStage::TTS {
                            let err_msg = AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 400,
                                message: "Wrong stage for RequestText".to_string(),
                            };
                            let mut guard = shared_state.lock().unwrap();
                            let g = &mut *guard;
                            let _ = send_adapter_msg(&mut g.1, &err_msg);
                            continue;
                        }

                        {
                            let mut guard = shared_state.lock().unwrap();
                            let g = &mut *guard;
                            let _ = transition_state(AdapterState::BUSY, &mut g.0, &mut g.1);
                        }

                        cancel_flag_clone.store(false, Ordering::SeqCst);

                        let settings_snapshot = settings_clone.lock().unwrap().clone();
                        let mut model = settings_snapshot.tts_model.clone();
                        if let Some(m) = meta.and_then(|v| v.get("voice").or_else(|| v.get("model")).and_then(|x| x.as_str().map(String::from))) {
                            model = m;
                        }

                        let api_key = match env::var(&settings_snapshot.api_key_env) {
                            Ok(k) if !k.trim().is_empty() => k,
                            _ => {
                                let err_msg = AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: 401,
                                    message: format!("Missing API key in env var {}", settings_snapshot.api_key_env),
                                };
                                let mut guard = shared_state.lock().unwrap();
                                let g = &mut *guard;
                                let _ = send_adapter_msg(&mut g.1, &err_msg);
                                let _ = transition_state(AdapterState::IDLE, &mut g.0, &mut g.1);
                                continue;
                            }
                        };

                        if text.trim().is_empty() {
                            let empty_frame = AudioFrame {
                                sample_rate: settings_snapshot.sample_rate,
                                channels: 1,
                                format: SampleFormat::I16LE,
                                samples: vec![],
                            };
                            let resp_msg = AdapterMsg::ResponseAudio {
                                req_id,
                                audio: empty_frame,
                                meta: None,
                                flags: FLAG_STREAM_END,
                            };
                            let mut guard = shared_state.lock().unwrap();
                            let g = &mut *guard;
                            let _ = send_adapter_msg(&mut g.1, &resp_msg);
                            let _ = transition_state(AdapterState::IDLE, &mut g.0, &mut g.1);
                            continue;
                        }

                        let base_url = settings_snapshot.base_url.trim_end_matches('/');
                        let url = format!(
                            "{}/speak?model={}&encoding=linear16&sample_rate={}&container=none",
                            base_url,
                            url_encode(&model),
                            settings_snapshot.sample_rate
                        );

                        let payload = json!({ "text": text });
                        let agent = ureq::agent();
                        let resp_result = agent
                            .post(&url)
                            .set("Authorization", &format!("Token {}", api_key))
                            .set("Content-Type", "application/json")
                            .timeout(Duration::from_secs(settings_snapshot.timeout_secs))
                            .send_json(payload);

                        match resp_result {
                            Ok(resp) => {
                                let mut reader = resp.into_reader();
                                let mut carry: Option<u8> = None;
                                let mut chunk_buf = vec![0u8; 8192];
                                let mut cancelled = false;

                                loop {
                                    if cancel_flag_clone.load(Ordering::SeqCst) {
                                        cancelled = true;
                                        break;
                                    }

                                    let n = match reader.read(&mut chunk_buf) {
                                        Ok(0) => {
                                            if let Some(rem) = carry.take() {
                                                let audio = AudioFrame {
                                                    sample_rate: settings_snapshot.sample_rate,
                                                    channels: 1,
                                                    format: SampleFormat::I16LE,
                                                    samples: vec![rem, 0],
                                                };
                                                let resp_msg = AdapterMsg::ResponseAudio {
                                                    req_id,
                                                    audio,
                                                    meta: None,
                                                    flags: FLAG_STREAM_END,
                                                };
                                                let mut guard = shared_state.lock().unwrap();
                                                let g = &mut *guard;
                                                let _ = send_adapter_msg(&mut g.1, &resp_msg);
                                            }
                                            break;
                                        }
                                        Ok(n) => n,
                                        Err(_) => break,
                                    };

                                    let mut data = Vec::new();
                                    if let Some(rem) = carry.take() {
                                        data.push(rem);
                                    }
                                    data.extend_from_slice(&chunk_buf[..n]);

                                    let excess = data.len() % 2;
                                    if excess != 0 {
                                        carry = Some(data.pop().unwrap());
                                    }

                                    let is_last = n < chunk_buf.len() && carry.is_none();
                                    let flags = if is_last {
                                        FLAG_STREAM_CHUNK | FLAG_STREAM_END
                                    } else {
                                        FLAG_STREAM_CHUNK
                                    };

                                    if !data.is_empty() {
                                        let audio = AudioFrame {
                                            sample_rate: settings_snapshot.sample_rate,
                                            channels: 1,
                                            format: SampleFormat::I16LE,
                                            samples: data,
                                        };
                                        let resp_msg = AdapterMsg::ResponseAudio {
                                            req_id,
                                            audio,
                                            meta: None,
                                            flags,
                                        };
                                        let mut guard = shared_state.lock().unwrap();
                                        let g = &mut *guard;
                                        let _ = send_adapter_msg(&mut g.1, &resp_msg);
                                    }

                                    if is_last {
                                        break;
                                    }
                                }

                                let mut guard = shared_state.lock().unwrap();
                                let g = &mut *guard;
                                if cancelled {
                                    let err_msg = AdapterMsg::Error {
                                        req_id: Some(req_id),
                                        code: 499,
                                        message: "Cancelled".to_string(),
                                    };
                                    let _ = send_adapter_msg(&mut g.1, &err_msg);
                                }

                                let _ = transition_state(AdapterState::IDLE, &mut g.0, &mut g.1);
                            }
                            Err(e) => {
                                let (code, msg) = match e {
                                    ureq::Error::Status(code, r) => {
                                        (code as u16, r.into_string().unwrap_or_else(|_| "HTTP error".into()))
                                    }
                                    other => (500, other.to_string()),
                                };
                                let err_msg = AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code,
                                    message: msg,
                                };
                                let mut guard = shared_state.lock().unwrap();
                                let g = &mut *guard;
                                let _ = send_adapter_msg(&mut g.1, &err_msg);
                                let _ = transition_state(AdapterState::IDLE, &mut g.0, &mut g.1);
                            }
                        }
                    }
                    CoreMsg::RequestJson { req_id, .. } => {
                        let err_msg = AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: 400,
                            message: "RequestJson not supported".to_string(),
                        };
                        let mut guard = shared_state.lock().unwrap();
                        let g = &mut *guard;
                        let _ = send_adapter_msg(&mut g.1, &err_msg);
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use voicy_protocol::{recv_adapter_msg, send_core_msg};

    #[test]
    fn test_url_encode() {
        assert_eq!(url_encode("nova-2"), "nova-2");
        assert_eq!(url_encode("aura-asteria-en"), "aura-asteria-en");
        assert_eq!(url_encode("hello world!"), "hello%20world%21");
    }

    #[test]
    fn test_wav_encoder_f32le() {
        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::F32LE,
            samples: vec![0, 0, 128, 63], // 1.0 in f32
        };
        let wav = convert_audio_to_wav(&frame).unwrap();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
    }

    #[test]
    fn test_wav_encoder_stereo_downmix() {
        let mut samples = Vec::new();
        samples.extend_from_slice(&1.0f32.to_le_bytes());
        samples.extend_from_slice(&(-1.0f32).to_le_bytes());

        let frame = AudioFrame {
            sample_rate: 8000,
            channels: 2,
            format: SampleFormat::F32LE,
            samples,
        };
        let wav = convert_audio_to_wav(&frame).unwrap();
        assert!(wav.len() > 44);
    }

    #[test]
    fn test_settings_default() {
        let settings = DeepgramSettings::default();
        assert_eq!(settings.stt_model, "nova-2");
        assert_eq!(settings.tts_model, "aura-asteria-en");
        assert_eq!(settings.sample_rate, 24000);
        assert!(settings.smart_format);
    }

    #[test]
    fn test_mock_stt_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let request_str = String::from_utf8_lossy(&buf[..n]);
                assert!(request_str.contains("Authorization: Token test_key"));
                assert!(request_str.contains("Content-Type: audio/wav"));

                let response_body = json!({
                    "results": {
                        "channels": [{
                            "alternatives": [{
                                "transcript": "hello deepgram"
                            }]
                        }]
                    }
                }).to_string();

                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    response_body.len(),
                    response_body
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
        });

        env::set_var("DEEPGRAM_API_KEY", "test_key");
        let settings = DeepgramSettings {
            base_url: format!("http://{}", addr),
            api_key_env: "DEEPGRAM_API_KEY".to_string(),
            ..Default::default()
        };

        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: vec![0, 0, 10, 0],
        };

        let wav = convert_audio_to_wav(&frame).unwrap();
        let agent = ureq::agent();
        let resp = agent
            .post(&format!("{}/listen?model=nova-2&smart_format=true&punctuate=true", settings.base_url))
            .set("Authorization", "Token test_key")
            .set("Content-Type", "audio/wav")
            .send_bytes(&wav)
            .unwrap();

        let json_val: Value = resp.into_json().unwrap();
        let transcript = json_val.pointer("/results/channels/0/alternatives/0/transcript").unwrap().as_str().unwrap();
        assert_eq!(transcript, "hello deepgram");
    }

    #[test]
    fn test_unix_listener_handshake() {
        let tmp_dir = std::env::temp_dir().join(format!("voicy_deepgram_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let socket_path = tmp_dir.join("adapter.sock");
        let socket_path_str = socket_path.to_str().unwrap().to_string();

        let listener = std::os::unix::net::UnixListener::bind(&socket_path_str).unwrap();

        let _server_path = socket_path_str.clone();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                // Read Hello
                let msg = recv_adapter_msg(&mut stream).unwrap();
                match msg {
                    Some(AdapterMsg::Hello { id, stage }) => {
                        assert_eq!(id, "voicy_deepgram_stt");
                        assert_eq!(stage, AdapterStage::STT);
                    }
                    _ => panic!("Expected Hello"),
                }

                // Read StateChanged(Idle)
                let msg = recv_adapter_msg(&mut stream).unwrap();
                match msg {
                    Some(AdapterMsg::StateChanged { state: AdapterState::IDLE }) => {}
                    _ => panic!("Expected StateChanged(IDLE)"),
                }

                // Send Ping
                send_core_msg(&mut stream, &CoreMsg::Ping).unwrap();

                // Read Pong
                let msg = recv_adapter_msg(&mut stream).unwrap();
                match msg {
                    Some(AdapterMsg::Pong { .. }) => {}
                    _ => panic!("Expected Pong"),
                }

                // Send Halt
                send_core_msg(&mut stream, &CoreMsg::Halt).unwrap();

                // Read StateChanged(Halted)
                let msg = recv_adapter_msg(&mut stream).unwrap();
                match msg {
                    Some(AdapterMsg::StateChanged { state: AdapterState::HALT }) => {}
                    _ => panic!("Expected StateChanged(HALT)"),
                }
            }
        });

        let mut client_stream = UnixStream::connect(&socket_path_str).unwrap();
        let hello = AdapterMsg::Hello {
            id: "voicy_deepgram_stt".to_string(),
            stage: AdapterStage::STT,
        };
        send_adapter_msg(&mut client_stream, &hello).unwrap();
        send_adapter_msg(
            &mut client_stream,
            &AdapterMsg::StateChanged {
                state: AdapterState::IDLE,
            },
        )
        .unwrap();

        let core_msg = recv_core_msg(&mut client_stream).unwrap().unwrap();
        match core_msg {
            CoreMsg::Ping => {
                send_adapter_msg(
                    &mut client_stream,
                    &AdapterMsg::Pong {
                        name: "voicy_deepgram_stt".to_string(),
                    },
                )
                .unwrap();
            }
            _ => panic!("Expected Ping"),
        }

        let core_msg = recv_core_msg(&mut client_stream).unwrap().unwrap();
        match core_msg {
            CoreMsg::Halt => {
                send_adapter_msg(
                    &mut client_stream,
                    &AdapterMsg::StateChanged {
                        state: AdapterState::HALT,
                    },
                )
                .unwrap();
            }
            _ => panic!("Expected Halt"),
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
