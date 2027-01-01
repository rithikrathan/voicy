use std::env;
use std::io::{self, BufReader, Read};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use voicy_protocol::{
    adapter_id, align_i16_chunk, build_multipart_wav, connect_adapter_socket,
    encode_mono_i16_wav, flush_i16_carry, make_multipart_boundary, parse_adapter_stage,
    recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState, AudioFrame, CoreMsg,
    SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

const ALLOWED_STAGES: [AdapterStage; 2] = [AdapterStage::STT, AdapterStage::TTS];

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
        other => Err((
            400,
            format!("Unsupported non-pcm or invalid format: {}", other),
        )),
    }
}

fn map_ureq_err(err: ureq::Error) -> (u16, String) {
    match err {
        ureq::Error::Status(code, r) => (code, r.into_string().unwrap_or_default()),
        other => (500, other.to_string()),
    }
}

fn require_api_key(env_name: &str) -> Result<String, (u16, String)> {
    match env::var(env_name) {
        Ok(k) if !k.trim().is_empty() => Ok(k.trim().to_string()),
        _ => Err((401, format!("Missing API key in env var {}", env_name))),
    }
}

struct SharedState {
    state: AdapterState,
    writer: UnixStream,
    active_req: Option<(u64, Arc<AtomicBool>)>,
}

impl SharedState {
    fn send(&mut self, msg: &AdapterMsg) {
        let _ = send_adapter_msg(&mut self.writer, msg);
    }

    fn transition(&mut self, next: AdapterState) -> bool {
        if self.state.try_transition(next).is_ok() {
            self.send(&AdapterMsg::StateChanged { state: next });
            true
        } else {
            false
        }
    }

    fn is_active(&self, req_id: u64, cancel: &Arc<AtomicBool>) -> bool {
        match &self.active_req {
            Some((id, active_cancel)) => {
                *id == req_id && Arc::ptr_eq(active_cancel, cancel) && !cancel.load(Ordering::SeqCst)
            }
            None => false,
        }
    }

    fn finish_active(&mut self, req_id: u64, cancel: &Arc<AtomicBool>, msg: Option<AdapterMsg>) {
        if let Some((id, active_cancel)) = &self.active_req {
            if *id == req_id && Arc::ptr_eq(active_cancel, cancel) {
                self.active_req = None;
                if let Some(m) = msg {
                    self.send(&m);
                }
                self.transition(AdapterState::IDLE);
            }
        }
    }

    fn cancel_active(&mut self, req_id: Option<u64>, message: &str) -> bool {
        let matches = match (&self.active_req, req_id) {
            (Some((active_id, _)), Some(target)) => *active_id == target,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if !matches {
            return false;
        }
        if let Some((active_id, cancel)) = self.active_req.take() {
            cancel.store(true, Ordering::SeqCst);
            self.send(&AdapterMsg::Error {
                req_id: Some(active_id),
                code: 499,
                message: message.to_string(),
            });
            self.transition(AdapterState::IDLE);
            return true;
        }
        false
    }
}

fn main() -> io::Result<()> {
    let stage = parse_adapter_stage(AdapterStage::TTS, &ALLOWED_STAGES);
    let default_name = match stage {
        AdapterStage::TTS => "voicy_elevenlabs_tts",
        AdapterStage::STT => "voicy_elevenlabs_stt",
        _ => "voicy_elevenlabs_adapter",
    };
    let name = adapter_id(default_name);
    let stream = connect_adapter_socket()?;
    run_client(stream, name, stage)
}

fn run_client(stream: UnixStream, adapter_name: String, stage: AdapterStage) -> io::Result<()> {
    let writer_stream = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let shared = Arc::new(Mutex::new(SharedState {
        state: AdapterState::LAZY,
        writer: writer_stream,
        active_req: None,
    }));

    {
        let mut s = shared.lock().unwrap();
        send_adapter_msg(
            &mut s.writer,
            &AdapterMsg::Hello {
                id: adapter_name.clone(),
                stage,
            },
        )?;
        s.transition(AdapterState::IDLE);
    }

    let current_settings = Arc::new(Mutex::new(ElevenLabsSettings::default()));

    loop {
        let core_msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("[voicy_elevenlabs_adapter] socket read error: {}", e);
                break;
            }
        };

        match core_msg {
            CoreMsg::Ping => {
                let mut s = shared.lock().unwrap();
                s.send(&AdapterMsg::Pong {
                    name: adapter_name.clone(),
                });
            }
            CoreMsg::Suspend => {
                let mut s = shared.lock().unwrap();
                s.cancel_active(None, "Suspended");
                if s.state == AdapterState::IDLE {
                    s.transition(AdapterState::SUSPEND);
                }
            }
            CoreMsg::Resume => {
                let mut s = shared.lock().unwrap();
                if s.state == AdapterState::SUSPEND {
                    s.transition(AdapterState::IDLE);
                }
            }
            CoreMsg::Halt => {
                let mut s = shared.lock().unwrap();
                if let Some((_, cancel)) = s.active_req.take() {
                    cancel.store(true, Ordering::SeqCst);
                }
                s.transition(AdapterState::HALT);
                break;
            }
            CoreMsg::Cancel { req_id } => {
                let mut s = shared.lock().unwrap();
                s.cancel_active(Some(req_id), "Cancelled");
            }
            CoreMsg::Init { config } => {
                if let Some(settings_val) = config.get("settings") {
                    match serde_json::from_value::<ElevenLabsSettings>(settings_val.clone()) {
                        Ok(settings) => *current_settings.lock().unwrap() = settings,
                        Err(e) => eprintln!("[voicy_elevenlabs_adapter] invalid settings: {}", e),
                    }
                }
            }
            CoreMsg::RequestText { req_id, text, meta } => {
                if stage != AdapterStage::TTS {
                    let mut s = shared.lock().unwrap();
                    s.send(&AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Adapter is configured for STT, not TTS".into(),
                    });
                    continue;
                }
                let cancel = Arc::new(AtomicBool::new(false));
                {
                    let mut s = shared.lock().unwrap();
                    if s.state != AdapterState::IDLE {
                        let cur = s.state;
                        s.send(&AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: 409,
                            message: format!("Adapter not IDLE (state: {:?})", cur),
                        });
                        continue;
                    }
                    s.active_req = Some((req_id, Arc::clone(&cancel)));
                    s.transition(AdapterState::BUSY);
                }
                let settings = current_settings.lock().unwrap().clone();
                let shared_w = Arc::clone(&shared);
                thread::spawn(move || {
                    let res = execute_tts(&settings, &text, meta.as_ref(), &cancel, &shared_w, req_id);
                    let mut s = shared_w.lock().unwrap();
                    let msg = res.err().map(|(code, message)| AdapterMsg::Error {
                        req_id: Some(req_id),
                        code,
                        message,
                    });
                    s.finish_active(req_id, &cancel, msg);
                });
            }
            CoreMsg::RequestAudio { req_id, audio, meta } => {
                if stage != AdapterStage::STT {
                    let mut s = shared.lock().unwrap();
                    s.send(&AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Adapter is configured for TTS, not STT".into(),
                    });
                    continue;
                }
                let cancel = Arc::new(AtomicBool::new(false));
                {
                    let mut s = shared.lock().unwrap();
                    if s.state != AdapterState::IDLE {
                        let cur = s.state;
                        s.send(&AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: 409,
                            message: format!("Adapter not IDLE (state: {:?})", cur),
                        });
                        continue;
                    }
                    s.active_req = Some((req_id, Arc::clone(&cancel)));
                    s.transition(AdapterState::BUSY);
                }
                let settings = current_settings.lock().unwrap().clone();
                let shared_w = Arc::clone(&shared);
                thread::spawn(move || {
                    let model_used = meta
                        .as_ref()
                        .and_then(|m| m.get("model"))
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&settings.stt_model)
                        .to_string();
                    let res = execute_stt(&settings, &audio, meta.as_ref(), &model_used, &cancel);
                    let mut s = shared_w.lock().unwrap();
                    match res {
                        Ok(text) => s.finish_active(
                            req_id,
                            &cancel,
                            Some(AdapterMsg::ResponseText {
                                req_id,
                                text,
                                meta: Some(json!({"model": model_used})),
                                flags: 0,
                            }),
                        ),
                        Err((code, message)) => s.finish_active(
                            req_id,
                            &cancel,
                            Some(AdapterMsg::Error {
                                req_id: Some(req_id),
                                code,
                                message,
                            }),
                        ),
                    }
                });
            }
            CoreMsg::RequestJson { req_id, .. }
            | CoreMsg::RequestAudioStream { req_id, .. } => {
                let mut s = shared.lock().unwrap();
                s.send(&AdapterMsg::Error {
                    req_id: Some(req_id),
                    code: 400,
                    message: "RequestJson not supported by elevenlabs adapter".into(),
                });
            }
        }
    }

    Ok(())
}

fn send_audio_if_active(
    shared: &Arc<Mutex<SharedState>>,
    req_id: u64,
    cancel: &Arc<AtomicBool>,
    sample_rate: u32,
    samples: Vec<u8>,
    flags: u8,
) -> Result<(), (u16, String)> {
    let mut s = shared.lock().unwrap();
    if !s.is_active(req_id, cancel) {
        return Err((499, "Cancelled".into()));
    }
    s.send(&AdapterMsg::ResponseAudio {
        req_id,
        audio: AudioFrame {
            sample_rate,
            channels: 1,
            format: SampleFormat::I16LE,
            samples,
        },
        meta: None,
        flags,
    });
    Ok(())
}

fn execute_tts(
    settings: &ElevenLabsSettings,
    text: &str,
    meta: Option<&Value>,
    cancel: &Arc<AtomicBool>,
    shared: &Arc<Mutex<SharedState>>,
    req_id: u64,
) -> Result<(), (u16, String)> {
    let sample_rate = parse_sample_rate(&settings.output_format)?;

    if text.trim().is_empty() {
        return send_audio_if_active(
            shared,
            req_id,
            cancel,
            sample_rate,
            Vec::new(),
            FLAG_STREAM_END,
        );
    }

    let api_key = require_api_key(&settings.api_key_env)?;
    let voice_id = meta
        .and_then(|m| m.get("voice"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&settings.voice_id);
    let model_id = meta
        .and_then(|m| m.get("model"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&settings.tts_model);

    let url = format!(
        "{}/text-to-speech/{}/stream?output_format={}",
        settings.base_url.trim_end_matches('/'),
        voice_id,
        settings.output_format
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
        .timeout(Duration::from_secs(settings.timeout_secs.max(1)))
        .build();
    let resp = agent
        .post(&url)
        .set("xi-api-key", &api_key)
        .set("Content-Type", "application/json")
        .send_json(body_json)
        .map_err(map_ureq_err)?;

    let mut reader = resp.into_reader();
    let mut buf = [0u8; 8192];
    let mut carry: Option<u8> = None;

    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err((499, "Cancelled".into()));
        }
        match reader.read(&mut buf) {
            Ok(0) => {
                let tail = flush_i16_carry(&mut carry);
                send_audio_if_active(shared, req_id, cancel, sample_rate, tail, FLAG_STREAM_END)?;
                return Ok(());
            }
            Ok(n) => {
                let chunk_bytes = align_i16_chunk(&mut carry, &buf[..n]);
                if !chunk_bytes.is_empty() {
                    send_audio_if_active(
                        shared,
                        req_id,
                        cancel,
                        sample_rate,
                        chunk_bytes,
                        FLAG_STREAM_CHUNK,
                    )?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err((500, e.to_string())),
        }
    }
}

fn execute_stt(
    settings: &ElevenLabsSettings,
    audio_frame: &AudioFrame,
    meta: Option<&Value>,
    model_id: &str,
    cancel: &AtomicBool,
) -> Result<String, (u16, String)> {
    if cancel.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".into()));
    }
    let api_key = require_api_key(&settings.api_key_env)?;
    let wav_bytes = encode_mono_i16_wav(audio_frame).map_err(|e| (400, e))?;

    let language_code = meta
        .and_then(|m| m.get("language"))
        .and_then(|x| x.as_str())
        .map(str::to_string)
        .or_else(|| settings.language.clone());

    let mut fields = vec![("model_id", model_id)];
    if let Some(ref lang) = language_code {
        fields.push(("language_code", lang.as_str()));
    }
    let boundary = make_multipart_boundary("VoicyElevenLabs");
    let body = build_multipart_wav(
        &boundary,
        &fields,
        "file",
        "audio.wav",
        "audio/wav",
        &wav_bytes,
    );

    if cancel.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".into()));
    }

    let url = format!("{}/speech-to-text", settings.base_url.trim_end_matches('/'));
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(settings.timeout_secs.max(1)))
        .build();
    let resp = agent
        .post(&url)
        .set("xi-api-key", &api_key)
        .set(
            "Content-Type",
            &format!("multipart/form-data; boundary={}", boundary),
        )
        .send_bytes(&body)
        .map_err(map_ureq_err)?;

    let json_resp: Value = resp.into_json().map_err(|e| (500, e.to_string()))?;
    Ok(json_resp
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::AtomicU64;
    use voicy_protocol::{connect_adapter_socket_at, recv_adapter_msg, send_core_msg};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn sample_rate_and_defaults() {
        assert_eq!(parse_sample_rate("pcm_16000"), Ok(16000));
        assert_eq!(parse_sample_rate("pcm_22050"), Ok(22050));
        assert_eq!(parse_sample_rate("pcm_24000"), Ok(24000));
        assert_eq!(parse_sample_rate("pcm_44100"), Ok(44100));
        assert!(parse_sample_rate("mp3").is_err());

        let settings = ElevenLabsSettings::default();
        assert_eq!(settings.base_url, "https://api.elevenlabs.io/v1");
        assert_eq!(settings.api_key_env, "ELEVENLABS_API_KEY");
        assert_eq!(settings.output_format, "pcm_24000");
    }

    #[test]
    fn stt_mock_and_pong_uses_adapter_id() {
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = http.local_addr().unwrap();
        let http_thread = thread::spawn(move || {
            let (mut conn, _) = http.accept().unwrap();
            let mut buf = [0u8; 8192];
            let n = conn.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains("POST /speech-to-text"));
            assert!(req.contains("xi-api-key: el_test_key"));
            let body = r#"{"text":"eleven ok"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            conn.write_all(resp.as_bytes()).unwrap();
        });

        env::set_var("VOICY_TEST_ELEVEN_KEY", "el_test_key");
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let sock = std::env::temp_dir().join(format!("voicy_el_{}_{}.sock", std::process::id(), seq));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();

        let sock_client = sock.clone();
        let client = thread::spawn(move || {
            let stream = connect_adapter_socket_at(&sock_client).unwrap();
            run_client(stream, "my-eleven-stt".to_string(), AdapterStage::STT).unwrap();
        });

        let (mut server, _) = listener.accept().unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Hello {
                id: "my-eleven-stt".to_string(),
                stage: AdapterStage::STT,
            }
        );
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::IDLE,
            }
        );
        send_core_msg(&mut server, &CoreMsg::Ping).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Pong {
                name: "my-eleven-stt".to_string(),
            }
        );
        send_core_msg(
            &mut server,
            &CoreMsg::Init {
                config: json!({
                    "settings": {
                        "base_url": format!("http://{}", addr),
                        "api_key_env": "VOICY_TEST_ELEVEN_KEY"
                    }
                }),
            },
        )
        .unwrap();
        send_core_msg(
            &mut server,
            &CoreMsg::RequestAudio {
                req_id: 5,
                audio: AudioFrame {
                    sample_rate: 16000,
                    channels: 1,
                    format: SampleFormat::I16LE,
                    samples: vec![0, 0, 100, 0],
                },
                meta: None,
            },
        )
        .unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::BUSY,
            }
        );
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::ResponseText {
                req_id: 5,
                text: "eleven ok".to_string(),
                meta: Some(json!({"model": "scribe_v1"})),
                flags: 0,
            }
        );
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::IDLE,
            }
        );
        send_core_msg(&mut server, &CoreMsg::Halt).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::HALT,
            }
        );

        http_thread.join().unwrap();
        client.join().unwrap();
        let _ = std::fs::remove_file(&sock);
    }
}
