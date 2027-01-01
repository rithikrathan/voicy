use std::collections::HashMap;
use std::env;
use std::io::{self, BufReader, Read};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use voicy_protocol::{
    adapter_id, align_i16_chunk, build_multipart_wav, connect_adapter_socket,
    encode_mono_i16_wav, flush_i16_carry, make_multipart_boundary, parse_adapter_stage,
    parse_wav_header, recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState,
    AudioFrame, CoreMsg, SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

const ALLOWED_STAGES: [AdapterStage; 4] = [
    AdapterStage::STT,
    AdapterStage::TTS,
    AdapterStage::TextPreprocess,
    AdapterStage::TextPostprocess,
];

const MAX_WAV_HEADER_BYTES: usize = 64 * 1024;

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
    let adapter_name = adapter_id("voicy_openai_compat_adapter");
    let stage = parse_adapter_stage(AdapterStage::TTS, &ALLOWED_STAGES);
    let stream = connect_adapter_socket()?;
    run_client(stream, adapter_name, stage)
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

    let settings_store = Arc::new(Mutex::new(OpenAiCompatSettings::default()));

    loop {
        let core_msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) => {
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                eprintln!("[voicy_openai_compat_adapter] socket read error: {}", e);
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
            CoreMsg::Init { config } => {
                let mut cfg = settings_store.lock().unwrap();
                if let Some(settings_val) = config.get("settings") {
                    match serde_json::from_value::<OpenAiCompatSettings>(settings_val.clone()) {
                        Ok(parsed) => *cfg = parsed,
                        Err(e) => {
                            eprintln!("[voicy_openai_compat_adapter] invalid settings: {}", e);
                        }
                    }
                }
                if let Some(m_str) = config.get("models").and_then(|v| v.as_str()) {
                    if !m_str.trim().is_empty() {
                        cfg.model = Some(m_str.to_string());
                    }
                }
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
            CoreMsg::RequestAudio { req_id, audio, meta } => {
                if stage != AdapterStage::STT {
                    let mut s = shared.lock().unwrap();
                    s.send(&AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: format!("Stage is {:?}, expected STT", stage),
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
                let settings = settings_store.lock().unwrap().clone();
                let shared_w = Arc::clone(&shared);
                thread::spawn(move || {
                    let model_name = resolve_model(&settings, meta.as_ref(), "whisper-1");
                    let res = execute_stt(&settings, &audio, meta.as_ref(), &cancel);
                    let mut s = shared_w.lock().unwrap();
                    match res {
                        Ok(text) => {
                            s.finish_active(
                                req_id,
                                &cancel,
                                Some(AdapterMsg::ResponseText {
                                    req_id,
                                    text,
                                    meta: Some(json!({"model": model_name})),
                                    flags: 0,
                                }),
                            );
                        }
                        Err((code, message)) => {
                            s.finish_active(
                                req_id,
                                &cancel,
                                Some(AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code,
                                    message,
                                }),
                            );
                        }
                    }
                });
            }
            CoreMsg::RequestText { req_id, text, meta } => {
                if stage == AdapterStage::STT {
                    let mut s = shared.lock().unwrap();
                    s.send(&AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Stage is STT, expected RequestAudio".to_string(),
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
                let settings = settings_store.lock().unwrap().clone();
                let shared_w = Arc::clone(&shared);
                thread::spawn(move || match stage {
                    AdapterStage::TTS => {
                        let res = execute_tts(
                            req_id,
                            &settings,
                            &text,
                            meta.as_ref(),
                            &cancel,
                            &shared_w,
                        );
                        let mut s = shared_w.lock().unwrap();
                        let msg = res.err().map(|(code, message)| AdapterMsg::Error {
                            req_id: Some(req_id),
                            code,
                            message,
                        });
                        s.finish_active(req_id, &cancel, msg);
                    }
                    AdapterStage::TextPreprocess | AdapterStage::TextPostprocess => {
                        let model_name = resolve_model(&settings, meta.as_ref(), "gpt-4o-mini");
                        let res = execute_chat_completion(
                            &settings,
                            stage,
                            &text,
                            meta.as_ref(),
                            &cancel,
                        );
                        let mut s = shared_w.lock().unwrap();
                        match res {
                            Ok(res_text) => {
                                s.finish_active(
                                    req_id,
                                    &cancel,
                                    Some(AdapterMsg::ResponseText {
                                        req_id,
                                        text: res_text,
                                        meta: Some(json!({
                                            "model": model_name,
                                            "stage": format!("{:?}", stage),
                                        })),
                                        flags: 0,
                                    }),
                                );
                            }
                            Err((code, message)) => {
                                s.finish_active(
                                    req_id,
                                    &cancel,
                                    Some(AdapterMsg::Error {
                                        req_id: Some(req_id),
                                        code,
                                        message,
                                    }),
                                );
                            }
                        }
                    }
                    _ => unreachable!(),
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

fn resolve_model(settings: &OpenAiCompatSettings, meta: Option<&Value>, fallback: &str) -> String {
    if let Some(m) = meta
        .and_then(|v| v.get("model"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return m.to_string();
    }
    settings
        .model
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn build_agent(settings: &OpenAiCompatSettings) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(settings.timeout_secs.max(1)))
        .build()
}

fn apply_headers(mut req: ureq::Request, settings: &OpenAiCompatSettings) -> ureq::Request {
    if let Some(env_name) = &settings.api_key_env {
        if !env_name.is_empty() {
            if let Ok(key) = env::var(env_name) {
                let trimmed = key.trim();
                if !trimmed.is_empty() {
                    req = req.set("Authorization", &format!("Bearer {}", trimmed));
                }
            }
        }
    }
    for (k, v) in &settings.extra_headers {
        req = req.set(k, v);
    }
    req
}

fn map_ureq_err(err: ureq::Error) -> (u16, String) {
    match err {
        ureq::Error::Status(code, resp) => (code, resp.into_string().unwrap_or_default()),
        other => (500, other.to_string()),
    }
}

fn execute_stt(
    settings: &OpenAiCompatSettings,
    audio: &AudioFrame,
    meta: Option<&Value>,
    cancel_flag: &AtomicBool,
) -> Result<String, (u16, String)> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }

    let frame = if audio.sample_rate == 0 {
        AudioFrame {
            sample_rate: settings.sample_rate.max(1),
            channels: audio.channels,
            format: audio.format,
            samples: audio.samples.clone(),
        }
    } else {
        audio.clone()
    };
    let wav_bytes = encode_mono_i16_wav(&frame).map_err(|e| (400, e))?;
    let model = resolve_model(settings, meta, "whisper-1");

    let url = format!("{}/audio/transcriptions", settings.base_url.trim_end_matches('/'));

    let mut fields = vec![("model", model.as_str())];
    if let Some(lang) = &settings.language {
        fields.push(("language", lang.as_str()));
    }
    if let Some(prompt) = &settings.prompt {
        fields.push(("prompt", prompt.as_str()));
    }
    fields.push(("response_format", "json"));

    let boundary = make_multipart_boundary("VoicyOpenAI");
    let multipart = build_multipart_wav(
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

    let req = apply_headers(
        build_agent(settings)
            .post(&url)
            .set("Content-Type", &format!("multipart/form-data; boundary={}", boundary)),
        settings,
    );

    let resp = req.send_bytes(&multipart).map_err(map_ureq_err)?;
    let status = resp.status();
    let body_str = resp.into_string().unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err((status, body_str));
    }
    if let Ok(json_val) = serde_json::from_str::<Value>(&body_str) {
        if let Some(t) = json_val.get("text").and_then(|v| v.as_str()) {
            return Ok(t.to_string());
        }
    }
    Ok(body_str)
}

fn read_wav_header_streaming<R: Read>(
    reader: &mut R,
    fallback_rate: u32,
    cancel_flag: &AtomicBool,
) -> Result<(u32, u16, Vec<u8>), (u16, String)> {
    let mut header_buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 512];

    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err((499, "Cancelled".to_string()));
        }
        let n = match reader.read(&mut tmp) {
            Ok(0) => {
                // Stream ended before a full WAV header was found; treat as raw PCM.
                return Ok((fallback_rate, 1, header_buf));
            }
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err((500, e.to_string())),
        };
        header_buf.extend_from_slice(&tmp[..n]);

        if header_buf.len() >= 12 && (&header_buf[..4] != b"RIFF" || &header_buf[8..12] != b"WAVE")
        {
            return Ok((fallback_rate, 1, header_buf));
        }

        if let Ok(hdr) = parse_wav_header(&header_buf) {
            let pcm = header_buf[hdr.data_offset..].to_vec();
            return Ok((hdr.sample_rate.max(1), hdr.channels.max(1), pcm));
        }

        if header_buf.len() >= MAX_WAV_HEADER_BYTES {
            return Err((502, "WAV header exceeded maximum supported size".to_string()));
        }
    }
}

fn send_audio_if_active(
    shared: &Arc<Mutex<SharedState>>,
    req_id: u64,
    cancel_flag: &Arc<AtomicBool>,
    sample_rate: u32,
    channels: u16,
    samples: Vec<u8>,
    flags: u8,
) -> Result<(), (u16, String)> {
    let mut s = shared.lock().unwrap();
    if !s.is_active(req_id, cancel_flag) {
        return Err((499, "Cancelled".to_string()));
    }
    s.send(&AdapterMsg::ResponseAudio {
        req_id,
        audio: AudioFrame {
            sample_rate,
            channels,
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
    settings: &OpenAiCompatSettings,
    text: &str,
    meta: Option<&Value>,
    cancel_flag: &Arc<AtomicBool>,
    shared: &Arc<Mutex<SharedState>>,
) -> Result<(), (u16, String)> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }

    let trimmed_text = text.trim();
    if trimmed_text.is_empty() {
        return send_audio_if_active(
            shared,
            req_id,
            cancel_flag,
            settings.sample_rate,
            1,
            Vec::new(),
            FLAG_STREAM_END,
        );
    }

    let model = resolve_model(settings, meta, "gpt-4o-mini-tts");
    let voice = meta
        .and_then(|v| v.get("voice"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&settings.voice);

    let url = format!("{}/audio/speech", settings.base_url.trim_end_matches('/'));
    let mut payload = json!({
        "model": model,
        "input": trimmed_text,
        "voice": voice,
        "response_format": settings.response_format,
    });
    if let Some(speed) = settings.speed {
        payload["speed"] = json!(speed);
    }

    let req = apply_headers(
        build_agent(settings)
            .post(&url)
            .set("Content-Type", "application/json"),
        settings,
    );
    let resp = req.send_json(payload).map_err(map_ureq_err)?;
    let status = resp.status();
    if !(200..300).contains(&status) {
        return Err((status, resp.into_string().unwrap_or_default()));
    }

    let mut reader = resp.into_reader();
    let is_wav = settings.response_format.eq_ignore_ascii_case("wav");
    let mut sample_rate = settings.sample_rate.max(1);
    let mut channels = 1u16;
    let mut carry: Option<u8> = None;

    if is_wav {
        let (sr, ch, initial_pcm) = read_wav_header_streaming(&mut reader, sample_rate, cancel_flag)?;
        sample_rate = sr;
        channels = ch;
        let aligned = align_i16_chunk(&mut carry, &initial_pcm);
        if !aligned.is_empty() {
            send_audio_if_active(
                shared,
                req_id,
                cancel_flag,
                sample_rate,
                channels,
                aligned,
                FLAG_STREAM_CHUNK,
            )?;
        }
    }

    let mut chunk_buf = [0u8; 8192];
    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err((499, "Cancelled".to_string()));
        }
        match reader.read(&mut chunk_buf) {
            Ok(0) => {
                let tail = flush_i16_carry(&mut carry);
                send_audio_if_active(
                    shared,
                    req_id,
                    cancel_flag,
                    sample_rate,
                    channels,
                    tail,
                    FLAG_STREAM_END,
                )?;
                return Ok(());
            }
            Ok(n) => {
                let aligned = align_i16_chunk(&mut carry, &chunk_buf[..n]);
                if !aligned.is_empty() {
                    send_audio_if_active(
                        shared,
                        req_id,
                        cancel_flag,
                        sample_rate,
                        channels,
                        aligned,
                        FLAG_STREAM_CHUNK,
                    )?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err((500, e.to_string())),
        }
    }
}

fn execute_chat_completion(
    settings: &OpenAiCompatSettings,
    stage: AdapterStage,
    text: &str,
    meta: Option<&Value>,
    cancel_flag: &AtomicBool,
) -> Result<String, (u16, String)> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Err((499, "Cancelled".to_string()));
    }

    let model = resolve_model(settings, meta, "gpt-4o-mini");
    let default_system = match stage {
        AdapterStage::TextPostprocess => {
            "You are a text post-processor. Clean up dictated text, grammar, and punctuation without adding commentary or preamble."
        }
        AdapterStage::TextPreprocess => {
            "You are a text pre-processor. Strip markdown formatting and code fences into concise speakable prose without commentary."
        }
        _ => "You are a helpful assistant.",
    };
    let system_prompt = settings.system_prompt.as_deref().unwrap_or(default_system);
    let url = format!("{}/chat/completions", settings.base_url.trim_end_matches('/'));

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

    let req = apply_headers(
        build_agent(settings)
            .post(&url)
            .set("Content-Type", "application/json"),
        settings,
    );
    let resp = req.send_json(payload).map_err(map_ureq_err)?;
    let status = resp.status();
    let body_str = resp.into_string().unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err((status, body_str));
    }
    if let Ok(json_val) = serde_json::from_str::<Value>(&body_str) {
        if let Some(content) = json_val
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
        {
            return Ok(content.trim().to_string());
        }
    }
    Ok(body_str.trim().to_string())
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
        std::env::temp_dir().join(format!("voicy_oai_{}_{}_{}.sock", label, std::process::id(), seq))
    }

    fn spawn_mock_http(
        handler: impl Fn(String) -> (&'static str, Vec<u8>) + Send + 'static,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (ct, body) = handler(req);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    ct,
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        (format!("http://{}", addr), handle)
    }

    #[test]
    fn stt_and_chat_http_mocks() {
        let (stt_url, h1) = spawn_mock_http(|req| {
            assert!(req.contains("POST /audio/transcriptions"));
            assert!(req.contains("multipart/form-data"));
            assert!(req.contains("Authorization: Bearer oai-test-key"));
            (
                "application/json",
                br#"{"text": "hello world"}"#.to_vec(),
            )
        });
        env::set_var("VOICY_TEST_OAI_KEY", "oai-test-key");
        let stt_settings = OpenAiCompatSettings {
            base_url: stt_url,
            api_key_env: Some("VOICY_TEST_OAI_KEY".to_string()),
            ..Default::default()
        };
        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: vec![0, 0, 10, 0],
        };
        assert_eq!(
            execute_stt(&stt_settings, &frame, None, &AtomicBool::new(false)).unwrap(),
            "hello world"
        );
        h1.join().unwrap();

        let (chat_url, h2) = spawn_mock_http(|req| {
            assert!(req.contains("POST /chat/completions"));
            (
                "application/json",
                br#"{"choices":[{"message":{"content":"clean text"}}]}"#.to_vec(),
            )
        });
        let chat_settings = OpenAiCompatSettings {
            base_url: chat_url,
            api_key_env: None,
            ..Default::default()
        };
        assert_eq!(
            execute_chat_completion(
                &chat_settings,
                AdapterStage::TextPostprocess,
                "uh clean text",
                None,
                &AtomicBool::new(false)
            )
            .unwrap(),
            "clean text"
        );
        h2.join().unwrap();
    }

    #[test]
    fn streaming_wav_header_handles_split_reads() {
        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: vec![1, 2, 3, 4, 5, 6],
        };
        let wav = encode_mono_i16_wav(&frame).unwrap();

        struct TrickleReader {
            data: Vec<u8>,
            pos: usize,
        }
        impl Read for TrickleReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                let take = buf.len().min(3).min(self.data.len() - self.pos);
                buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
                self.pos += take;
                Ok(take)
            }
        }

        let mut reader = TrickleReader {
            data: wav,
            pos: 0,
        };
        let (sr, ch, mut pcm) =
            read_wav_header_streaming(&mut reader, 24000, &AtomicBool::new(false)).unwrap();
        reader.read_to_end(&mut pcm).unwrap();
        assert_eq!(sr, 16000);
        assert_eq!(ch, 1);
        assert_eq!(pcm, vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn client_handshake_tts_mock_and_suspend_transitions() {
        let wav = encode_mono_i16_wav(&AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: vec![0, 0, 1, 0, 2, 0],
        })
        .unwrap();
        let (tts_url, http_handle) = spawn_mock_http(move |req| {
            assert!(req.contains("POST /audio/speech"));
            ("audio/wav", wav.clone())
        });

        let sock = temp_sock_path("handshake");
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();

        let sock_client = sock.clone();
        let client = thread::spawn(move || {
            let stream = connect_adapter_socket_at(&sock_client).unwrap();
            run_client(stream, "oai-test".to_string(), AdapterStage::TTS).unwrap();
        });

        let (mut server, _) = listener.accept().unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Hello {
                id: "oai-test".to_string(),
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
                        "base_url": tts_url,
                        "api_key_env": null,
                        "response_format": "wav",
                        "sample_rate": 24000
                    }
                }),
            },
        )
        .unwrap();
        send_core_msg(&mut server, &CoreMsg::Ping).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Pong {
                name: "oai-test".to_string(),
            }
        );

        send_core_msg(
            &mut server,
            &CoreMsg::RequestText {
                req_id: 7,
                text: "hi".to_string(),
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
        let mut received_pcm = Vec::new();
        loop {
            match recv_adapter_msg(&mut server).unwrap().unwrap() {
                AdapterMsg::ResponseAudio { audio, flags, .. } => {
                    assert_eq!(audio.sample_rate, 16000);
                    received_pcm.extend_from_slice(&audio.samples);
                    if flags & FLAG_STREAM_END != 0 {
                        break;
                    }
                }
                other => panic!("unexpected msg: {:?}", other),
            }
        }
        assert_eq!(received_pcm, vec![0, 0, 1, 0, 2, 0]);
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::IDLE,
            }
        );

        send_core_msg(&mut server, &CoreMsg::Suspend).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::SUSPEND,
            }
        );
        send_core_msg(&mut server, &CoreMsg::Resume).unwrap();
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

        client.join().unwrap();
        http_handle.join().unwrap();
        let _ = std::fs::remove_file(&sock);
    }

    #[test]
    fn suspend_and_cancel_during_active_http_never_emit_busy_to_suspend() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let release = Arc::new(AtomicBool::new(false));
        let release_srv = Arc::clone(&release);
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
        let http_handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = accepted_tx.send(());
                while !release_srv.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(10));
                }
                let body = b"\x00\x00\x01\x00";
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
            }
        });

        let sock = temp_sock_path("suspend_busy");
        let _ = std::fs::remove_file(&sock);
        let unix_listener = UnixListener::bind(&sock).unwrap();
        let sock_client = sock.clone();
        let client = thread::spawn(move || {
            let stream = connect_adapter_socket_at(&sock_client).unwrap();
            run_client(stream, "oai-cancel".to_string(), AdapterStage::TTS).unwrap();
        });

        let (mut server, _) = unix_listener.accept().unwrap();
        let _ = recv_adapter_msg(&mut server).unwrap().unwrap(); // Hello
        let _ = recv_adapter_msg(&mut server).unwrap().unwrap(); // IDLE
        send_core_msg(
            &mut server,
            &CoreMsg::Init {
                config: json!({
                    "settings": {
                        "base_url": format!("http://{}", addr),
                        "api_key_env": null,
                        "response_format": "pcm",
                        "timeout_secs": 5
                    }
                }),
            },
        )
        .unwrap();
        send_core_msg(
            &mut server,
            &CoreMsg::RequestText {
                req_id: 99,
                text: "slow".to_string(),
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

        // Wait until the HTTP request is genuinely in-flight before sending Suspend.
        accepted_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("mock HTTP server never received request");

        send_core_msg(&mut server, &CoreMsg::Suspend).unwrap();
        assert!(matches!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Error {
                req_id: Some(99),
                code: 499,
                ..
            }
        ));
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::IDLE,
            }
        );
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::SUSPEND,
            }
        );

        // Release HTTP server and verify the worker emits zero duplicate errors or state changes.
        release.store(true, Ordering::SeqCst);
        http_handle.join().unwrap();

        send_core_msg(&mut server, &CoreMsg::Ping).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Pong {
                name: "oai-cancel".to_string(),
            }
        );
        send_core_msg(&mut server, &CoreMsg::Halt).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::HALT,
            }
        );
        client.join().unwrap();
        let _ = std::fs::remove_file(&sock);
    }
}
