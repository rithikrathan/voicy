use std::env;
use std::fs;
use std::io::{self, BufReader, Read};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState,
    AudioFrame, CoreMsg, SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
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
    fn from_settings(settings: &Value, _env_adapter_id: &str) -> Self {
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
            .map(|s| s.to_string());

        let zac = settings
            .get("zac")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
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
            .map(|s| s.to_string());

        let reference_audio_path = settings
            .get("reference_audio_path")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let sample_rate = settings
            .get("sample_rate")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32)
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
}

struct Zonos3ServerManager {
    child: Option<Child>,
    actual_port: u16,
}

impl Zonos3ServerManager {
    fn new() -> Self {
        Self {
            child: None,
            actual_port: 0,
        }
    }

    fn ensure_running(&mut self, config: &AdapterConfig, cancel_flag: &AtomicBool) -> io::Result<u16> {
        if self.child.is_some() && self.actual_port != 0 {
            return Ok(self.actual_port);
        }

        let port = if config.port == 0 {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let p = listener.local_addr()?.port();
            drop(listener);
            p
        } else {
            config.port
        };

        eprintln!("[adapter] Spawning zonos3-server on port {} with model_dir={}", port, config.model_dir);

        let mut cmd = Command::new(&config.server_bin);
        cmd.arg("--port").arg(port.to_string())
            .arg("--model-dir").arg(&config.model_dir);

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

        cmd.stdout(Stdio::piped())
           .stderr(Stdio::inherit());

        let child = cmd.spawn()?;
        self.child = Some(child);
        self.actual_port = port;

        let start = Instant::now();
        let timeout = Duration::from_secs(config.startup_timeout_secs);
        let health_url = format!("http://127.0.0.1:{}/v2/speakers", port);

        loop {
            if cancel_flag.load(Ordering::SeqCst) {
                let _ = self.kill_and_reap();
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Startup cancelled"));
            }

            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        format!("zonos3-server exited prematurely with status {}", status),
                    ));
                }
            }

            match ureq::get(&health_url).call() {
                Ok(_) => {
                    eprintln!("[adapter] zonos3-server is ready on port {}", port);
                    break;
                }
                Err(_) => {
                    if start.elapsed() > timeout {
                        let _ = self.kill_and_reap();
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "Timed out waiting for zonos3-server to start",
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }

        Ok(port)
    }

    fn kill_and_reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            eprintln!("[adapter] Killing zonos3-server child PID {}", child.id());
            let _ = child.kill();
            let _ = child.wait();
        }
        self.actual_port = 0;
    }
}

impl Drop for Zonos3ServerManager {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

fn parse_wav_pcm(data: &[u8]) -> io::Result<(u32, u16, Vec<u8>)> {
    if data.len() < 44 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Ok((44100, 1, data.to_vec()));
    }

    let channels = u16::from_le_bytes([data[22], data[23]]);
    let sample_rate = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
    let bits_per_sample = u16::from_le_bytes([data[34], data[35]]);

    let mut idx = 12;
    let mut pcm_data = Vec::new();
    while idx + 8 <= data.len() {
        let chunk_id = &data[idx..idx+4];
        let chunk_size = u32::from_le_bytes([data[idx+4], data[idx+5], data[idx+6], data[idx+7]]) as usize;
        idx += 8;
        if chunk_id == b"data" {
            let end = std::cmp::min(idx + chunk_size, data.len());
            pcm_data = data[idx..end].to_vec();
            break;
        } else {
            idx += chunk_size;
        }
    }

    if pcm_data.is_empty() && data.len() > 44 {
        pcm_data = data[44..].to_vec();
    }

    let _ = bits_per_sample;
    Ok((sample_rate, channels, pcm_data))
}

fn main() -> io::Result<()> {
    let socket_path = match env::var("XDG_RUNTIME_DIR") {
        Ok(dir) if !dir.trim().is_empty() => {
            Path::new(&dir).join("voicyAdapter.sock")
        }
        _ => PathBuf::from("/tmp/voicyAdapter.sock"),
    };

    if let Some(parent) = socket_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::remove_file(&socket_path);

    let adapter_id = env::var("VOICY_ADAPTER_ID").unwrap_or_else(|_| "zonos3_tts".to_string());
    eprintln!("[adapter] Starting {} on socket {:?}", adapter_id, socket_path);

    let listener = std::os::unix::net::UnixListener::bind(&socket_path)?;
    let (mut stream, _) = listener.accept()?;
    let stream_writer = Arc::new(Mutex::new(stream.try_clone()?));
    let mut reader = BufReader::new(stream);

    send_adapter_msg(
        &mut *stream_writer.lock().unwrap(),
        &AdapterMsg::Hello {
            id: adapter_id.clone(),
            stage: AdapterStage::TTS,
        },
    )?;

    adapter_state_transition(AdapterState::IDLE, &stream_writer)?;

    let mut config = AdapterConfig::from_settings(&Value::Null, &adapter_id);
    let mut server_manager = Zonos3ServerManager::new();
    let current_state = Arc::new(Mutex::new(AdapterState::IDLE));
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let active_req_id = Arc::new(Mutex::new(None::<u64>));

    if config.preload {
        if config.mode == "server" {
            let _ = server_manager.ensure_running(&config, &cancel_flag);
        }
    }

    loop {
        let core_msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => {
                eprintln!("[adapter] Core disconnected");
                break;
            }
            Err(e) => {
                eprintln!("[adapter] Error reading core msg: {}", e);
                break;
            }
        };

        match core_msg {
            CoreMsg::Ping => {
                let _ = send_adapter_msg(
                    &mut *stream_writer.lock().unwrap(),
                    &AdapterMsg::Pong { name: adapter_id.clone() },
                );
            }
            CoreMsg::Init { config: cfg_val } => {
                if let Some(settings) = cfg_val.get("settings") {
                    config = AdapterConfig::from_settings(settings, &adapter_id);
                }
                if let Some(models) = cfg_val.get("models") {
                    if let Some(dir) = models.get("model_dir").and_then(|v| v.as_str()) {
                        config.model_dir = dir.to_string();
                    }
                }
                if config.preload && config.mode == "server" {
                    let _ = server_manager.ensure_running(&config, &cancel_flag);
                }
            }
            CoreMsg::Suspend => {
                eprintln!("[adapter] Suspending adapter");
                cancel_flag.store(true, Ordering::SeqCst);
                server_manager.kill_and_reap();
                *current_state.lock().unwrap() = AdapterState::SUSPEND;
                adapter_state_transition(AdapterState::SUSPEND, &stream_writer)?;
            }
            CoreMsg::Resume => {
                eprintln!("[adapter] Resuming adapter");
                cancel_flag.store(false, Ordering::SeqCst);
                *current_state.lock().unwrap() = AdapterState::IDLE;
                adapter_state_transition(AdapterState::IDLE, &stream_writer)?;
            }
            CoreMsg::Halt => {
                eprintln!("[adapter] Halting adapter");
                cancel_flag.store(true, Ordering::SeqCst);
                server_manager.kill_and_reap();
                *current_state.lock().unwrap() = AdapterState::HALT;
                let _ = adapter_state_transition(AdapterState::HALT, &stream_writer);
                break;
            }
            CoreMsg::Cancel { req_id } => {
                eprintln!("[adapter] Cancelling request {}", req_id);
                let active = *active_req_id.lock().unwrap();
                if active == Some(req_id) {
                    cancel_flag.store(true, Ordering::SeqCst);
                }
                let _ = send_adapter_msg(
                    &mut *stream_writer.lock().unwrap(),
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 499,
                        message: "Cancelled".into(),
                    },
                );
                *current_state.lock().unwrap() = AdapterState::IDLE;
                let _ = adapter_state_transition(AdapterState::IDLE, &stream_writer);
            }
            CoreMsg::RequestText { req_id, text, .. } => {
                *active_req_id.lock().unwrap() = Some(req_id);
                cancel_flag.store(false, Ordering::SeqCst);
                *current_state.lock().unwrap() = AdapterState::BUSY;
                let _ = adapter_state_transition(AdapterState::BUSY, &stream_writer);

                let writer_clone = Arc::clone(&stream_writer);
                let config_clone = config.clone();
                let cancel_clone = Arc::clone(&cancel_flag);
                let active_clone = Arc::clone(&active_req_id);
                let state_clone = Arc::clone(&current_state);

                let result = handle_tts_request(
                    req_id,
                    &text,
                    &config_clone,
                    &mut server_manager,
                    &cancel_clone,
                    &writer_clone,
                );

                *active_clone.lock().unwrap() = None;
                *state_clone.lock().unwrap() = AdapterState::IDLE;
                let _ = adapter_state_transition(AdapterState::IDLE, &writer_clone);

                if let Err(e) = result {
                    if !cancel_clone.load(Ordering::SeqCst) {
                        let _ = send_adapter_msg(
                            &mut *writer_clone.lock().unwrap(),
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 500,
                                message: e.to_string(),
                            },
                        );
                    }
                }
            }
            _ => {
                let _ = send_adapter_msg(
                    &mut *stream_writer.lock().unwrap(),
                    &AdapterMsg::Error {
                        req_id: None,
                        code: 400,
                        message: "Invalid request type for TTS adapter (expects RequestText)".into(),
                    },
                );
            }
        }
    }

    Ok(())
}

fn adapter_state_transition(
    target: AdapterState,
    writer: &Arc<Mutex<std::os::unix::net::UnixStream>>,
) -> io::Result<()> {
    let mut w = writer.lock().unwrap();
    send_adapter_msg(&mut *w, &AdapterMsg::StateChanged { state: target })
}

fn handle_tts_request(
    req_id: u64,
    text: &str,
    config: &AdapterConfig,
    server_manager: &mut Zonos3ServerManager,
    cancel_flag: &AtomicBool,
    stream_writer: &Arc<Mutex<std::os::unix::net::UnixStream>>,
) -> io::Result<()> {
    if config.mode == "cli" {
        handle_cli_tts(req_id, text, config, cancel_flag, stream_writer)
    } else {
        let port = server_manager.ensure_running(config, cancel_flag)?;
        handle_server_tts(req_id, text, config, port, cancel_flag, stream_writer)
    }
}

fn handle_server_tts(
    req_id: u64,
    text: &str,
    config: &AdapterConfig,
    port: u16,
    cancel_flag: &AtomicBool,
    stream_writer: &Arc<Mutex<std::os::unix::net::UnixStream>>,
) -> io::Result<()> {
    let url = format!("http://127.0.0.1:{}/v2/generate", port);
    
    let mut payload_map = serde_json::Map::new();
    payload_map.insert("text".to_string(), Value::String(text.to_string()));
    payload_map.insert("stream".to_string(), Value::Bool(true));

    if let Some(voice) = &config.default_voice {
        payload_map.insert("speaker_embedding_id".to_string(), Value::String(voice.clone()));
    }

    if let Some(ref_path) = &config.reference_audio_path {
        if Path::new(ref_path).exists() {
            if let Ok(bytes) = fs::read(ref_path) {
                let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes);
                payload_map.insert("speaker_audio_base64".to_string(), Value::String(encoded));
            }
        }
    }

    let payload = Value::Object(payload_map);

    let resp = ureq::post(&url)
        .timeout(Duration::from_secs(config.timeout_secs))
        .send_json(payload)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("HTTP generate error: {}", e)))?;

    let mut reader = resp.into_reader();
    let mut buf = vec![0u8; 4096];
    let mut leftover = Vec::new();

    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }

        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
        };

        if cancel_flag.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }

        let chunk = &buf[..n];
        let mut combined = leftover;
        combined.extend_from_slice(chunk);

        let len = combined.len();
        let remainder = len % 2;
        let valid_len = len - remainder;

        if valid_len > 0 {
            let samples = combined[..valid_len].to_vec();
            leftover = combined[valid_len..].to_vec();

            let frame = AudioFrame {
                sample_rate: config.sample_rate,
                channels: 1,
                format: SampleFormat::I16LE,
                samples,
            };

            let mut w = stream_writer.lock().unwrap();
            send_adapter_msg(
                &mut *w,
                &AdapterMsg::ResponseAudio {
                    req_id,
                    audio: frame,
                    meta: None,
                    flags: FLAG_STREAM_CHUNK,
                },
            )?;
        } else {
            leftover = combined;
        }
    }

    let final_frame = AudioFrame {
        sample_rate: config.sample_rate,
        channels: 1,
        format: SampleFormat::I16LE,
        samples: vec![],
    };

    let mut w = stream_writer.lock().unwrap();
    send_adapter_msg(
        &mut *w,
        &AdapterMsg::ResponseAudio {
            req_id,
            audio: final_frame,
            meta: None,
            flags: FLAG_STREAM_END,
        },
    )?;

    Ok(())
}

fn handle_cli_tts(
    req_id: u64,
    text: &str,
    config: &AdapterConfig,
    cancel_flag: &AtomicBool,
    stream_writer: &Arc<Mutex<std::os::unix::net::UnixStream>>,
) -> io::Result<()> {
    let tmp_dir = env::temp_dir();
    let out_wav = tmp_dir.join(format!("zonos3_{}_{}.wav", std::process::id(), req_id));

    let mut cmd = Command::new(&config.cli_bin);
    cmd.arg("--text").arg(text)
        .arg("--output").arg(&out_wav)
        .arg("--model-dir").arg(&config.model_dir);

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

    let mut child = cmd.spawn()?;

    let start = Instant::now();
    let timeout = Duration::from_secs(config.timeout_secs);

    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(&out_wav);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }

        if let Ok(Some(_status)) = child.try_wait() {
            break;
        }

        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(&out_wav);
            return Err(io::Error::new(io::ErrorKind::TimedOut, "CLI timed out"));
        }

        std::thread::sleep(Duration::from_millis(100));
    }

    if out_wav.exists() {
        let wav_bytes = fs::read(&out_wav)?;
        let _ = fs::remove_file(&out_wav);

        let (sr, channels, pcm) = parse_wav_pcm(&wav_bytes)?;

        let frame = AudioFrame {
            sample_rate: sr,
            channels,
            format: SampleFormat::I16LE,
            samples: pcm,
        };

        let mut w = stream_writer.lock().unwrap();
        send_adapter_msg(
            &mut *w,
            &AdapterMsg::ResponseAudio {
                req_id,
                audio: frame,
                meta: None,
                flags: FLAG_STREAM_CHUNK | FLAG_STREAM_END,
            },
        )?;
    } else {
        let mut w = stream_writer.lock().unwrap();
        send_adapter_msg(
            &mut *w,
            &AdapterMsg::ResponseAudio {
                req_id,
                audio: AudioFrame {
                    sample_rate: config.sample_rate,
                    channels: 1,
                    format: SampleFormat::I16LE,
                    samples: vec![],
                },
                meta: None,
                flags: FLAG_STREAM_END,
            },
        )?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_parsing() {
        let json_str = r#"{
            "mode": "cli",
            "server_bin": "my-server",
            "cli_bin": "my-cli",
            "model_dir": "/custom/models",
            "device": "gpu",
            "port": 8080,
            "sample_rate": 22050,
            "preload": true
        }"#;
        let val: Value = serde_json::from_str(json_str).unwrap();
        let config = AdapterConfig::from_settings(&val, "test_adapter");

        assert_eq!(config.mode, "cli");
        assert_eq!(config.server_bin, "my-server");
        assert_eq!(config.cli_bin, "my-cli");
        assert_eq!(config.model_dir, "/custom/models");
        assert_eq!(config.device, "gpu");
        assert_eq!(config.port, 8080);
        assert_eq!(config.sample_rate, 22050);
        assert_eq!(config.preload, true);
    }

    #[test]
    fn test_wav_parser() {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&36u32.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&88200u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[1, 2, 3, 4]);

        let (sr, ch, pcm) = parse_wav_pcm(&wav).unwrap();
        assert_eq!(sr, 44100);
        assert_eq!(ch, 1);
        assert_eq!(pcm, vec![1, 2, 3, 4]);
    }
}
