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
    adapter_id, align_i16_chunk, connect_adapter_socket, encode_mono_i16_wav, flush_i16_carry,
    parse_adapter_stage, recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState,
    AudioFrame, CoreMsg, SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

const ALLOWED_STAGES: [AdapterStage; 2] = [AdapterStage::STT, AdapterStage::TTS];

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
    let mut encoded = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(b as char);
            }
            _ => encoded.push_str(&format!("%{:02X}", b)),
        }
    }
    encoded
}

fn map_ureq_err(err: ureq::Error) -> (u16, String) {
    match err {
        ureq::Error::Status(code, r) => {
            (code, r.into_string().unwrap_or_else(|_| "HTTP error".into()))
        }
        other => (500, other.to_string()),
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
    let stage = parse_adapter_stage(AdapterStage::STT, &ALLOWED_STAGES);
    let default_name = match stage {
        AdapterStage::STT => "voicy_deepgram_stt",
        AdapterStage::TTS => "voicy_deepgram_tts",
        _ => "voicy_deepgram_adapter",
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

    let settings = Arc::new(Mutex::new(DeepgramSettings::default()));

    loop {
        let core_msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("[voicy_deepgram_adapter] socket read error: {}", e);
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
                if let Some(sett_val) = config.get("settings") {
                    match serde_json::from_value::<DeepgramSettings>(sett_val.clone()) {
                        Ok(parsed) => *settings.lock().unwrap() = parsed,
                        Err(e) => eprintln!("[voicy_deepgram_adapter] invalid settings: {}", e),
                    }
                }
            }
            CoreMsg::RequestAudio { req_id, audio, meta } => {
                if stage != AdapterStage::STT {
                    let mut s = shared.lock().unwrap();
                    s.send(&AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Wrong stage for RequestAudio".to_string(),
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
                let cfg = settings.lock().unwrap().clone();
                let shared_w = Arc::clone(&shared);
                thread::spawn(move || {
                    let model = meta
                        .as_ref()
                        .and_then(|v| v.get("model"))
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&cfg.stt_model)
                        .to_string();
                    let res = execute_stt(&cfg, &audio, &model, &cancel);
                    let mut s = shared_w.lock().unwrap();
                    match res {
                        Ok(text) => s.finish_active(
                            req_id,
                            &cancel,
                            Some(AdapterMsg::ResponseText {
                                req_id,
                                text,
                                meta: Some(json!({"model": model})),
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
            CoreMsg::RequestText { req_id, text, meta } => {
                if stage != AdapterStage::TTS {
                    let mut s = shared.lock().unwrap();
                    s.send(&AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Wrong stage for RequestText".to_string(),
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
                let cfg = settings.lock().unwrap().clone();
                let shared_w = Arc::clone(&shared);
                thread::spawn(move || {
                    let model = meta
                        .as_ref()
                        .and_then(|v| v.get("voice").or_else(|| v.get("model")))
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&cfg.tts_model)
                        .to_string();
                    let res = execute_tts(req_id, &cfg, &text, &model, &cancel, &shared_w);
                    let mut s = shared_w.lock().unwrap();
                    let msg = res.err().map(|(code, message)| AdapterMsg::Error {
                        req_id: Some(req_id),
                        code,
                        message,
                    });
                    s.finish_active(req_id, &cancel, msg);
                });
            }
            CoreMsg::RequestJson { req_id, .. }
            | CoreMsg::RequestAudioStream { req_id, .. } => {
                let mut s = shared.lock().unwrap();
                s.send(&AdapterMsg::Error {
                    req_id: Some(req_id),
                    code: 400,
                    message: "RequestJson not supported".to_string(),
                });
            }
        }
    }

    Ok(())
}

fn require_api_key(env_name: &str) -> Result<String, (u16, String)> {
    match env::var(env_name) {
        Ok(k) if !k.trim().is_empty() => Ok(k.trim().to_string()),
        _ => Err((401, format!("Missing API key in env var {}", env_name))),
    }
}

fn execute_stt(
    cfg: &DeepgramSettings,
    audio: &AudioFrame,
    model: &str,
    cancel: &AtomicBool,
) -> Result<String, (u16, String)> {
    if cancel.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }
    let api_key = require_api_key(&cfg.api_key_env)?;
    let frame = if audio.sample_rate == 0 {
        AudioFrame {
            sample_rate: 16000,
            channels: audio.channels,
            format: audio.format,
            samples: audio.samples.clone(),
        }
    } else {
        audio.clone()
    };
    let wav_bytes = encode_mono_i16_wav(&frame).map_err(|e| (400, e))?;

    let mut url = format!(
        "{}/listen?model={}&smart_format={}&punctuate={}",
        cfg.base_url.trim_end_matches('/'),
        url_encode(model),
        cfg.smart_format,
        cfg.punctuate
    );
    if let Some(ref lang) = cfg.language {
        url.push_str(&format!("&language={}", url_encode(lang)));
    }

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(cfg.timeout_secs.max(1)))
        .build();
    let resp = agent
        .post(&url)
        .set("Authorization", &format!("Token {}", api_key))
        .set("Content-Type", "audio/wav")
        .send_bytes(&wav_bytes)
        .map_err(map_ureq_err)?;

    let body = resp.into_string().map_err(|e| (500, e.to_string()))?;
    let transcript = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| {
            v.pointer("/results/channels/0/alternatives/0/transcript")
                .and_then(|t| t.as_str().map(String::from))
        })
        .unwrap_or_default();
    Ok(transcript)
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
        return Err((499, "Cancelled".to_string()));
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
    req_id: u64,
    cfg: &DeepgramSettings,
    text: &str,
    model: &str,
    cancel: &Arc<AtomicBool>,
    shared: &Arc<Mutex<SharedState>>,
) -> Result<(), (u16, String)> {
    if cancel.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }
    let api_key = require_api_key(&cfg.api_key_env)?;

    if text.trim().is_empty() {
        return send_audio_if_active(
            shared,
            req_id,
            cancel,
            cfg.sample_rate.max(1),
            Vec::new(),
            FLAG_STREAM_END,
        );
    }

    let url = format!(
        "{}/speak?model={}&encoding=linear16&sample_rate={}&container=none",
        cfg.base_url.trim_end_matches('/'),
        url_encode(model),
        cfg.sample_rate.max(1)
    );
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(cfg.timeout_secs.max(1)))
        .build();
    let resp = agent
        .post(&url)
        .set("Authorization", &format!("Token {}", api_key))
        .set("Content-Type", "application/json")
        .send_json(json!({ "text": text }))
        .map_err(map_ureq_err)?;

    let mut reader = resp.into_reader();
    let mut carry: Option<u8> = None;
    let mut chunk_buf = [0u8; 8192];
    let sample_rate = cfg.sample_rate.max(1);

    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err((499, "Cancelled".to_string()));
        }
        match reader.read(&mut chunk_buf) {
            Ok(0) => {
                let tail = flush_i16_carry(&mut carry);
                send_audio_if_active(shared, req_id, cancel, sample_rate, tail, FLAG_STREAM_END)?;
                return Ok(());
            }
            Ok(n) => {
                let data = align_i16_chunk(&mut carry, &chunk_buf[..n]);
                if !data.is_empty() {
                    send_audio_if_active(
                        shared,
                        req_id,
                        cancel,
                        sample_rate,
                        data,
                        FLAG_STREAM_CHUNK,
                    )?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err((500, e.to_string())),
        }
    }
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

    fn temp_sock_path(label: &str) -> std::path::PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "voicy_deepgram_{}_{}_{}.sock",
            label,
            std::process::id(),
            seq
        ))
    }

    #[test]
    fn url_encode_and_defaults() {
        assert_eq!(url_encode("nova-2"), "nova-2");
        assert_eq!(url_encode("hello world!"), "hello%20world%21");
        let cfg = DeepgramSettings::default();
        assert_eq!(cfg.stt_model, "nova-2");
        assert_eq!(cfg.tts_model, "aura-asteria-en");
        assert_eq!(cfg.sample_rate, 24000);
        assert!(cfg.smart_format);
    }

    #[test]
    fn stt_mock_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains("Authorization: Token dg_test_key"));
            assert!(req.contains("Content-Type: audio/wav"));
            let body = json!({
                "results": {
                    "channels": [{
                        "alternatives": [{ "transcript": "hello deepgram" }]
                    }]
                }
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        env::set_var("VOICY_TEST_DEEPGRAM_STT_KEY", "dg_test_key");
        let cfg = DeepgramSettings {
            base_url: format!("http://{}", addr),
            api_key_env: "VOICY_TEST_DEEPGRAM_STT_KEY".to_string(),
            ..Default::default()
        };
        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: vec![0, 0, 10, 0],
        };
        let res = execute_stt(&cfg, &frame, "nova-2", &AtomicBool::new(false)).unwrap();
        assert_eq!(res, "hello deepgram");
        srv.join().unwrap();
    }

    #[test]
    fn tts_does_not_end_stream_on_short_tcp_reads() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).unwrap();
            // Send 3 short chunks separated by small delays (each << 8192 bytes).
            let headers = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 9\r\nConnection: close\r\n\r\n";
            stream.write_all(headers.as_bytes()).unwrap();
            stream.write_all(&[1, 2, 3]).unwrap();
            stream.flush().unwrap();
            thread::sleep(Duration::from_millis(25));
            stream.write_all(&[4, 5, 6]).unwrap();
            stream.flush().unwrap();
            thread::sleep(Duration::from_millis(25));
            stream.write_all(&[7, 8, 9]).unwrap();
            stream.flush().unwrap();
        });

        env::set_var("VOICY_TEST_DEEPGRAM_TTS_KEY", "dg_tts_key");
        let sock = temp_sock_path("tts_short_reads");
        let _ = std::fs::remove_file(&sock);
        let unix_listener = UnixListener::bind(&sock).unwrap();

        let sock_client = sock.clone();
        let client = thread::spawn(move || {
            let stream = connect_adapter_socket_at(&sock_client).unwrap();
            run_client(stream, "dg-tts".to_string(), AdapterStage::TTS).unwrap();
        });

        let (mut server, _) = unix_listener.accept().unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Hello {
                id: "dg-tts".to_string(),
                stage: AdapterStage::TTS,
            }
        );
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::IDLE,
            }
        );

        send_core_msg(
            &mut server,
            &CoreMsg::Init {
                config: json!({
                    "settings": {
                        "base_url": format!("http://{}", addr),
                        "api_key_env": "VOICY_TEST_DEEPGRAM_TTS_KEY",
                        "sample_rate": 24000
                    }
                }),
            },
        )
        .unwrap();
        send_core_msg(
            &mut server,
            &CoreMsg::RequestText {
                req_id: 1,
                text: "stream me".to_string(),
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

        let mut pcm = Vec::new();
        let mut saw_end = false;
        while !saw_end {
            match recv_adapter_msg(&mut server).unwrap().unwrap() {
                AdapterMsg::ResponseAudio { audio, flags, .. } => {
                    pcm.extend_from_slice(&audio.samples);
                    if flags & FLAG_STREAM_END != 0 {
                        saw_end = true;
                    }
                }
                other => panic!("unexpected msg: {:?}", other),
            }
        }
        // All 9 bytes plus 1 zero pad byte from flush_i16_carry must arrive before STREAM_END.
        assert_eq!(pcm, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 0]);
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
                name: "dg-tts".to_string(),
            }
        );
        send_core_msg(&mut server, &CoreMsg::Halt).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::HALT,
            }
        );

        srv.join().unwrap();
        client.join().unwrap();
        let _ = std::fs::remove_file(&sock);
    }
}
