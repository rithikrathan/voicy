use std::env;
use std::fs;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState,
    AudioFrame, CoreMsg, SampleFormat, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

struct WorkerManager {
    child: Option<Child>,
    python_bin: String,
    script_path: String,
    model_dir: Option<String>,
}

impl WorkerManager {
    fn new(settings: &Value) -> Self {
        let python_bin = settings
            .get("python_bin")
            .and_then(|v| v.as_str())
            .unwrap_or("python3")
            .to_string();

        let script_path = if let Some(s) = settings.get("worker_script").and_then(|v| v.as_str()) {
            s.to_string()
        } else if let Ok(s) = env::var("VOICY_SUPERTONIC_WORKER") {
            s
        } else {
            let exe_dir = env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .unwrap_or_else(|| PathBuf::from("."));
            
            let candidate1 = exe_dir.join("python/worker.py");
            let candidate2 = PathBuf::from("python/worker.py");
            let candidate3 = PathBuf::from("voicyAdapters/voicy_supertonic_tts_adapter/python/worker.py");

            if candidate1.exists() {
                candidate1.to_string_lossy().into_owned()
            } else if candidate2.exists() {
                candidate2.to_string_lossy().into_owned()
            } else if candidate3.exists() {
                candidate3.to_string_lossy().into_owned()
            } else {
                "python/worker.py".to_string()
            }
        };

        let model_dir = settings
            .get("model_dir")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        Self {
            child: None,
            python_bin,
            script_path,
            model_dir,
        }
    }

    fn ensure_spawned(&mut self) -> io::Result<()> {
        if self.child.is_some() {
            return Ok(());
        }
        eprintln!("[adapter] Spawning python worker: {} {}", self.python_bin, self.script_path);
        let mut cmd = Command::new(&self.python_bin);
        let child = cmd.arg(&self.script_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        self.child = Some(child);
        Ok(())
    }

    fn kill_and_reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            eprintln!("[adapter] Killing python worker child PID {}", child.id());
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn send_command(&mut self, cmd_obj: &Value) -> io::Result<Value> {
        self.ensure_spawned()?;
        let child = self.child.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Other, "Python worker not running")
        })?;

        let stdin = child.stdin.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Other, "Failed to get stdin of python worker")
        })?;
        let stdout = child.stdout.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Other, "Failed to get stdout of python worker")
        })?;

        let line = serde_json::to_string(cmd_obj)? + "\n";
        stdin.write_all(line.as_bytes())?;
        stdin.flush()?;

        let mut tag_buf = [0u8; 1];
        stdout.read_exact(&mut tag_buf)?;
        let tag = tag_buf[0];

        let mut len_buf = [0u8; 4];
        stdout.read_exact(&mut len_buf)?;
        let length = u32::from_le_bytes(len_buf) as usize;

        let mut data_buf = vec![0u8; length];
        stdout.read_exact(&mut data_buf)?;

        if tag == b'J' {
            let val: Value = serde_json::from_slice(&data_buf)?;
            Ok(val)
        } else {
            Err(io::Error::new(
                io::ErrorKind::Other,
                format!("Unexpected response tag {}", tag),
            ))
        }
    }
}

impl Drop for WorkerManager {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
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

    let stream = std::os::unix::net::UnixStream::connect(&socket_path)
        .or_else(|_| std::os::unix::net::UnixStream::connect("/tmp/voicyAdapter.sock"))?;
    let stream_clone = stream.try_clone()?;

    let adapter_id = env::var("VOICY_ADAPTER_ID")
        .unwrap_or_else(|_| "supertonic_tts_adapter".to_string());
    
    let mut stage = AdapterStage::TTS;
    let args: Vec<String> = env::args().collect();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--stage" && i + 1 < args.len() {
            let s = args[i + 1].to_lowercase();
            stage = match s.as_str() {
                "stt" => AdapterStage::STT,
                "tts" => AdapterStage::TTS,
                "textpreprocess" | "text_preprocess" => AdapterStage::TextPreprocess,
                "textpostprocess" | "text_postprocess" => AdapterStage::TextPostprocess,
                _ => AdapterStage::TTS,
            };
        }
        i += 1;
    }
    if let Ok(env_stage) = env::var("VOICY_ADAPTER_STAGE") {
        let s = env_stage.to_lowercase();
        stage = match s.as_str() {
            "stt" => AdapterStage::STT,
            "tts" => AdapterStage::TTS,
            "textpreprocess" | "text_preprocess" => AdapterStage::TextPreprocess,
            "textpostprocess" | "text_postprocess" => AdapterStage::TextPostprocess,
            _ => stage,
        };
    }

    let mut writer = stream;
    let reader = BufReader::new(stream_clone);

    send_adapter_msg(&mut writer, &AdapterMsg::Hello { id: adapter_id, stage })?;
    send_adapter_msg(&mut writer, &AdapterMsg::StateChanged { state: AdapterState::IDLE })?;

    let state = Arc::new(Mutex::new((AdapterState::IDLE, writer)));
    let worker_manager: Arc<Mutex<WorkerManager>> = Arc::new(Mutex::new(WorkerManager::new(&Value::Null)));
    let active_cancel_flag = Arc::new(AtomicBool::new(false));
    let active_req_id = Arc::new(Mutex::new(None::<u64>));

    let mut reader_buf = reader;
    loop {
        match recv_core_msg(&mut reader_buf) {
            Ok(Some(msg)) => {
                match msg {
                    CoreMsg::Ping => {
                        let mut st = state.lock().unwrap();
                        send_adapter_msg(&mut st.1, &AdapterMsg::Pong { name: "supertonic_tts".into() })?;
                    }
                    CoreMsg::Suspend => {
                        let mut wm = worker_manager.lock().unwrap();
                        wm.kill_and_reap();
                        let mut st = state.lock().unwrap();
                        st.0 = AdapterState::SUSPEND;
                        send_adapter_msg(&mut st.1, &AdapterMsg::StateChanged { state: AdapterState::SUSPEND })?;
                    }
                    CoreMsg::Resume => {
                        let mut st = state.lock().unwrap();
                        st.0 = AdapterState::IDLE;
                        send_adapter_msg(&mut st.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE })?;
                    }
                    CoreMsg::Halt => {
                        let mut st = state.lock().unwrap();
                        st.0 = AdapterState::HALT;
                        send_adapter_msg(&mut st.1, &AdapterMsg::StateChanged { state: AdapterState::HALT })?;
                        let mut wm = worker_manager.lock().unwrap();
                        wm.kill_and_reap();
                        break;
                    }
                    CoreMsg::Cancel { req_id } => {
                        let current_req = *active_req_id.lock().unwrap();
                        if current_req == Some(req_id) {
                            active_cancel_flag.store(true, Ordering::SeqCst);
                            let mut wm = worker_manager.lock().unwrap();
                            wm.kill_and_reap();
                        }
                        let mut st = state.lock().unwrap();
                        st.0 = AdapterState::IDLE;
                        send_adapter_msg(&mut st.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE })?;
                        send_adapter_msg(
                            &mut st.1,
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 499,
                                message: "Cancelled".into(),
                            },
                        )?;
                    }
                    CoreMsg::Init { config } => {
                        let settings = config.get("settings").cloned().unwrap_or(Value::Null);
                        let mut wm = worker_manager.lock().unwrap();
                        *wm = WorkerManager::new(&settings);
                        
                        let preload = settings.get("preload").and_then(|v| v.as_bool()).unwrap_or(false);
                        if preload {
                            let mut load_cmd = serde_json::json!({"cmd": "load"});
                            if let Some(md) = &wm.model_dir {
                                load_cmd["model_dir"] = Value::String(md.clone());
                            }
                            let _ = wm.send_command(&load_cmd);
                        }

                        let mut st = state.lock().unwrap();
                        send_adapter_msg(&mut st.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE })?;
                    }
                    CoreMsg::RequestText { req_id, text, meta } => {
                        {
                            let mut st = state.lock().unwrap();
                            st.0 = AdapterState::BUSY;
                            send_adapter_msg(&mut st.1, &AdapterMsg::StateChanged { state: AdapterState::BUSY })?;
                        }
                        *active_req_id.lock().unwrap() = Some(req_id);
                        active_cancel_flag.store(false, Ordering::SeqCst);

                        let wm_clone = worker_manager.clone();
                        let state_clone = state.clone();
                        let cancel_flag = active_cancel_flag.clone();
                        let req_id_clone = active_req_id.clone();

                        let mut wm = wm_clone.lock().unwrap();
                        
                        let mut load_cmd = serde_json::json!({"cmd": "load"});
                        if let Some(md) = &wm.model_dir {
                            load_cmd["model_dir"] = Value::String(md.clone());
                        }
                        if let Err(e) = wm.send_command(&load_cmd) {
                            let mut st = state_clone.lock().unwrap();
                            st.0 = AdapterState::IDLE;
                            let _ = send_adapter_msg(&mut st.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
                            let _ = send_adapter_msg(
                                &mut st.1,
                                &AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: 500,
                                    message: format!("Failed to load model in worker: {}", e),
                                },
                            );
                            *req_id_clone.lock().unwrap() = None;
                            continue;
                        }

                        let synth_cmd = serde_json::json!({
                            "cmd": "synth",
                            "req_id": req_id,
                            "text": text,
                            "voice": "M1",
                            "lang": "en",
                            "speed": 1.05,
                            "steps": 5
                        });

                        if let Err(e) = wm.ensure_spawned() {
                            let mut st = state_clone.lock().unwrap();
                            st.0 = AdapterState::IDLE;
                            let _ = send_adapter_msg(&mut st.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
                            let _ = send_adapter_msg(
                                &mut st.1,
                                &AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: 500,
                                    message: format!("Worker spawn error: {}", e),
                                },
                            );
                            *req_id_clone.lock().unwrap() = None;
                            continue;
                        }

                        let child = wm.child.as_mut().unwrap();
                        let stdin = child.stdin.as_mut().unwrap();
                        let stdout = child.stdout.as_mut().unwrap();

                        let line = serde_json::to_string(&synth_cmd).unwrap() + "\n";
                        if let Err(e) = stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()) {
                            let mut st = state_clone.lock().unwrap();
                            st.0 = AdapterState::IDLE;
                            let _ = send_adapter_msg(&mut st.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
                            let _ = send_adapter_msg(
                                &mut st.1,
                                &AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: 500,
                                    message: format!("Worker write error: {}", e),
                                },
                            );
                            *req_id_clone.lock().unwrap() = None;
                            continue;
                        }

                        let mut sample_rate_val = 24000u32;
                        let mut errored = false;
                        let mut err_msg = String::new();

                        loop {
                            if cancel_flag.load(Ordering::SeqCst) {
                                errored = true;
                                err_msg = "Cancelled".to_string();
                                break;
                            }

                            let mut tag_buf = [0u8; 1];
                            if let Err(_) = stdout.read_exact(&mut tag_buf) {
                                errored = true;
                                err_msg = "Worker stdout closed unexpectedly".to_string();
                                break;
                            }
                            let tag = tag_buf[0];

                            let mut len_buf = [0u8; 4];
                            if let Err(_) = stdout.read_exact(&mut len_buf) {
                                errored = true;
                                err_msg = "Worker stdout closed unexpectedly".to_string();
                                break;
                            }
                            let length = u32::from_le_bytes(len_buf) as usize;

                            let mut data_buf = vec![0u8; length];
                            if let Err(_) = stdout.read_exact(&mut data_buf) {
                                errored = true;
                                err_msg = "Worker stdout closed unexpectedly".to_string();
                                break;
                            }

                            if tag == b'A' {
                                let audio_frame = AudioFrame {
                                    sample_rate: sample_rate_val,
                                    channels: 1,
                                    format: SampleFormat::F32LE,
                                    samples: data_buf,
                                };
                                let mut st = state_clone.lock().unwrap();
                                let _ = send_adapter_msg(
                                    &mut st.1,
                                    &AdapterMsg::ResponseAudio {
                                        req_id,
                                        audio: audio_frame,
                                        meta: meta.clone(),
                                        flags: FLAG_STREAM_CHUNK,
                                    },
                                );
                            } else if tag == b'E' {
                                if let Ok(val) = serde_json::from_slice::<Value>(&data_buf) {
                                    if val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                                        if let Some(sr) = val.get("sample_rate").and_then(|v| v.as_u64()) {
                                            sample_rate_val = sr as u32;
                                        }
                                    } else {
                                        errored = true;
                                        err_msg = val.get("error").and_then(|v| v.as_str()).unwrap_or("Unknown worker error").to_string();
                                    }
                                }
                                break;
                            }
                        }

                        let mut st = state_clone.lock().unwrap();
                        st.0 = AdapterState::IDLE;
                        let _ = send_adapter_msg(&mut st.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });

                        if errored {
                            let _ = send_adapter_msg(
                                &mut st.1,
                                &AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: if err_msg == "Cancelled" { 499 } else { 500 },
                                    message: err_msg,
                                },
                            );
                        } else {
                            let final_frame = AudioFrame {
                                sample_rate: sample_rate_val,
                                channels: 1,
                                format: SampleFormat::F32LE,
                                samples: vec![],
                            };
                            let _ = send_adapter_msg(
                                &mut st.1,
                                &AdapterMsg::ResponseAudio {
                                    req_id,
                                    audio: final_frame,
                                    meta,
                                    flags: FLAG_STREAM_CHUNK | FLAG_STREAM_END,
                                },
                            );
                        }
                        *req_id_clone.lock().unwrap() = None;
                    }
                    _ => {
                        let mut st = state.lock().unwrap();
                        let req_id_opt = match msg {
                            CoreMsg::RequestAudio { req_id, .. } => Some(req_id),
                            CoreMsg::RequestJson { req_id, .. } => Some(req_id),
                            _ => None,
                        };
                        send_adapter_msg(
                            &mut st.1,
                            &AdapterMsg::Error {
                                req_id: req_id_opt,
                                code: 400,
                                message: "Unsupported request type for TTS adapter".into(),
                            },
                        )?;
                    }
                }
            }
            Ok(None) => break,
            Err(e) => {
                eprintln!("[adapter] Read error from core: {}", e);
                break;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_settings_parsing() {
        let json_str = r#"{
            "settings": {
                "python_bin": "python3",
                "default_voice": "F1",
                "speed": 1.1,
                "steps": 4,
                "preload": true
            }
        }"#;
        let v: Value = serde_json::from_str(json_str).unwrap();
        let settings = v.get("settings").unwrap();
        let wm = WorkerManager::new(settings);
        assert_eq!(wm.python_bin, "python3");
    }
}
