use std::env;
use std::fs;
use std::io::{self, BufReader, Read};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use voicy_protocol::{
    adapter_id, align_i16_chunk, connect_adapter_socket, flush_i16_carry, parse_wav_header,
    recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState, AudioFrame, CoreMsg,
    SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

#[derive(Clone, Debug)]
struct AdapterConfig {
    mode: String, // "server" or "cli"
    server_bin: String,
    cli_bin: String,
    model_dir: String,
    backbone: Option<String>,
    zac: Option<String>,
    device: String,
    port: u16,
    default_voice: Option<String>,
    reference_audio_path: Option<String>,
    sample_rate: u32,
    timeout_secs: u64,
    startup_timeout_secs: u64,
    preload: bool,
}

impl AdapterConfig {
    fn from_settings(settings: &Value) -> Self {
        let mode = settings
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("server")
            .to_string();
        let server_bin = settings
            .get("server_bin")
            .and_then(|v| v.as_str())
            .unwrap_or("zonos3-server")
            .to_string();
        let cli_bin = settings
            .get("cli_bin")
            .and_then(|v| v.as_str())
            .unwrap_or("zonos3-cli")
            .to_string();
        let model_dir = settings
            .get("model_dir")
            .and_then(|v| v.as_str())
            .unwrap_or("/models/zonos3")
            .to_string();
        let backbone = settings
            .get("backbone")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let zac = settings
            .get("zac")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| Some("zac-keep2.gguf".to_string()));
        let device = settings
            .get("device")
            .and_then(|v| v.as_str())
            .unwrap_or("auto")
            .to_string();
        let port = settings
            .get("port")
            .and_then(|v| v.as_u64())
            .map(|v| v as u16)
            .unwrap_or(0);
        let default_voice = settings
            .get("default_voice")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let reference_audio_path = settings
            .get("reference_audio_path")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let sample_rate = settings
            .get("sample_rate")
            .and_then(|v| v.as_u64())
            .map(|v| v.max(1) as u32)
            .unwrap_or(44100);
        let timeout_secs = settings
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(120);
        let startup_timeout_secs = settings
            .get("startup_timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(60);
        let preload = settings
            .get("preload")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        Self {
            mode,
            server_bin,
            cli_bin,
            model_dir,
            backbone,
            zac,
            device,
            port,
            default_voice,
            reference_audio_path,
            sample_rate,
            timeout_secs,
            startup_timeout_secs,
            preload,
        }
    }

    fn server_key(&self) -> String {
        format!(
            "{}|{}|{:?}|{:?}|{}|{}",
            self.server_bin, self.model_dir, self.backbone, self.zac, self.device, self.port
        )
    }
}

struct ServerSlot {
    gen: u64,
    child: Option<Child>,
    actual_port: u16,
    loaded_key: Option<String>,
    ready: bool,
}

impl ServerSlot {
    fn new() -> Self {
        Self {
            gen: 0,
            child: None,
            actual_port: 0,
            loaded_key: None,
            ready: false,
        }
    }

    fn kill_and_reap(&mut self) {
        self.gen = self.gen.wrapping_add(1);
        self.actual_port = 0;
        self.loaded_key = None;
        self.ready = false;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ServerSlot {
    fn drop(&mut self) {
        self.kill_and_reap();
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

fn ensure_server_running(
    slot: &Arc<Mutex<ServerSlot>>,
    config: &AdapterConfig,
    cancel_flag: &AtomicBool,
) -> io::Result<u16> {
    let key = config.server_key();
    let (my_gen, port, need_wait) = {
        let mut guard = slot.lock().unwrap();
        if guard.child.is_some()
            && guard.ready
            && guard.actual_port != 0
            && guard.loaded_key.as_deref() == Some(key.as_str())
        {
            return Ok(guard.actual_port);
        }
        if guard.child.is_none() || guard.loaded_key.as_deref() != Some(key.as_str()) {
            guard.kill_and_reap();
            let port = if config.port == 0 {
                let listener = TcpListener::bind("127.0.0.1:0")?;
                let p = listener.local_addr()?.port();
                drop(listener);
                p
            } else {
                config.port
            };

            let mut cmd = Command::new(&config.server_bin);
            cmd.arg("--port")
                .arg(port.to_string())
                .arg("--model-dir")
                .arg(&config.model_dir);
            if let Some(bb) = &config.backbone {
                cmd.arg("--backbone").arg(bb);
            }
            if let Some(z) = &config.zac {
                cmd.arg("--zac").arg(z);
            }
            if config.device == "gpu" {
                cmd.arg("--gpu");
            } else if config.device == "cpu" {
                cmd.arg("--cpu");
            }
            cmd.stdout(Stdio::piped()).stderr(Stdio::inherit());

            let child = cmd.spawn()?;
            guard.child = Some(child);
            guard.actual_port = port;
            guard.loaded_key = Some(key);
            guard.ready = false;
            (guard.gen, port, true)
        } else {
            (guard.gen, guard.actual_port, true)
        }
    };

    if need_wait {
        let start = Instant::now();
        let timeout = Duration::from_secs(config.startup_timeout_secs.max(1));
        let health_url = format!("http://127.0.0.1:{}/v2/speakers", port);

        loop {
            if cancel_flag.load(Ordering::SeqCst) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Startup cancelled",
                ));
            }
            {
                let mut guard = slot.lock().unwrap();
                if guard.gen != my_gen {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Startup cancelled",
                    ));
                }
                if let Some(child) = guard.child.as_mut() {
                    if let Ok(Some(status)) = child.try_wait() {
                        guard.kill_and_reap();
                        return Err(io::Error::new(
                            io::ErrorKind::Other,
                            format!("zonos3-server exited prematurely with status {}", status),
                        ));
                    }
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Server terminated during startup",
                    ));
                }
            }

            if ureq::get(&health_url).call().is_ok() {
                let mut guard = slot.lock().unwrap();
                if guard.gen == my_gen {
                    guard.ready = true;
                    return Ok(port);
                }
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Startup superseded",
                ));
            }
            if start.elapsed() > timeout {
                let mut guard = slot.lock().unwrap();
                if guard.gen == my_gen {
                    guard.kill_and_reap();
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Timed out waiting for zonos3-server to start",
                ));
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    Ok(port)
}

fn main() -> io::Result<()> {
    let name = adapter_id("zonos3_tts");
    let stream = connect_adapter_socket()?;
    run_client(stream, name)
}

fn run_client(stream: UnixStream, adapter_name: String) -> io::Result<()> {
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
                stage: AdapterStage::TTS,
            },
        )?;
        s.transition(AdapterState::IDLE);
    }

    let config_store = Arc::new(Mutex::new(AdapterConfig::from_settings(&Value::Null)));
    let server_slot = Arc::new(Mutex::new(ServerSlot::new()));
    let active_cli_child = Arc::new(Mutex::new(None::<Child>));

    let kill_subprocesses = |server_slot: &Arc<Mutex<ServerSlot>>,
                             active_cli_child: &Arc<Mutex<Option<Child>>>| {
        server_slot.lock().unwrap().kill_and_reap();
        if let Some(mut c) = active_cli_child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    };

    loop {
        let core_msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("[voicy_zonos3_tts_adapter] error reading core msg: {}", e);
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
            CoreMsg::Init { config: cfg_val } => {
                let cfg = {
                    let mut cfg = config_store.lock().unwrap();
                    if let Some(settings) = cfg_val.get("settings") {
                        *cfg = AdapterConfig::from_settings(settings);
                    }
                    if let Some(dir) = cfg_val
                        .get("models")
                        .and_then(|m| m.get("model_dir"))
                        .and_then(|v| v.as_str())
                    {
                        cfg.model_dir = dir.to_string();
                    }
                    cfg.clone()
                };
                if cfg.preload && cfg.mode == "server" {
                    let slot = Arc::clone(&server_slot);
                    let cancel = AtomicBool::new(false);
                    thread::spawn(move || {
                        if let Err(e) = ensure_server_running(&slot, &cfg, &cancel) {
                            eprintln!("[voicy_zonos3_tts_adapter] preload failed: {}", e);
                        }
                    });
                }
            }
            CoreMsg::Suspend => {
                {
                    let mut s = shared.lock().unwrap();
                    s.cancel_active(None, "Suspended");
                    if s.state == AdapterState::IDLE {
                        s.transition(AdapterState::SUSPEND);
                    }
                }
                kill_subprocesses(&server_slot, &active_cli_child);
            }
            CoreMsg::Resume => {
                let mut s = shared.lock().unwrap();
                if s.state == AdapterState::SUSPEND {
                    s.transition(AdapterState::IDLE);
                }
            }
            CoreMsg::Halt => {
                {
                    let mut s = shared.lock().unwrap();
                    if let Some((_, cancel)) = s.active_req.take() {
                        cancel.store(true, Ordering::SeqCst);
                    }
                    s.transition(AdapterState::HALT);
                }
                kill_subprocesses(&server_slot, &active_cli_child);
                break;
            }
            CoreMsg::Cancel { req_id } => {
                let cancelled = {
                    let mut s = shared.lock().unwrap();
                    s.cancel_active(Some(req_id), "Cancelled")
                };
                if cancelled {
                    kill_subprocesses(&server_slot, &active_cli_child);
                }
            }
            CoreMsg::RequestText { req_id, text, meta } => {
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

                let cfg = config_store.lock().unwrap().clone();
                let slot = Arc::clone(&server_slot);
                let cli_slot = Arc::clone(&active_cli_child);
                let shared_w = Arc::clone(&shared);

                thread::spawn(move || {
                    let res = if cfg.mode == "cli" {
                        handle_cli_tts(req_id, &text, &cfg, &cancel, &cli_slot, &shared_w)
                    } else {
                        match ensure_server_running(&slot, &cfg, &cancel) {
                            Ok(port) => handle_server_tts(
                                req_id,
                                &text,
                                meta.as_ref(),
                                &cfg,
                                port,
                                &cancel,
                                &shared_w,
                            ),
                            Err(e) => Err(e),
                        }
                    };
                    let mut s = shared_w.lock().unwrap();
                    let err_msg = res.err().map(|e| AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: if e.kind() == io::ErrorKind::Interrupted {
                            499
                        } else {
                            500
                        },
                        message: e.to_string(),
                    });
                    s.finish_active(req_id, &cancel, err_msg);
                });
            }
            CoreMsg::RequestAudio { req_id, .. }
            | CoreMsg::RequestJson { req_id, .. }
            | CoreMsg::RequestAudioStream { req_id, .. } => {
                let mut s = shared.lock().unwrap();
                s.send(&AdapterMsg::Error {
                    req_id: Some(req_id),
                    code: 400,
                    message: "Invalid request type for TTS adapter (expects RequestText)".into(),
                });
            }
        }
    }

    kill_subprocesses(&server_slot, &active_cli_child);
    Ok(())
}

fn send_audio_if_active(
    shared: &Arc<Mutex<SharedState>>,
    req_id: u64,
    cancel: &Arc<AtomicBool>,
    sample_rate: u32,
    channels: u16,
    samples: Vec<u8>,
    flags: u8,
) -> io::Result<()> {
    let mut s = shared.lock().unwrap();
    if !s.is_active(req_id, cancel) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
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

fn handle_server_tts(
    req_id: u64,
    text: &str,
    meta: Option<&Value>,
    config: &AdapterConfig,
    port: u16,
    cancel_flag: &Arc<AtomicBool>,
    shared: &Arc<Mutex<SharedState>>,
) -> io::Result<()> {
    let url = format!("http://127.0.0.1:{}/v2/generate", port);
    let mut payload_map = serde_json::Map::new();
    payload_map.insert("text".to_string(), Value::String(text.to_string()));
    payload_map.insert("stream".to_string(), Value::Bool(true));

    let voice = meta
        .and_then(|m| m.get("voice"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or(config.default_voice.as_deref());
    if let Some(v) = voice {
        payload_map.insert("speaker_embedding_id".to_string(), Value::String(v.to_string()));
    }
    if let Some(ref_path) = &config.reference_audio_path {
        if Path::new(ref_path).exists() {
            if let Ok(bytes) = fs::read(ref_path) {
                let encoded =
                    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes);
                payload_map.insert("speaker_audio_base64".to_string(), Value::String(encoded));
            }
        }
    }

    let resp = ureq::post(&url)
        .timeout(Duration::from_secs(config.timeout_secs.max(1)))
        .send_json(Value::Object(payload_map))
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("HTTP generate error: {}", e)))?;

    let mut reader = resp.into_reader();
    let mut buf = [0u8; 4096];
    let mut carry: Option<u8> = None;

    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }
        match reader.read(&mut buf) {
            Ok(0) => {
                let tail = flush_i16_carry(&mut carry);
                send_audio_if_active(
                    shared,
                    req_id,
                    cancel_flag,
                    config.sample_rate,
                    1,
                    tail,
                    FLAG_STREAM_END,
                )?;
                return Ok(());
            }
            Ok(n) => {
                let aligned = align_i16_chunk(&mut carry, &buf[..n]);
                if !aligned.is_empty() {
                    send_audio_if_active(
                        shared,
                        req_id,
                        cancel_flag,
                        config.sample_rate,
                        1,
                        aligned,
                        FLAG_STREAM_CHUNK,
                    )?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn handle_cli_tts(
    req_id: u64,
    text: &str,
    config: &AdapterConfig,
    cancel_flag: &Arc<AtomicBool>,
    active_cli_child: &Arc<Mutex<Option<Child>>>,
    shared: &Arc<Mutex<SharedState>>,
) -> io::Result<()> {
    let out_wav = env::temp_dir().join(format!("zonos3_{}_{}.wav", std::process::id(), req_id));

    let mut cmd = Command::new(&config.cli_bin);
    cmd.arg("--text")
        .arg(text)
        .arg("--output")
        .arg(&out_wav)
        .arg("--model-dir")
        .arg(&config.model_dir);
    if let Some(bb) = &config.backbone {
        cmd.arg("--backbone").arg(bb);
    }
    if let Some(z) = &config.zac {
        cmd.arg("--zac").arg(z);
    }
    if config.device == "gpu" {
        cmd.arg("--gpu");
    } else if config.device == "cpu" {
        cmd.arg("--cpu");
    }

    let child = cmd.spawn()?;
    *active_cli_child.lock().unwrap() = Some(child);

    let start = Instant::now();
    let timeout = Duration::from_secs(config.timeout_secs.max(1));

    let status = loop {
        if cancel_flag.load(Ordering::SeqCst) {
            if let Some(mut c) = active_cli_child.lock().unwrap().take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            let _ = fs::remove_file(&out_wav);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }
        {
            let mut guard = active_cli_child.lock().unwrap();
            let Some(c) = guard.as_mut() else {
                let _ = fs::remove_file(&out_wav);
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
            };
            if let Ok(Some(st)) = c.try_wait() {
                guard.take();
                break st;
            }
        }
        if start.elapsed() > timeout {
            if let Some(mut c) = active_cli_child.lock().unwrap().take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            let _ = fs::remove_file(&out_wav);
            return Err(io::Error::new(io::ErrorKind::TimedOut, "CLI timed out"));
        }
        thread::sleep(Duration::from_millis(50));
    };

    if !status.success() {
        let _ = fs::remove_file(&out_wav);
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("zonos3-cli exited with status {}", status),
        ));
    }
    if !out_wav.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "zonos3-cli did not produce an output WAV file",
        ));
    }

    let wav_bytes = fs::read(&out_wav)?;
    let _ = fs::remove_file(&out_wav);
    let (sr, ch, pcm) = match parse_wav_header(&wav_bytes) {
        Ok(hdr) => {
            if hdr.bits_per_sample != 16 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Unsupported Zonos3 WAV bit depth: {}", hdr.bits_per_sample),
                ));
            }
            (
                hdr.sample_rate.max(1),
                hdr.channels.max(1),
                hdr.pcm_slice(&wav_bytes).to_vec(),
            )
        }
        Err(_) => (config.sample_rate, 1, wav_bytes),
    };

    send_audio_if_active(
        shared,
        req_id,
        cancel_flag,
        sr,
        ch,
        pcm,
        FLAG_STREAM_CHUNK | FLAG_STREAM_END,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::AtomicU64;
    use voicy_protocol::{connect_adapter_socket_at, encode_mono_i16_wav, recv_adapter_msg, send_core_msg};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_path(name: &str) -> std::path::PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("voicy_zonos3_{}_{}_{}", std::process::id(), seq, name))
    }

    #[test]
    fn config_parsing() {
        let val = serde_json::json!({
            "mode": "cli",
            "server_bin": "my-server",
            "cli_bin": "my-cli",
            "model_dir": "/custom/models",
            "device": "gpu",
            "port": 8080,
            "sample_rate": 22050,
            "preload": true
        });
        let config = AdapterConfig::from_settings(&val);
        assert_eq!(config.mode, "cli");
        assert_eq!(config.server_bin, "my-server");
        assert_eq!(config.cli_bin, "my-cli");
        assert_eq!(config.model_dir, "/custom/models");
        assert_eq!(config.device, "gpu");
        assert_eq!(config.port, 8080);
        assert_eq!(config.sample_rate, 22050);
        assert!(config.preload);
    }

    #[test]
    fn wav_header_parses_via_shared_helper() {
        let wav = encode_mono_i16_wav(&AudioFrame {
            sample_rate: 44100,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: vec![1, 2, 3, 4],
        })
        .unwrap();
        let hdr = parse_wav_header(&wav).unwrap();
        assert_eq!(hdr.sample_rate, 44100);
        assert_eq!(hdr.channels, 1);
        assert_eq!(hdr.bits_per_sample, 16);
        assert_eq!(hdr.pcm_slice(&wav), &[1, 2, 3, 4]);
    }

    #[test]
    fn client_handshake_and_suspend_transitions() {
        let sock = temp_path("sock");
        let _ = fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        let sock_client = sock.clone();
        let client = thread::spawn(move || {
            let stream = connect_adapter_socket_at(&sock_client).unwrap();
            run_client(stream, "zonos3-test".to_string()).unwrap();
        });

        let (mut server, _) = listener.accept().unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Hello {
                id: "zonos3-test".to_string(),
                stage: AdapterStage::TTS,
            }
        );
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
        let _ = fs::remove_file(&sock);
    }
}
