use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};

use voicy_protocol::{
    adapter_id, connect_adapter_socket, encode_mono_i16_le_bytes, recv_core_msg, send_adapter_msg,
    AdapterMsg, AdapterStage, AdapterState, CoreMsg,
};

#[derive(Clone, Debug)]
struct Settings {
    python_bin: String,
    worker_script: String,
    model_dir: String,
    sample_rate: u32,
    words: bool,
    grammar: Option<Vec<String>>,
    preload: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            python_bin: "python3".to_string(),
            worker_script: String::new(),
            model_dir: String::new(),
            sample_rate: 16000,
            words: false,
            grammar: None,
            preload: false,
        }
    }
}

struct WorkerSlot {
    gen: u64,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    loaded_key: Option<String>,
}

impl WorkerSlot {
    fn new() -> Self {
        Self {
            gen: 0,
            child: None,
            stdin: None,
            stdout: None,
            loaded_key: None,
        }
    }

    fn kill_and_reap(&mut self) {
        self.gen = self.gen.wrapping_add(1);
        self.stdin = None;
        self.stdout = None;
        self.loaded_key = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for WorkerSlot {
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

fn send_worker_command(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    cmd: &Value,
    payload_bytes: Option<&[u8]>,
) -> Result<Value, String> {
    let mut line = serde_json::to_string(cmd).map_err(|e| e.to_string())?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .map_err(|e| e.to_string())?;
    if let Some(bytes) = payload_bytes {
        stdin.write_all(bytes).map_err(|e| e.to_string())?;
    }
    stdin.flush().map_err(|e| e.to_string())?;

    let mut resp_line = String::new();
    stdout
        .read_line(&mut resp_line)
        .map_err(|e| format!("Failed to read from worker: {}", e))?;
    if resp_line.is_empty() {
        return Err("Worker closed stdout unexpectedly".to_string());
    }
    serde_json::from_str(&resp_line).map_err(|e| {
        format!(
            "Invalid worker JSON response: {} (line: {})",
            e,
            resp_line.trim()
        )
    })
}

fn checkout_worker(
    slot: &Arc<Mutex<WorkerSlot>>,
    python_bin: &str,
    worker_script: &str,
    load_key: &str,
) -> Result<(u64, ChildStdin, BufReader<ChildStdout>, bool), String> {
    let mut guard = slot.lock().unwrap();
    let needs_spawn = guard.child.is_none()
        || guard.stdin.is_none()
        || guard.stdout.is_none()
        || guard.loaded_key.as_deref() != Some(load_key);

    if needs_spawn {
        guard.kill_and_reap();
        let mut child = Command::new(python_bin)
            .arg(worker_script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("Failed to spawn worker subprocess: {}", e))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to acquire worker stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to acquire worker stdout".to_string())?;
        guard.child = Some(child);
        guard.loaded_key = None;
        Ok((guard.gen, stdin, BufReader::new(stdout), true))
    } else {
        let stdin = guard.stdin.take().unwrap();
        let stdout = guard.stdout.take().unwrap();
        Ok((guard.gen, stdin, stdout, false))
    }
}

fn load_worker(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    model_dir: &str,
    sample_rate: u32,
    words: bool,
) -> Result<(), String> {
    let cmd = json!({
        "cmd": "load",
        "model_dir": model_dir,
        "sample_rate": sample_rate,
        "words": words,
    });
    let resp = send_worker_command(stdin, stdout, &cmd, None)?;
    if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        Ok(())
    } else {
        let err = resp
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown error");
        Err(format!("Failed to load model in worker: {}", err))
    }
}

fn resolve_script_path(configured: &str) -> String {
    if !configured.is_empty() && Path::new(configured).exists() {
        return configured.to_string();
    }
    if let Ok(env_path) = env::var("VOICY_VOSK_WORKER") {
        if !env_path.is_empty() && Path::new(&env_path).exists() {
            return env_path;
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("python/worker.py");
            if candidate.exists() {
                return candidate.to_string_lossy().into_owned();
            }
            let dev_candidate =
                parent.join("../../voicyAdapters/voicy_vosk_stt_adapter/python/worker.py");
            if dev_candidate.exists() {
                return dev_candidate.to_string_lossy().into_owned();
            }
        }
    }
    let relative = "python/worker.py";
    if Path::new(relative).exists() {
        return relative.to_string();
    }
    relative.to_string()
}

fn resolve_model_dir(settings: &Settings, config: &Value, meta: &Option<Value>) -> String {
    if let Some(model_name) = meta
        .as_ref()
        .and_then(|m| m.get("model"))
        .and_then(|v| v.as_str())
    {
        if let Some(model_cfg) = config
            .get("models")
            .and_then(|v| v.as_object())
            .and_then(|map| map.get(model_name))
        {
            for key in ["path", "model_dir"] {
                if let Some(p) = model_cfg.get(key).and_then(|v| v.as_str()) {
                    if !p.is_empty() {
                        return p.to_string();
                    }
                }
            }
        }
    }
    settings.model_dir.clone()
}

fn main() -> io::Result<()> {
    let name = adapter_id("voicy_vosk_stt_adapter");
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
                stage: AdapterStage::STT,
            },
        )?;
        s.transition(AdapterState::IDLE);
    }

    let settings = Arc::new(Mutex::new(Settings::default()));
    let config_val = Arc::new(Mutex::new(Value::Null));
    let worker_slot = Arc::new(Mutex::new(WorkerSlot::new()));

    loop {
        let core_msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("[voicy_vosk_stt_adapter] connection read error: {}", e);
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
                {
                    let mut s = shared.lock().unwrap();
                    s.cancel_active(None, "Suspended");
                    if s.state == AdapterState::IDLE {
                        s.transition(AdapterState::SUSPEND);
                    }
                }
                worker_slot.lock().unwrap().kill_and_reap();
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
                worker_slot.lock().unwrap().kill_and_reap();
                break;
            }
            CoreMsg::Cancel { req_id } => {
                let cancelled = {
                    let mut s = shared.lock().unwrap();
                    s.cancel_active(Some(req_id), "Cancelled")
                };
                if cancelled {
                    worker_slot.lock().unwrap().kill_and_reap();
                }
            }
            CoreMsg::Init { config } => {
                let mut s = Settings::default();
                if let Some(set_map) = config.get("settings").and_then(|v| v.as_object()) {
                    if let Some(pb) = set_map.get("python_bin").and_then(|v| v.as_str()) {
                        if !pb.trim().is_empty() {
                            s.python_bin = pb.to_string();
                        }
                    }
                    let ws = set_map
                        .get("worker_script")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    s.worker_script = resolve_script_path(ws);
                    if let Some(md) = set_map.get("model_dir").and_then(|v| v.as_str()) {
                        s.model_dir = md.to_string();
                    }
                    if let Some(sr) = set_map.get("sample_rate").and_then(|v| v.as_u64()) {
                        if sr > 0 {
                            s.sample_rate = sr as u32;
                        }
                    }
                    if let Some(w) = set_map.get("words").and_then(|v| v.as_bool()) {
                        s.words = w;
                    }
                    if let Some(g_arr) = set_map.get("grammar").and_then(|v| v.as_array()) {
                        let g_vec: Vec<String> = g_arr
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect();
                        if !g_vec.is_empty() {
                            s.grammar = Some(g_vec);
                        }
                    }
                    if let Some(pr) = set_map.get("preload").and_then(|v| v.as_bool()) {
                        s.preload = pr;
                    }
                } else {
                    s.worker_script = resolve_script_path("");
                }

                *settings.lock().unwrap() = s.clone();
                *config_val.lock().unwrap() = config;

                if s.preload && !s.model_dir.is_empty() {
                    let slot = Arc::clone(&worker_slot);
                    thread::spawn(move || {
                        let load_key = format!(
                            "{}|{}|{}|{}|{}",
                            s.python_bin, s.worker_script, s.model_dir, s.sample_rate, s.words
                        );
                        if let Ok((gen, mut stdin, mut stdout, needs_load)) =
                            checkout_worker(&slot, &s.python_bin, &s.worker_script, &load_key)
                        {
                            let ok = if needs_load {
                                load_worker(
                                    &mut stdin,
                                    &mut stdout,
                                    &s.model_dir,
                                    s.sample_rate,
                                    s.words,
                                )
                                .is_ok()
                            } else {
                                true
                            };
                            let mut guard = slot.lock().unwrap();
                            if guard.gen == gen {
                                if ok {
                                    guard.stdin = Some(stdin);
                                    guard.stdout = Some(stdout);
                                    guard.loaded_key = Some(load_key);
                                } else {
                                    guard.kill_and_reap();
                                }
                            }
                        }
                    });
                }
            }
            CoreMsg::RequestAudio { req_id, audio, meta } => {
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
                let config_snapshot = config_val.lock().unwrap().clone();
                let slot = Arc::clone(&worker_slot);
                let shared_w = Arc::clone(&shared);

                thread::spawn(move || {
                    let model_dir = resolve_model_dir(&cfg, &config_snapshot, &meta);
                    let sample_rate = if audio.sample_rate > 0 {
                        audio.sample_rate
                    } else {
                        cfg.sample_rate
                    };

                    let res: Result<String, String> = (|| {
                        if model_dir.is_empty() {
                            return Err("No model_dir specified in settings or request metadata"
                                .to_string());
                        }
                        let pcm_bytes = encode_mono_i16_le_bytes(&audio)
                            .map_err(|e| format!("Audio conversion error: {}", e))?;
                        if cancel.load(Ordering::SeqCst) {
                            return Err("Cancelled".to_string());
                        }
                        let load_key = format!(
                            "{}|{}|{}|{}|{}",
                            cfg.python_bin, cfg.worker_script, model_dir, sample_rate, cfg.words
                        );
                        let (gen, mut stdin, mut stdout, needs_load) =
                            checkout_worker(&slot, &cfg.python_bin, &cfg.worker_script, &load_key)?;

                        let work_res = (|| {
                            if needs_load {
                                load_worker(
                                    &mut stdin,
                                    &mut stdout,
                                    &model_dir,
                                    sample_rate,
                                    cfg.words,
                                )?;
                            }
                            if cancel.load(Ordering::SeqCst) {
                                return Err("Cancelled".to_string());
                            }
                            let cmd = json!({
                                "cmd": "transcribe",
                                "sample_rate": sample_rate,
                                "byte_len": pcm_bytes.len(),
                                "grammar": cfg.grammar,
                            });
                            let resp =
                                send_worker_command(&mut stdin, &mut stdout, &cmd, Some(&pcm_bytes))?;
                            if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                                Ok(resp
                                    .get("text")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string())
                            } else {
                                let err = resp
                                    .get("error")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("unknown error");
                                Err(format!("Transcription failed in worker: {}", err))
                            }
                        })();

                        let mut guard = slot.lock().unwrap();
                        if guard.gen == gen {
                            if work_res.is_ok() && !cancel.load(Ordering::SeqCst) {
                                guard.stdin = Some(stdin);
                                guard.stdout = Some(stdout);
                                guard.loaded_key = Some(load_key);
                            } else {
                                guard.kill_and_reap();
                            }
                        }

                        work_res
                    })();

                    let mut s = shared_w.lock().unwrap();
                    match res {
                        Ok(text) => s.finish_active(
                            req_id,
                            &cancel,
                            Some(AdapterMsg::ResponseText {
                                req_id,
                                text,
                                meta: None,
                                flags: 0,
                            }),
                        ),
                        Err(message) => s.finish_active(
                            req_id,
                            &cancel,
                            Some(AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: if message == "Cancelled" { 499 } else { 500 },
                                message,
                            }),
                        ),
                    }
                });
            }
            CoreMsg::RequestText { req_id, .. }
            | CoreMsg::RequestJson { req_id, .. }
            | CoreMsg::RequestAudioStream { req_id, .. } => {
                let mut s = shared.lock().unwrap();
                s.send(&AdapterMsg::Error {
                    req_id: Some(req_id),
                    code: 400,
                    message: "STT adapter expects RequestAudio, not Text or Json".to_string(),
                });
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::AtomicU64;
    use voicy_protocol::{
        connect_adapter_socket_at, recv_adapter_msg, send_core_msg, AudioFrame, SampleFormat,
    };

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_path(name: &str) -> std::path::PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("voicy_vosk_{}_{}_{}", std::process::id(), seq, name))
    }

    #[test]
    fn settings_and_model_resolution() {
        let settings = Settings {
            model_dir: "/default/model".to_string(),
            ..Default::default()
        };
        let config = json!({
            "models": {
                "en": { "path": "/custom/en/model" }
            }
        });
        assert_eq!(resolve_model_dir(&settings, &config, &None), "/default/model");
        assert_eq!(
            resolve_model_dir(&settings, &config, &Some(json!({ "model": "en" }))),
            "/custom/en/model"
        );
    }

    #[test]
    fn suspend_during_blocking_worker_kills_immediately_and_stays_suspended() {
        let script_path = temp_path("worker.py");
        fs::write(
            &script_path,
            r#"
import sys, json, time
while True:
    line = sys.stdin.readline()
    if not line: break
    req = json.loads(line)
    if req["cmd"] == "load":
        sys.stdout.write(json.dumps({"ok": True}) + "\n")
        sys.stdout.flush()
    elif req["cmd"] == "transcribe":
        sys.stdin.buffer.read(req["byte_len"])
        time.sleep(5)
        sys.stdout.write(json.dumps({"ok": True, "text": "too late"}) + "\n")
        sys.stdout.flush()
"#,
        )
        .unwrap();

        let sock = temp_path("sock");
        let _ = fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        let sock_client = sock.clone();
        let client = thread::spawn(move || {
            let stream = connect_adapter_socket_at(&sock_client).unwrap();
            run_client(stream, "vosk-test".to_string()).unwrap();
        });

        let (mut server, _) = listener.accept().unwrap();
        let _ = recv_adapter_msg(&mut server).unwrap().unwrap(); // Hello
        let _ = recv_adapter_msg(&mut server).unwrap().unwrap(); // IDLE
        send_core_msg(
            &mut server,
            &CoreMsg::Init {
                config: json!({
                    "settings": {
                        "worker_script": script_path,
                        "model_dir": "/tmp"
                    }
                }),
            },
        )
        .unwrap();
        send_core_msg(
            &mut server,
            &CoreMsg::RequestAudio {
                req_id: 10,
                audio: AudioFrame {
                    sample_rate: 16000,
                    channels: 1,
                    format: SampleFormat::I16LE,
                    samples: vec![0, 0, 1, 0],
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

        let start = std::time::Instant::now();
        send_core_msg(&mut server, &CoreMsg::Suspend).unwrap();
        assert!(matches!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Error {
                req_id: Some(10),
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
        assert!(start.elapsed().as_secs() < 2);

        send_core_msg(&mut server, &CoreMsg::Halt).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::HALT,
            }
        );
        client.join().unwrap();
        let _ = fs::remove_file(&sock);
        let _ = fs::remove_file(&script_path);
    }
}
