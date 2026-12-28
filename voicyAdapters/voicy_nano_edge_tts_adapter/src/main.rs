use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::Value;
use voicy_protocol::{
    recv_core_msg, recv_adapter_msg, send_core_msg, send_adapter_msg,
    AdapterMsg, AdapterStage, AdapterState, AudioFrame, CoreMsg, SampleFormat,
    FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

struct PythonWorker {
    child: Child,
}

impl PythonWorker {
    fn new(python_bin: &str, script_path: &Path) -> Result<Self, String> {
        let child = Command::new(python_bin)
            .arg(script_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("Failed to spawn python worker: {}", e))?;
        Ok(Self { child })
    }

    fn send_cmd(&mut self, cmd: &Value) -> Result<(), String> {
        let stdin = self.child.stdin.as_mut().ok_or("Worker stdin not available")?;
        let mut json_str = serde_json::to_string(cmd).map_err(|e| e.to_string())?;
        json_str.push('\n');
        stdin
            .write_all(json_str.as_bytes())
            .map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())?;
        Ok(())
    }

    fn read_frame(&mut self) -> Result<(u8, Vec<u8>), String> {
        let stdout = self.child.stdout.as_mut().ok_or("Worker stdout not available")?;
        let mut tag_buf = [0u8; 1];
        stdout.read_exact(&mut tag_buf).map_err(|e| format!("Failed to read frame tag: {}", e))?;
        let tag = tag_buf[0];

        let mut len_buf = [0u8; 4];
        stdout.read_exact(&mut len_buf).map_err(|e| format!("Failed to read frame length: {}", e))?;
        let len = u32::from_le_bytes(len_buf) as usize;

        let mut payload = vec![0u8; len];
        stdout.read_exact(&mut payload).map_err(|e| format!("Failed to read frame payload: {}", e))?;

        Ok((tag, payload))
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct AdapterStateContext {
    state: AdapterState,
    worker: Option<PythonWorker>,
    model_loaded: bool,
}

impl AdapterStateContext {
    fn transition(
        &mut self,
        new_state: AdapterState,
        writer: &mut impl Write,
    ) -> Result<(), String> {
        let valid = match (self.state, new_state) {
            (AdapterState::LAZY, AdapterState::IDLE) | (AdapterState::LAZY, AdapterState::HALT) => true,
            (AdapterState::IDLE, AdapterState::BUSY)
            | (AdapterState::IDLE, AdapterState::SUSPEND)
            | (AdapterState::IDLE, AdapterState::HALT) => true,
            (AdapterState::BUSY, AdapterState::IDLE) | (AdapterState::BUSY, AdapterState::HALT) => true,
            (AdapterState::SUSPEND, AdapterState::IDLE) | (AdapterState::SUSPEND, AdapterState::HALT) => true,
            _ => false,
        };

        if !valid {
            return Err(format!("Invalid state transition from {:?} to {:?}", self.state, new_state));
        }

        self.state = new_state;
        send_adapter_msg(writer, &AdapterMsg::StateChanged { state: new_state })
            .map_err(|e| e.to_string())?;

        if matches!(new_state, AdapterState::SUSPEND | AdapterState::HALT) {
            if let Some(mut w) = self.worker.take() {
                w.kill();
            }
            self.model_loaded = false;
        }

        Ok(())
    }
}

fn resolve_worker_script() -> PathBuf {
    if let Ok(env_path) = env::var("VOICY_NANO_EDGE_WORKER") {
        return PathBuf::from(env_path);
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("../../voicyAdapters/voicy_nano_edge_tts_adapter/python/worker.py");
            if candidate.exists() {
                return candidate;
            }
            let candidate2 = parent.join("python/worker.py");
            if candidate2.exists() {
                return candidate2;
            }
        }
    }
    PathBuf::from("python/worker.py")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let adapter_id = env::var("VOICY_ADAPTER_ID")
        .unwrap_or_else(|_| "nano_edge_tts_adapter".to_string());

    let socket_path = match env::var("XDG_RUNTIME_DIR") {
        Ok(dir) if !dir.trim().is_empty() => format!("{}/voicyAdapter.sock", dir),
        _ => "/tmp/voicyAdapter.sock".to_string(),
    };

    let stream = std::os::unix::net::UnixStream::connect(&socket_path)
        .map_err(|e| format!("Failed to connect to socket {}: {}", socket_path, e))?;
    let writer_stream = stream
        .try_clone()
        .map_err(|e| format!("Failed to clone stream: {}", e))?;
    let mut reader = stream;
    let mut writer = writer_stream;

    send_adapter_msg(
        &mut writer,
        &AdapterMsg::Hello {
            id: adapter_id,
            stage: AdapterStage::TTS,
        },
    )?;

    let mut state_ctx = AdapterStateContext {
        state: AdapterState::LAZY,
        worker: None,
        model_loaded: false,
    };

    state_ctx.transition(AdapterState::IDLE, &mut writer)?;

    let state_arc = Arc::new(Mutex::new(state_ctx));
    let writer_arc = Arc::new(Mutex::new(writer));

    let python_bin = "python3".to_string();
    let worker_script = resolve_worker_script();
    let mut model_dir = "".to_string();
    let mut backend = "onnx".to_string();
    let mut default_voice = "af_heart".to_string();
    let mut sample_rate: u32 = 24000;
    let mut preload = false;

    let cancel_flag = Arc::new(AtomicBool::new(false));

    loop {
        let core_msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            _ => break,
        };

        match core_msg {
            CoreMsg::Ping => {
                let w_arc = writer_arc.clone();
                let mut w = w_arc.lock().unwrap();
                let _ = send_adapter_msg(&mut *w, &AdapterMsg::Pong { name: "nano_edge_tts".into() });
            }
            CoreMsg::Suspend => {
                let s_arc = state_arc.clone();
                let w_arc = writer_arc.clone();
                let mut s = s_arc.lock().unwrap();
                let mut w = w_arc.lock().unwrap();
                let _ = s.transition(AdapterState::SUSPEND, &mut *w);
            }
            CoreMsg::Resume => {
                let s_arc = state_arc.clone();
                let w_arc = writer_arc.clone();
                let mut s = s_arc.lock().unwrap();
                let mut w = w_arc.lock().unwrap();
                let _ = s.transition(AdapterState::IDLE, &mut *w);
            }
            CoreMsg::Halt => {
                let s_arc = state_arc.clone();
                let w_arc = writer_arc.clone();
                let mut s = s_arc.lock().unwrap();
                let mut w = w_arc.lock().unwrap();
                let _ = s.transition(AdapterState::HALT, &mut *w);
                break;
            }
            CoreMsg::Cancel { req_id } => {
                cancel_flag.store(true, Ordering::SeqCst);
                let s_arc = state_arc.clone();
                let w_arc = writer_arc.clone();
                let mut s = s_arc.lock().unwrap();
                let mut w = w_arc.lock().unwrap();

                if let Some(mut worker) = s.worker.take() {
                    worker.kill();
                }
                s.model_loaded = false;

                let _ = send_adapter_msg(
                    &mut *w,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 499,
                        message: "Cancelled".into(),
                    },
                );
                let _ = s.transition(AdapterState::IDLE, &mut *w);
            }
            CoreMsg::Init { config } => {
                if let Some(settings) = config.get("settings") {
                    if let Some(v) = settings.get("python_bin").and_then(|x| x.as_str()) {
                        let _ = v;
                    }
                    if let Some(v) = settings.get("model_dir").and_then(|x| x.as_str()) {
                        model_dir = v.to_string();
                    }
                    if let Some(v) = settings.get("backend").and_then(|x| x.as_str()) {
                        backend = v.to_string();
                    }
                    if let Some(v) = settings.get("default_voice").and_then(|x| x.as_str()) {
                        default_voice = v.to_string();
                    }
                    if let Some(v) = settings.get("sample_rate").and_then(|x| x.as_u64()) {
                        sample_rate = v as u32;
                    }
                    if let Some(v) = settings.get("preload").and_then(|x| x.as_bool()) {
                        preload = v;
                    }
                }

                if let Some(models) = config.get("models") {
                    if let Some(active) = models.get("active").and_then(|x| x.as_str()) {
                        if let Some(m) = models.get(active) {
                            if let Some(path) = m.get("path").or_else(|| m.get("model_dir")).and_then(|x| x.as_str()) {
                                model_dir = path.to_string();
                            }
                        }
                    }
                }

                if preload {
                    let s_arc = state_arc.clone();
                    let mut s = s_arc.lock().unwrap();
                    if s.worker.is_none() {
                        match PythonWorker::new(&python_bin, &worker_script) {
                            Ok(mut w) => {
                                let load_cmd = serde_json::json!({
                                    "cmd": "load",
                                    "model_dir": model_dir,
                                    "backend": backend,
                                    "voice": default_voice
                                });
                                let _ = w.send_cmd(&load_cmd);
                                let _ = w.read_frame();
                                s.worker = Some(w);
                                s.model_loaded = true;
                            }
                            Err(e) => {
                                eprintln!("Failed to preload worker: {}", e);
                            }
                        }
                    }
                }
            }
            CoreMsg::RequestText { req_id, text, meta } => {
                cancel_flag.store(false, Ordering::SeqCst);
                let s_arc = state_arc.clone();
                let w_arc = writer_arc.clone();

                {
                    let mut s = s_arc.lock().unwrap();
                    let mut w = w_arc.lock().unwrap();
                    if let Err(e) = s.transition(AdapterState::BUSY, &mut *w) {
                        let _ = send_adapter_msg(
                            &mut *w,
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 500,
                                message: e,
                            },
                        );
                        continue;
                    }
                }

                let pb = python_bin.clone();
                let ws = worker_script.clone();
                let md = model_dir.clone();
                let bk = backend.clone();
                let dv = default_voice.clone();
                let cf = cancel_flag.clone();

                let s_arc_clone = s_arc.clone();
                let w_arc_clone = w_arc.clone();

                thread::spawn(move || {
                    let mut s = s_arc_clone.lock().unwrap();
                    if s.worker.is_none() {
                        match PythonWorker::new(&pb, &ws) {
                            Ok(mut w) => {
                                let load_cmd = serde_json::json!({
                                    "cmd": "load",
                                    "model_dir": md,
                                    "backend": bk,
                                    "voice": dv
                                });
                                if let Ok(()) = w.send_cmd(&load_cmd) {
                                    let _ = w.read_frame();
                                }
                                s.worker = Some(w);
                                s.model_loaded = true;
                            }
                            Err(e) => {
                                let mut writer = w_arc_clone.lock().unwrap();
                                let _ = send_adapter_msg(
                                    &mut *writer,
                                    &AdapterMsg::Error {
                                        req_id: Some(req_id),
                                        code: 500,
                                        message: format!("Worker spawn failed: {}", e),
                                    },
                                );
                                let _ = s.transition(AdapterState::IDLE, &mut *writer);
                                return;
                            }
                        }
                    }

                    let worker = s.worker.as_mut().unwrap();
                    let synth_cmd = serde_json::json!({
                        "cmd": "synth",
                        "req_id": req_id,
                        "text": text,
                        "voice": dv,
                        "speed": 1.0
                    });

                    if let Err(e) = worker.send_cmd(&synth_cmd) {
                        let mut writer = w_arc_clone.lock().unwrap();
                        let _ = send_adapter_msg(
                            &mut *writer,
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 500,
                                message: e,
                            },
                        );
                        let _ = s.transition(AdapterState::IDLE, &mut *writer);
                        return;
                    }

                    loop {
                        if cf.load(Ordering::SeqCst) {
                            break;
                        }
                        match worker.read_frame() {
                            Ok((tag, payload)) => {
                                if tag == b'A' {
                                    let mut writer = w_arc_clone.lock().unwrap();
                                    let audio_frame = AudioFrame {
                                        sample_rate,
                                        channels: 1,
                                        format: SampleFormat::F32LE,
                                        samples: payload,
                                    };
                                    let _ = send_adapter_msg(
                                        &mut *writer,
                                        &AdapterMsg::ResponseAudio {
                                            req_id,
                                            audio: audio_frame,
                                            meta: meta.clone(),
                                            flags: FLAG_STREAM_CHUNK,
                                        },
                                    );
                                } else if tag == b'E' {
                                    let mut writer = w_arc_clone.lock().unwrap();
                                    let audio_frame = AudioFrame {
                                        sample_rate,
                                        channels: 1,
                                        format: SampleFormat::F32LE,
                                        samples: vec![],
                                    };
                                    let _ = send_adapter_msg(
                                        &mut *writer,
                                        &AdapterMsg::ResponseAudio {
                                            req_id,
                                            audio: audio_frame,
                                            meta: meta.clone(),
                                            flags: FLAG_STREAM_END,
                                        },
                                    );
                                    break;
                                }
                            }
                            Err(_) => {
                                break;
                            }
                        }
                    }

                    let mut writer = w_arc_clone.lock().unwrap();
                    let _ = s.transition(AdapterState::IDLE, &mut *writer);
                });
            }
            _ => {
                let req_id = match core_msg {
                    CoreMsg::Cancel { req_id } => req_id,
                    CoreMsg::RequestAudio { req_id, .. } => req_id,
                    CoreMsg::RequestJson { req_id, .. } => req_id,
                    _ => 0,
                };
                let w_arc = writer_arc.clone();
                let mut w = w_arc.lock().unwrap();
                let _ = send_adapter_msg(
                    &mut *w,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Invalid request type for TTS adapter".into(),
                    },
                );
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn test_worker_script_resolution() {
        let script = resolve_worker_script();
        assert!(script.ends_with("worker.py") || script.to_str().unwrap().contains("worker.py"));
    }

    #[test]
    fn test_mock_python_worker() {
        let base_dir = std::env::temp_dir();
        let script_path = base_dir.join("voicy_worker_test.py");
        fs::write(
            &script_path,
            r#"
import sys, json
def send(tag, payload):
    sys.stdout.buffer.write(tag)
    sys.stdout.buffer.write(len(payload).to_bytes(4, 'little'))
    sys.stdout.buffer.write(payload)
    sys.stdout.buffer.flush()

while True:
    line = sys.stdin.readline()
    if not line: break
    req = json.loads(line.strip())
    if req.get("cmd") == "ping":
        send(b"J", b'{"ok":true}')
    elif req.get("cmd") == "load":
        send(b"J", b'{"ok":true,"sample_rate":24000}')
    elif req.get("cmd") == "synth":
        send(b"A", b'\x00\x00\x80\x3f')
        send(b"E", b'{"ok":true}')
"#,
        )
        .unwrap();

        let mut worker = PythonWorker::new("python3", &script_path).unwrap();
        worker.send_cmd(&serde_json::json!({"cmd": "ping"})).unwrap();
        let (tag, payload) = worker.read_frame().unwrap();
        assert_eq!(tag, b'J');
        assert!(String::from_utf8(payload).unwrap().contains("ok"));

        worker.send_cmd(&serde_json::json!({"cmd": "synth", "req_id": 1, "text": "hello"})).unwrap();
        let (tag1, _) = worker.read_frame().unwrap();
        assert_eq!(tag1, b'A');
        let (tag2, _) = worker.read_frame().unwrap();
        assert_eq!(tag2, b'E');

        worker.kill();
        let _ = fs::remove_file(script_path);
    }

    #[test]
    fn test_unix_listener_handshake() {
        let base_dir = std::env::temp_dir();
        let sock_path = base_dir.join("test_voicy.sock");
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let sock_path_clone = sock_path.clone();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let msg = recv_core_msg(&mut stream).unwrap();
            match msg {
                Some(CoreMsg::Ping) => {
                    send_adapter_msg(
                        &mut stream,
                        &AdapterMsg::Pong { name: "test".into() },
                    )
                    .unwrap();
                }
                _ => panic!("Expected Ping"),
            }
        });

        let mut client = std::os::unix::net::UnixStream::connect(&sock_path_clone).unwrap();
        send_core_msg(&mut client, &CoreMsg::Ping).unwrap();
        let resp = recv_adapter_msg(&mut client).unwrap();
        match resp {
            Some(AdapterMsg::Pong { name }) => assert_eq!(name, "test"),
            _ => panic!("Expected Pong"),
        }

        handle.join().unwrap();
        let _ = fs::remove_file(&sock_path);
    }
}
