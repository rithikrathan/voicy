use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState, AudioFrame, CoreMsg,
    SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

#[derive(Debug, Serialize, Deserialize)]
struct WorkerResponse {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    sample_rate: Option<u32>,
    #[serde(default)]
    voices: Option<Vec<String>>,
}

struct WorkerProcess {
    child: Child,
    stdin: fs::File,
    stdout: fs::File,
    stderr_thread: Option<thread::JoinHandle<()>>,
}

impl WorkerProcess {
    fn new(python_bin: &str, script_path: &Path) -> io::Result<Self> {
        let mut child = Command::new(python_bin)
            .arg(script_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdin_handle = child.stdin.take().unwrap();
        let stdout_handle = child.stdout.take().unwrap();
        let stderr_handle = child.stderr.take().unwrap();

        // Convert to std::fs::File using raw descriptors on unix without libc dependency
        #[cfg(unix)]
        {
            use std::os::unix::io::{AsRawFd, FromRawFd};
            let stdin_fd = stdin_handle.as_raw_fd();
            let stdout_fd = stdout_handle.as_raw_fd();
            let stderr_fd = stderr_handle.as_raw_fd();

            // SAFETY: duplicating fds for fs::File ownership
            let stdin_dup = unsafe { libc_dup(stdin_fd) };
            let stdout_dup = unsafe { libc_dup(stdout_fd) };
            let stderr_dup = unsafe { libc_dup(stderr_fd) };

            let stdin_file = unsafe { fs::File::from_raw_fd(stdin_dup) };
            let stdout_file = unsafe { fs::File::from_raw_fd(stdout_dup) };
            let stderr_file = unsafe { fs::File::from_raw_fd(stderr_dup) };

            let stderr_thread = thread::spawn(move || {
                let reader = io::BufReader::new(stderr_file);
                use std::io::BufRead;
                for line in reader.lines() {
                    if let Ok(l) = line {
                        eprintln!("[kokoro-worker stderr] {}", l);
                    } else {
                        break;
                    }
                }
            });

            Ok(Self {
                child,
                stdin: stdin_file,
                stdout: stdout_file,
                stderr_thread: Some(stderr_thread),
            })
        }

        #[cfg(not(unix))]
        {
            Err(io::Error::new(io::ErrorKind::Other, "Unix required for this adapter"))
        }
    }

    fn send_command(&mut self, cmd: &serde_json::Value) -> io::Result<()> {
        let mut s = serde_json::to_string(cmd)?;
        s.push('\n');
        self.stdin.write_all(s.as_bytes())?;
        self.stdin.flush()?;
        Ok(())
    }

    fn read_frame(&mut self) -> io::Result<(u8, Vec<u8>)> {
        let mut tag_buf = [0u8; 1];
        self.stdout.read_exact(&mut tag_buf)?;
        let tag = tag_buf[0];

        let mut len_buf = [0u8; 4];
        self.stdout.read_exact(&mut len_buf)?;
        let len = u32::from_be_bytes(len_buf) as usize;

        let mut payload = vec![0u8; len];
        self.stdout.read_exact(&mut payload)?;
        Ok((tag, payload))
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
unsafe fn libc_dup(fd: std::os::unix::io::RawFd) -> std::os::unix::io::RawFd {
    // extern "C" { fn dup(oldfd: std::os::raw::c_int) -> std::os::raw::c_int; }
    // dup via libc FFI without external crate dependency
    #[link(name = "c")]
    extern "C" {
        fn dup(oldfd: std::os::raw::c_int) -> std::os::raw::c_int;
    }
    dup(fd)
}

struct AdapterContext {
    worker: Option<WorkerProcess>,
    python_bin: String,
    worker_script: PathBuf,
    model_path: String,
    voices_path: String,
    backend: String,
    default_voice: String,
    language: String,
    speed: f32,
    sample_rate: u32,
    loaded: bool,
}

impl AdapterContext {
    fn new() -> Self {
        let python_bin = env::var("VOICY_PYTHON_BIN").unwrap_or_else(|_| "python3".into());
        let worker_script = match env::var("VOICY_KOKORO_WORKER") {
            Ok(p) => PathBuf::from(p),
            Err(_) => {
                let current_exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
                let mut path = current_exe;
                path.pop();
                path.push("python");
                path.push("worker.py");
                if path.exists() {
                    path
                } else {
                    PathBuf::from("python/worker.py")
                }
            }
        };

        Self {
            worker: None,
            python_bin,
            worker_script,
            model_path: "kokoro-v1.0.onnx".into(),
            voices_path: "voices-v1.0.bin".into(),
            backend: "onnx".into(),
            default_voice: "af_heart".into(),
            language: "en-us".into(),
            speed: 1.0,
            sample_rate: 24000,
            loaded: false,
        }
    }

    fn apply_config(&mut self, config: &serde_json::Value) {
        if let Some(settings) = config.get("settings") {
            if let Some(v) = settings.get("python_bin").and_then(|x| x.as_str()) {
                self.python_bin = v.to_string();
            }
            if let Some(v) = settings.get("worker_script").and_then(|x| x.as_str()) {
                self.worker_script = PathBuf::from(v);
            }
            if let Some(v) = settings.get("model_path").and_then(|x| x.as_str()) {
                self.model_path = v.to_string();
            }
            if let Some(v) = settings.get("voices_path").and_then(|x| x.as_str()) {
                self.voices_path = v.to_string();
            }
            if let Some(v) = settings.get("backend").and_then(|x| x.as_str()) {
                self.backend = v.to_string();
            }
            if let Some(v) = settings.get("default_voice").and_then(|x| x.as_str()) {
                self.default_voice = v.to_string();
            }
            if let Some(v) = settings.get("language").and_then(|x| x.as_str()) {
                self.language = v.to_string();
            }
            if let Some(v) = settings.get("speed").and_then(|x| x.as_f64()) {
                self.speed = v as f32;
            }
            if let Some(v) = settings.get("sample_rate").and_then(|x| x.as_u64()) {
                self.sample_rate = v as u32;
            }
        }
    }

    fn ensure_worker(&mut self) -> io::Result<()> {
        if self.worker.is_none() {
            let worker = WorkerProcess::new(&self.python_bin, &self.worker_script)?;
            self.worker = Some(worker);
            self.loaded = false;
        }
        Ok(())
    }

    fn load_model(&mut self) -> Result<(), String> {
        self.ensure_worker().map_err(|e| e.to_string())?;
        let worker = self.worker.as_mut().unwrap();

        let cmd = serde_json::json!({
            "cmd": "load",
            "backend": self.backend,
            "model_path": self.model_path,
            "voices_path": self.voices_path,
            "voice": self.default_voice,
            "lang": self.language,
            "sample_rate": self.sample_rate
        });

        worker.send_command(&cmd).map_err(|e| e.to_string())?;
        let (tag, payload) = worker.read_frame().map_err(|e| e.to_string())?;
        if tag == b'J' {
            let resp: WorkerResponse = serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
            if resp.ok {
                if let Some(sr) = resp.sample_rate {
                    self.sample_rate = sr;
                }
                self.loaded = true;
                Ok(())
            } else {
                Err(resp.error.unwrap_or_else(|| "Unknown load error".into()))
            }
        } else {
            Err(format!("Unexpected tag {:?} during load", tag))
        }
    }

    fn unload(&mut self) {
        if let Some(ref mut worker) = self.worker {
            let _ = worker.send_command(&serde_json::json!({"cmd": "unload"}));
            let _ = worker.read_frame();
            // Immediate kill and reap
            let mut w_to_kill = self.worker.take().unwrap();
            w_to_kill.kill();
        }
        self.worker = None;
        self.loaded = false;
    }
}

fn main() -> io::Result<()> {
    let adapter_id = env::var("VOICY_ADAPTER_ID")
        .unwrap_or_else(|_| "voicy_kokoro_tts_adapter".into());

    let socket_path_env = env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| "".into());
    let socket_path = if socket_path_env.trim().is_empty() {
        "/tmp/voicyAdapter.sock".into()
    } else {
        format!("{}/voicyAdapter.sock", socket_path_env)
    };

    let _stage_arg = env::args().position(|arg| arg == "--stage");
    let stage = AdapterStage::TTS;

    let mut stream = match std::os::unix::net::UnixStream::connect(&socket_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to connect to socket {}: {}", socket_path, e);
            return Err(e);
        }
    };
    let stream_clone = stream.try_clone()?;
    let mut writer = stream_clone;

    // Send Hello first
    let hello = AdapterMsg::Hello {
        id: adapter_id.clone(),
        stage,
    };
    send_adapter_msg(&mut writer, &hello)?;

    // Transition to IDLE via try_transition
    let mut state_enum = AdapterState::LAZY;
    state_enum.try_transition(AdapterState::IDLE)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("State transition failed: {:?}", e)))?;
    send_adapter_msg(&mut writer, &AdapterMsg::StateChanged { state: AdapterState::IDLE })?;

    let state = Arc::new(Mutex::new((AdapterState::IDLE, stream)));
    let context = Arc::new(Mutex::new(AdapterContext::new()));
    let cancel_flag = Arc::new(AtomicBool::new(false));

    loop {
        let mut guard = state.lock().unwrap();
        let stream_ref = &mut guard.1;
        let core_msg = match recv_core_msg(stream_ref) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) => {
                eprintln!("Error receiving core msg: {}", e);
                break;
            }
        };
        drop(guard);

        match core_msg {
            CoreMsg::Ping => {
                let mut guard = state.lock().unwrap();
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::Pong { name: adapter_id.clone() });
            }
            CoreMsg::Init { config } => {
                let mut ctx = context.lock().unwrap();
                ctx.apply_config(&config);

                let preload = config.get("settings")
                    .and_then(|s| s.get("preload"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                if preload {
                    if let Err(e) = ctx.load_model() {
                        let mut guard = state.lock().unwrap();
                        let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::Error {
                            req_id: None,
                            code: 500,
                            message: format!("Preload failed: {}", e),
                        });
                    }
                }
            }
            CoreMsg::Suspend => {
                let mut ctx = context.lock().unwrap();
                ctx.unload();

                let mut guard = state.lock().unwrap();
                guard.0.try_transition(AdapterState::SUSPEND).ok();
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::SUSPEND });
            }
            CoreMsg::Resume => {
                let mut guard = state.lock().unwrap();
                guard.0.try_transition(AdapterState::IDLE).ok();
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
            }
            CoreMsg::Halt => {
                let mut ctx = context.lock().unwrap();
                ctx.unload();

                let mut guard = state.lock().unwrap();
                guard.0.try_transition(AdapterState::HALT).ok();
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::HALT });
                break;
            }
            CoreMsg::Cancel { req_id } => {
                cancel_flag.store(true, Ordering::SeqCst);
                let mut ctx = context.lock().unwrap();
                ctx.unload();

                let mut guard = state.lock().unwrap();
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::Error {
                    req_id: Some(req_id),
                    code: 499,
                    message: "Cancelled".into(),
                });
                guard.0.try_transition(AdapterState::IDLE).ok();
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
            }
            CoreMsg::RequestText { req_id, text, meta } => {
                cancel_flag.store(false, Ordering::SeqCst);

                {
                    let mut guard = state.lock().unwrap();
                    guard.0.try_transition(AdapterState::BUSY).ok();
                    let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::BUSY });
                }

                let context_clone = Arc::clone(&context);
                let state_clone = Arc::clone(&state);
                let cancel_clone = Arc::clone(&cancel_flag);

                let (voice_val, speed_val, lang_val) = {
                    let ctx = context.lock().unwrap();
                    let v = meta.as_ref().and_then(|m| m.get("voice")).and_then(|x| x.as_str()).unwrap_or(&ctx.default_voice).to_string();
                    let s = meta.as_ref().and_then(|m| m.get("speed")).and_then(|x| x.as_f64()).map(|x| x as f32).unwrap_or(ctx.speed);
                    let l = meta.as_ref().and_then(|m| m.get("lang")).and_then(|x| x.as_str()).unwrap_or(&ctx.language).to_string();
                    (v, s, l)
                };

                thread::spawn(move || {
                    let res = (|| -> Result<(), String> {
                        let mut ctx = context_clone.lock().unwrap();
                        if !ctx.loaded {
                            ctx.load_model()?;
                        }
                        let default_sr = ctx.sample_rate;
                        let worker = ctx.worker.as_mut().ok_or("Worker not running")?;

                        let cmd = serde_json::json!({
                            "cmd": "synth",
                            "req_id": req_id,
                            "text": text,
                            "voice": voice_val,
                            "speed": speed_val,
                            "lang": lang_val
                        });

                        worker.send_command(&cmd).map_err(|e| e.to_string())?;

                        loop {
                            if cancel_clone.load(Ordering::SeqCst) {
                                return Err("Cancelled".into());
                            }
                            let (tag, payload) = worker.read_frame().map_err(|e| e.to_string())?;
                            if tag == b'A' {
                                if cancel_clone.load(Ordering::SeqCst) {
                                    return Err("Cancelled".into());
                                }
                                let audio = AudioFrame {
                                    sample_rate: default_sr,
                                    channels: 1,
                                    format: SampleFormat::F32LE,
                                    samples: payload,
                                };
                                let mut guard = state_clone.lock().unwrap();
                                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::ResponseAudio {
                                    req_id,
                                    audio,
                                    meta: None,
                                    flags: FLAG_STREAM_CHUNK,
                                });
                            } else if tag == b'E' {
                                let resp: WorkerResponse = serde_json::from_slice(&payload).unwrap_or(WorkerResponse {
                                    ok: true,
                                    error: None,
                                    sample_rate: None,
                                    voices: None,
                                });
                                if !resp.ok {
                                    return Err(resp.error.unwrap_or_else(|| "Synthesis error".into()));
                                }
                                let sr = resp.sample_rate.unwrap_or(default_sr);
                                let audio = AudioFrame {
                                    sample_rate: sr,
                                    channels: 1,
                                    format: SampleFormat::F32LE,
                                    samples: vec![],
                                };
                                let mut guard = state_clone.lock().unwrap();
                                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::ResponseAudio {
                                    req_id,
                                    audio,
                                    meta: None,
                                    flags: FLAG_STREAM_END,
                                });
                                break;
                            }
                        }
                        Ok(())
                    })();

                    if let Err(e) = res {
                        let mut guard = state_clone.lock().unwrap();
                        let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: if e == "Cancelled" { 499 } else { 500 },
                            message: e,
                        });
                    }

                    let mut guard = state_clone.lock().unwrap();
                    guard.0.try_transition(AdapterState::IDLE).ok();
                    let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
                });
            }
            _ => {}
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_context_defaults() {
        let ctx = AdapterContext::new();
        assert_eq!(ctx.backend, "onnx");
        assert_eq!(ctx.default_voice, "af_heart");
        assert_eq!(ctx.sample_rate, 24000);
    }

    #[test]
    fn test_apply_config() {
        let mut ctx = AdapterContext::new();
        let config = serde_json::json!({
            "settings": {
                "backend": "pytorch",
                "default_voice": "bf_emma",
                "speed": 1.2
            }
        });
        ctx.apply_config(&config);
        assert_eq!(ctx.backend, "pytorch");
        assert_eq!(ctx.default_voice, "bf_emma");
        assert_eq!(ctx.speed, 1.2);
    }
}
