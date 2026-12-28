use std::env;
use std::fs;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::Value;
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState,
    AudioFrame, CoreMsg, SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

struct Settings {
    python_bin: String,
    worker_script: Option<String>,
    default_voice: String,
    model_dir: Option<String>,
    sample_rate: u32,
    preload: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            python_bin: "python3".to_string(),
            worker_script: None,
            default_voice: "heart-nano".to_string(),
            model_dir: None,
            sample_rate: 24000,
            preload: false,
        }
    }
}

struct PythonWorker {
    child: Child,
    voice: String,
}

impl PythonWorker {
    fn new(python_bin: &str, script_path: &Path, voice: &str, model_dir: Option<&str>) -> std::io::Result<Self> {
        let mut child = Command::new(python_bin)
            .arg(script_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;

        let stdin = child.stdin.as_mut().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::Other, "Failed to open worker stdin")
        })?;

        let load_cmd = serde_json::json!({
            "cmd": "load",
            "voice": voice,
            "model_dir": model_dir,
        });
        
        let req_json = load_cmd.to_string() + "\n";
        stdin.write_all(req_json.as_bytes())?;
        stdin.flush()?;

        // Read response from stdout
        let stdout = child.stdout.as_mut().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::Other, "Failed to open worker stdout")
        })?;
        let mut reader = BufReader::new(stdout);
        let mut tag_buf = [0u8; 1];
        reader.read_exact(&mut tag_buf)?;
        let mut len_buf = [0u8; 4];
        reader.read_exact(&mut len_buf)?;
        let len = u32::from_le_bytes(len_buf) as usize;
        let mut payload_buf = vec![0u8; len];
        reader.read_exact(&mut payload_buf)?;

        let resp: Value = serde_json::from_slice(&payload_buf).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())
        })?;

        if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let err_msg = resp.get("error").and_then(|v| v.as_str()).unwrap_or("Unknown load error");
            return Err(std::io::Error::new(std::io::ErrorKind::Other, err_msg));
        }

        Ok(Self { child, voice: voice.to_string() })
    }

    fn synth<W: Write>(
        &mut self,
        text: &str,
        mut writer: W,
        req_id: u64,
        meta: Option<Value>,
        cancel_flag: Arc<AtomicBool>,
    ) -> Result<u32, Box<dyn std::error::Error>> {
        let stdin = self.child.stdin.as_mut().ok_or("Worker stdin missing")?;
        let req_json = serde_json::json!({
            "cmd": "synth",
            "req_id": req_id,
            "text": text,
            "voice": self.voice,
        }).to_string() + "\n";

        stdin.write_all(req_json.as_bytes())?;
        stdin.flush()?;

        let stdout = self.child.stdout.as_mut().ok_or("Worker stdout missing")?;
        let mut reader = BufReader::new(stdout);

        let mut sample_rate = 24000;

        loop {
            if cancel_flag.load(Ordering::SeqCst) {
                return Err("Cancelled".into());
            }

            let mut tag_buf = [0u8; 1];
            if reader.read_exact(&mut tag_buf).is_err() {
                break;
            }
            let mut len_buf = [0u8; 4];
            reader.read_exact(&mut len_buf)?;
            let len = u32::from_le_bytes(len_buf) as usize;

            if tag_buf[0] == b'A' {
                // Audio chunk
                let mut chunk = vec![0u8; len];
                reader.read_exact(&mut chunk)?;

                let audio = AudioFrame {
                    sample_rate,
                    channels: 1,
                    format: SampleFormat::F32LE,
                    samples: chunk,
                };
                send_adapter_msg(
                    &mut writer,
                    &AdapterMsg::ResponseAudio {
                        req_id,
                        audio,
                        meta: meta.clone(),
                        flags: FLAG_STREAM_CHUNK,
                    },
                )?;
            } else if tag_buf[0] == b'E' {
                // End / Status
                let mut payload_buf = vec![0u8; len];
                reader.read_exact(&mut payload_buf)?;
                let resp: Value = serde_json::from_slice(&payload_buf)?;
                if let Some(sr) = resp.get("sample_rate").and_then(|v| v.as_u64()) {
                    sample_rate = sr as u32;
                }
                if resp.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("Synthesis failed");
                    return Err(err.into());
                }
                break;
            }
        }

        Ok(sample_rate)
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for PythonWorker {
    fn drop(&mut self) {
        self.kill();
    }
}

fn resolve_worker_script() -> PathBuf {
    if let Ok(path) = env::var("VOICY_SANOTTS_WORKER") {
        return PathBuf::from(path);
    }
    let current_dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let p1 = current_dir.join("python").join("worker.py");
    if p1.exists() {
        return p1;
    }
    if let Ok(manifest) = env::var("CARGO_MANIFEST_DIR") {
        let p2 = PathBuf::from(manifest).join("python").join("worker.py");
        if p2.exists() {
            return p2;
        }
    }
    PathBuf::from("python/worker.py")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let adapter_id = env::var("VOICY_ADAPTER_ID").unwrap_or_else(|_| "sanotts-tts".into());
    let stage = AdapterStage::TTS;

    let socket_path = env::var("XDG_RUNTIME_DIR")
        .map(|dir| {
            if dir.trim().is_empty() {
                "/tmp/voicyAdapter.sock".into()
            } else {
                format!("{}/voicyAdapter.sock", dir)
            }
        })
        .unwrap_or_else(|_| "/tmp/voicyAdapter.sock".into());

    let _ = fs::remove_file(&socket_path);
    let listener = std::os::unix::net::UnixListener::bind(&socket_path)?;

    eprintln!("[voicy_sanotts_adapter] listening on {}", socket_path);

    for stream_res in listener.incoming() {
        let stream = match stream_res {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Connection failed: {}", e);
                continue;
            }
        };

        let stream_writer = stream.try_clone()?;
        let stream_reader = stream.try_clone()?;

        let state_and_stream = Arc::new(Mutex::new((AdapterState::LAZY, stream_writer)));

        // Send Hello
        {
            let mut guard = state_and_stream.lock().unwrap();
            send_adapter_msg(
                &mut guard.1,
                &AdapterMsg::Hello {
                    id: adapter_id.clone(),
                    stage,
                },
            )?;
            guard.0 = AdapterState::IDLE;
            send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE })?;
        }

        let state_and_stream_clone = state_and_stream.clone();
        let adapter_id_clone = adapter_id.clone();

        thread::spawn(move || {
            let mut reader = BufReader::new(stream_reader);
            let worker: Arc<Mutex<Option<PythonWorker>>> = Arc::new(Mutex::new(None));
            let current_req_id = Arc::new(Mutex::new(None::<u64>));
            let cancel_flag = Arc::new(AtomicBool::new(false));
            let settings = Arc::new(Mutex::new(Settings::default()));

            loop {
                let core_msg = match recv_core_msg(&mut reader) {
                    Ok(Some(msg)) => msg,
                    Ok(None) => break,
                    Err(e) => {
                        eprintln!("Connection closed or error receiving message: {}", e);
                        break;
                    }
                };

                match core_msg {
                    CoreMsg::Init { config } => {
                        let mut set_guard = settings.lock().unwrap();
                        if let Some(s) = config.get("settings") {
                            if let Some(py) = s.get("python_bin").and_then(|v| v.as_str()) {
                                set_guard.python_bin = py.to_string();
                            }
                            if let Some(ws) = s.get("worker_script").and_then(|v| v.as_str()) {
                                set_guard.worker_script = Some(ws.to_string());
                            }
                            if let Some(dv) = s.get("default_voice").and_then(|v| v.as_str()) {
                                set_guard.default_voice = dv.to_string();
                            }
                            if let Some(md) = s.get("model_dir").and_then(|v| v.as_str()) {
                                set_guard.model_dir = Some(md.to_string());
                            }
                            if let Some(sr) = s.get("sample_rate").and_then(|v| v.as_u64()) {
                                set_guard.sample_rate = sr as u32;
                            }
                            if let Some(pr) = s.get("preload").and_then(|v| v.as_bool()) {
                                set_guard.preload = pr;
                            }
                        }

                        if set_guard.preload {
                            let script_path = set_guard.worker_script.as_ref().map(PathBuf::from).unwrap_or_else(resolve_worker_script);
                            match PythonWorker::new(
                                &set_guard.python_bin,
                                &script_path,
                                &set_guard.default_voice,
                                set_guard.model_dir.as_deref(),
                            ) {
                                Ok(pw) => {
                                    let mut w_guard = worker.lock().unwrap();
                                    *w_guard = Some(pw);
                                }
                                Err(e) => {
                                    let mut guard = state_and_stream_clone.lock().unwrap();
                                    let _ = send_adapter_msg(
                                        &mut guard.1,
                                        &AdapterMsg::Error {
                                            req_id: None,
                                            code: 500,
                                            message: format!("Preload failed: {}", e),
                                        },
                                    );
                                }
                            }
                        }
                    }
                    CoreMsg::Ping => {
                        let mut guard = state_and_stream_clone.lock().unwrap();
                        let _ = send_adapter_msg(
                            &mut guard.1,
                            &AdapterMsg::Pong {
                                name: adapter_id_clone.clone(),
                            },
                        );
                    }
                    CoreMsg::Suspend => {
                        // Kill and reap worker immediately
                        {
                            let mut w_guard = worker.lock().unwrap();
                            if let Some(mut pw) = w_guard.take() {
                                pw.kill();
                            }
                        }
                        let mut guard = state_and_stream_clone.lock().unwrap();
                        guard.0 = AdapterState::SUSPEND;
                        let _ = send_adapter_msg(
                            &mut guard.1,
                            &AdapterMsg::StateChanged {
                                state: AdapterState::SUSPEND,
                            },
                        );
                    }
                    CoreMsg::Halt => {
                        // Kill and reap worker immediately
                        {
                            let mut w_guard = worker.lock().unwrap();
                            if let Some(mut pw) = w_guard.take() {
                                pw.kill();
                            }
                        }
                        let mut guard = state_and_stream_clone.lock().unwrap();
                        guard.0 = AdapterState::HALT;
                        let _ = send_adapter_msg(
                            &mut guard.1,
                            &AdapterMsg::StateChanged {
                                state: AdapterState::HALT,
                            },
                        );
                        break;
                    }
                    CoreMsg::Resume => {
                        let mut guard = state_and_stream_clone.lock().unwrap();
                        guard.0 = AdapterState::IDLE;
                        let _ = send_adapter_msg(
                            &mut guard.1,
                            &AdapterMsg::StateChanged {
                                state: AdapterState::IDLE,
                            },
                        );
                    }
                    CoreMsg::Cancel { req_id } => {
                        let active = *current_req_id.lock().unwrap();
                        if active == Some(req_id) {
                            cancel_flag.store(true, Ordering::SeqCst);
                            // Kill worker process to abort current generation
                            let mut w_guard = worker.lock().unwrap();
                            if let Some(mut pw) = w_guard.take() {
                                pw.kill();
                            }
                        }
                        let mut guard = state_and_stream_clone.lock().unwrap();
                        guard.0 = AdapterState::IDLE;
                        let _ = send_adapter_msg(
                            &mut guard.1,
                            &AdapterMsg::StateChanged {
                                state: AdapterState::IDLE,
                            },
                        );
                        let _ = send_adapter_msg(
                            &mut guard.1,
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 499,
                                message: "Cancelled".into(),
                            },
                        );
                    }
                    CoreMsg::RequestText { req_id, text, meta } => {
                        cancel_flag.store(false, Ordering::SeqCst);
                        *current_req_id.lock().unwrap() = Some(req_id);

                        {
                            let mut guard = state_and_stream_clone.lock().unwrap();
                            guard.0 = AdapterState::BUSY;
                            let _ = send_adapter_msg(
                                &mut guard.1,
                                &AdapterMsg::StateChanged {
                                    state: AdapterState::BUSY,
                                },
                            );
                        }

                        let worker_clone = worker.clone();
                        let settings_clone = settings.clone();
                        let state_stream_c2 = state_and_stream_clone.clone();
                        let cancel_c2 = cancel_flag.clone();
                        let curr_req_c2 = current_req_id.clone();

                        // Run synth task
                        let synth_result = (|| -> Result<(), Box<dyn std::error::Error>> {
                            let (python_bin, worker_script, default_voice, model_dir) = {
                                let s = settings_clone.lock().unwrap();
                                (
                                    s.python_bin.clone(),
                                    s.worker_script.clone(),
                                    s.default_voice.clone(),
                                    s.model_dir.clone(),
                                )
                            };

                            let mut pw_guard = worker_clone.lock().unwrap();
                            if pw_guard.is_none() {
                                let script_path = worker_script.map(PathBuf::from).unwrap_or_else(resolve_worker_script);
                                *pw_guard = Some(PythonWorker::new(
                                    &python_bin,
                                    &script_path,
                                    &default_voice,
                                    model_dir.as_deref(),
                                )?);
                            }

                            let pw = pw_guard.as_mut().unwrap();
                            let mut writer_guard = {
                                let g = state_stream_c2.lock().unwrap();
                                g.1.try_clone()?
                            };

                            pw.synth(&text, &mut writer_guard, req_id, meta, cancel_c2)?;

                            let audio = AudioFrame {
                                sample_rate: 24000,
                                channels: 1,
                                format: SampleFormat::F32LE,
                                samples: vec![],
                            };
                            send_adapter_msg(
                                &mut writer_guard,
                                &AdapterMsg::ResponseAudio {
                                    req_id,
                                    audio,
                                    meta: None,
                                    flags: FLAG_STREAM_END,
                                },
                            )?;

                            Ok(())
                        })();

                        *curr_req_c2.lock().unwrap() = None;

                        let mut guard = state_stream_c2.lock().unwrap();
                        guard.0 = AdapterState::IDLE;
                        let _ = send_adapter_msg(
                            &mut guard.1,
                            &AdapterMsg::StateChanged {
                                state: AdapterState::IDLE,
                            },
                        );

                        if let Err(e) = synth_result {
                            if !cancel_flag.load(Ordering::SeqCst) {
                                let _ = send_adapter_msg(
                                    &mut guard.1,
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
                        let mut guard = state_and_stream_clone.lock().unwrap();
                        let _ = send_adapter_msg(
                            &mut guard.1,
                            &AdapterMsg::Error {
                                req_id: None,
                                code: 400,
                                message: "Invalid request type for TTS adapter".into(),
                            },
                        );
                    }
                }
            }
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_settings_default() {
        let settings = Settings::default();
        assert_eq!(settings.python_bin, "python3");
        assert_eq!(settings.default_voice, "heart-nano");
        assert_eq!(settings.sample_rate, 24000);
        assert!(!settings.preload);
    }
}
