use std::env;
use std::io::{self, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};
use voicy_protocol::{
    adapter_id, connect_adapter_socket, read_tagged_frame_le, recv_core_msg, send_adapter_msg,
    AdapterMsg, AdapterStage, AdapterState, AudioFrame, CoreMsg, SampleFormat, FLAG_STREAM_CHUNK,
    FLAG_STREAM_END,
};

#[derive(Clone, Debug)]
struct Settings {
    python_bin: String,
    worker_script: PathBuf,
    model_dir: Option<String>,
    default_voice: String,
    lang: String,
    speed: f32,
    steps: u32,
    sample_rate: u32,
    preload: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            python_bin: "python3".to_string(),
            worker_script: resolve_worker_script(None),
            model_dir: None,
            default_voice: "M1".to_string(),
            lang: "en".to_string(),
            speed: 1.05,
            steps: 5,
            sample_rate: 24000,
            preload: false,
        }
    }
}

impl Settings {
    fn from_value(v: &Value) -> Self {
        let mut s = Self::default();
        if let Some(py) = v.get("python_bin").and_then(|x| x.as_str()) {
            if !py.trim().is_empty() {
                s.python_bin = py.to_string();
            }
        }
        s.worker_script = resolve_worker_script(v.get("worker_script").and_then(|x| x.as_str()));
        if let Some(md) = v.get("model_dir").and_then(|x| x.as_str()) {
            if !md.trim().is_empty() {
                s.model_dir = Some(md.to_string());
            }
        }
        if let Some(dv) = v
            .get("default_voice")
            .or_else(|| v.get("voice"))
            .and_then(|x| x.as_str())
        {
            if !dv.trim().is_empty() {
                s.default_voice = dv.to_string();
            }
        }
        if let Some(lang) = v
            .get("lang")
            .or_else(|| v.get("language"))
            .and_then(|x| x.as_str())
        {
            if !lang.trim().is_empty() {
                s.lang = lang.to_string();
            }
        }
        if let Some(speed) = v.get("speed").and_then(|x| x.as_f64()) {
            s.speed = speed as f32;
        }
        if let Some(steps) = v.get("steps").and_then(|x| x.as_u64()) {
            s.steps = steps.max(1) as u32;
        }
        if let Some(sr) = v.get("sample_rate").and_then(|x| x.as_u64()) {
            if sr > 0 {
                s.sample_rate = sr as u32;
            }
        }
        if let Some(preload) = v.get("preload").and_then(|x| x.as_bool()) {
            s.preload = preload;
        }
        s
    }
}

fn resolve_worker_script(configured: Option<&str>) -> PathBuf {
    if let Some(s) = configured.filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(s);
    }
    if let Ok(s) = env::var("VOICY_SUPERTONIC_WORKER") {
        if !s.trim().is_empty() {
            return PathBuf::from(s);
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("python/worker.py");
            if candidate.exists() {
                return candidate;
            }
            let dev_candidate =
                parent.join("../../voicyAdapters/voicy_supertonic_tts_adapter/python/worker.py");
            if dev_candidate.exists() {
                return dev_candidate;
            }
        }
    }
    let candidates = [
        PathBuf::from("python/worker.py"),
        PathBuf::from("voicyAdapters/voicy_supertonic_tts_adapter/python/worker.py"),
    ];
    for c in candidates {
        if c.exists() {
            return c;
        }
    }
    PathBuf::from("python/worker.py")
}

struct WorkerSlot {
    gen: u64,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    loaded_key: Option<String>,
    sample_rate: u32,
}

impl WorkerSlot {
    fn new() -> Self {
        Self {
            gen: 0,
            child: None,
            stdin: None,
            stdout: None,
            loaded_key: None,
            sample_rate: 24000,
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

fn send_cmd(stdin: &mut ChildStdin, cmd: &Value) -> Result<(), String> {
    let line = serde_json::to_string(cmd).map_err(|e| e.to_string())? + "\n";
    stdin
        .write_all(line.as_bytes())
        .and_then(|_| stdin.flush())
        .map_err(|e| e.to_string())
}

fn checkout_worker(
    slot: &Arc<Mutex<WorkerSlot>>,
    settings: &Settings,
    load_key: &str,
) -> Result<(u64, ChildStdin, BufReader<ChildStdout>, bool, u32), String> {
    let mut guard = slot.lock().unwrap();
    let needs_spawn = guard.child.is_none()
        || guard.stdin.is_none()
        || guard.stdout.is_none()
        || guard.loaded_key.as_deref() != Some(load_key);

    if needs_spawn {
        guard.kill_and_reap();
        let mut child = Command::new(&settings.python_bin)
            .arg(&settings.worker_script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("Failed to spawn supertonic worker: {}", e))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to get stdin of python worker".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to get stdout of python worker".to_string())?;
        guard.child = Some(child);
        guard.loaded_key = None;
        Ok((guard.gen, stdin, BufReader::new(stdout), true, settings.sample_rate))
    } else {
        let stdin = guard.stdin.take().unwrap();
        let stdout = guard.stdout.take().unwrap();
        Ok((guard.gen, stdin, stdout, false, guard.sample_rate))
    }
}

fn load_worker(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    settings: &Settings,
) -> Result<u32, String> {
    let mut load_cmd = json!({"cmd": "load"});
    if let Some(md) = &settings.model_dir {
        load_cmd["model_dir"] = Value::String(md.clone());
    }
    send_cmd(stdin, &load_cmd)?;
    let (tag, payload) = read_tagged_frame_le(stdout)
        .map_err(|e| format!("Failed to read load response: {}", e))?;
    if tag != b'J' {
        return Err(format!("Unexpected load response tag {}", tag));
    }
    let val: Value = serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
    if val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let err = val
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown worker load error");
        return Err(err.to_string());
    }
    Ok(val
        .get("sample_rate")
        .and_then(|v| v.as_u64())
        .map(|sr| sr as u32)
        .filter(|&sr| sr > 0)
        .unwrap_or(settings.sample_rate))
}

fn main() -> io::Result<()> {
    let name = adapter_id("supertonic_tts_adapter");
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

    let settings = Arc::new(Mutex::new(Settings::default()));
    let worker_slot = Arc::new(Mutex::new(WorkerSlot::new()));

    loop {
        let msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("[voicy_supertonic_tts_adapter] read error from core: {}", e);
                break;
            }
        };

        match msg {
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
                let s_val = config.get("settings").unwrap_or(&Value::Null);
                let cfg = Settings::from_value(s_val);
                *settings.lock().unwrap() = cfg.clone();

                if cfg.preload {
                    let slot = Arc::clone(&worker_slot);
                    thread::spawn(move || {
                        let key = format!(
                            "{}|{}|{}",
                            cfg.python_bin,
                            cfg.worker_script.display(),
                            cfg.model_dir.as_deref().unwrap_or("")
                        );
                        if let Ok((gen, mut stdin, mut stdout, needs_load, mut sr)) =
                            checkout_worker(&slot, &cfg, &key)
                        {
                            let ok = if needs_load {
                                match load_worker(&mut stdin, &mut stdout, &cfg) {
                                    Ok(loaded_sr) => {
                                        sr = loaded_sr;
                                        true
                                    }
                                    Err(e) => {
                                        eprintln!("[voicy_supertonic_tts_adapter] preload failed: {}", e);
                                        false
                                    }
                                }
                            } else {
                                true
                            };
                            let mut guard = slot.lock().unwrap();
                            if guard.gen == gen {
                                if ok {
                                    guard.stdin = Some(stdin);
                                    guard.stdout = Some(stdout);
                                    guard.loaded_key = Some(key);
                                    guard.sample_rate = sr;
                                } else {
                                    guard.kill_and_reap();
                                }
                            }
                        }
                    });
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

                let cfg = settings.lock().unwrap().clone();
                let slot = Arc::clone(&worker_slot);
                let shared_w = Arc::clone(&shared);

                thread::spawn(move || {
                    let voice = meta
                        .as_ref()
                        .and_then(|m| m.get("voice"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&cfg.default_voice)
                        .to_string();
                    let lang = meta
                        .as_ref()
                        .and_then(|m| m.get("lang").or_else(|| m.get("language")))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&cfg.lang)
                        .to_string();
                    let speed = meta
                        .as_ref()
                        .and_then(|m| m.get("speed"))
                        .and_then(|v| v.as_f64())
                        .map(|v| v as f32)
                        .unwrap_or(cfg.speed);
                    let steps = meta
                        .as_ref()
                        .and_then(|m| m.get("steps"))
                        .and_then(|v| v.as_u64())
                        .map(|v| v.max(1) as u32)
                        .unwrap_or(cfg.steps);
                    let load_key = format!(
                        "{}|{}|{}",
                        cfg.python_bin,
                        cfg.worker_script.display(),
                        cfg.model_dir.as_deref().unwrap_or("")
                    );

                    let checked = checkout_worker(&slot, &cfg, &load_key);
                    let (gen, mut stdin, mut stdout, needs_load, mut sr) = match checked {
                        Ok(tuple) => tuple,
                        Err(e) => {
                            let mut s = shared_w.lock().unwrap();
                            s.finish_active(
                                req_id,
                                &cancel,
                                Some(AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: 500,
                                    message: e,
                                }),
                            );
                            return;
                        }
                    };

                    let res = (|| -> Result<(), String> {
                        if needs_load {
                            sr = load_worker(&mut stdin, &mut stdout, &cfg)?;
                        }
                        if cancel.load(Ordering::SeqCst) {
                            return Err("Cancelled".to_string());
                        }
                        let synth_cmd = json!({
                            "cmd": "synth",
                            "req_id": req_id,
                            "text": text,
                            "voice": voice,
                            "lang": lang,
                            "speed": speed,
                            "steps": steps,
                        });
                        send_cmd(&mut stdin, &synth_cmd)?;

                        loop {
                            if cancel.load(Ordering::SeqCst) {
                                return Err("Cancelled".to_string());
                            }
                            let (tag, payload) = read_tagged_frame_le(&mut stdout)
                                .map_err(|e| format!("Worker stdout closed unexpectedly: {}", e))?;
                            if tag == b'A' {
                                let mut s = shared_w.lock().unwrap();
                                if !s.is_active(req_id, &cancel) {
                                    return Err("Cancelled".to_string());
                                }
                                s.send(&AdapterMsg::ResponseAudio {
                                    req_id,
                                    audio: AudioFrame {
                                        sample_rate: sr,
                                        channels: 1,
                                        format: SampleFormat::F32LE,
                                        samples: payload,
                                    },
                                    meta: meta.clone(),
                                    flags: FLAG_STREAM_CHUNK,
                                });
                            } else if tag == b'E' {
                                let val: Value =
                                    serde_json::from_slice(&payload).unwrap_or(Value::Null);
                                if val.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                                    let err = val
                                        .get("error")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("Unknown worker error");
                                    return Err(err.to_string());
                                }
                                if let Some(end_sr) = val.get("sample_rate").and_then(|v| v.as_u64())
                                {
                                    if end_sr > 0 {
                                        sr = end_sr as u32;
                                    }
                                }
                                let mut s = shared_w.lock().unwrap();
                                if !s.is_active(req_id, &cancel) {
                                    return Err("Cancelled".to_string());
                                }
                                s.send(&AdapterMsg::ResponseAudio {
                                    req_id,
                                    audio: AudioFrame {
                                        sample_rate: sr,
                                        channels: 1,
                                        format: SampleFormat::F32LE,
                                        samples: Vec::new(),
                                    },
                                    meta,
                                    flags: FLAG_STREAM_END,
                                });
                                return Ok(());
                            } else {
                                return Err(format!("Unexpected worker frame tag: {}", tag));
                            }
                        }
                    })();

                    {
                        let mut guard = slot.lock().unwrap();
                        if guard.gen == gen {
                            if res.is_ok() && !cancel.load(Ordering::SeqCst) {
                                guard.stdin = Some(stdin);
                                guard.stdout = Some(stdout);
                                guard.loaded_key = Some(load_key);
                                guard.sample_rate = sr;
                            } else {
                                guard.kill_and_reap();
                            }
                        }
                    }

                    let mut s = shared_w.lock().unwrap();
                    let err_msg = res.err().map(|message| AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: if message == "Cancelled" { 499 } else { 500 },
                        message,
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
                    message: "Unsupported request type for TTS adapter".into(),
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
    use voicy_protocol::{connect_adapter_socket_at, recv_adapter_msg, send_core_msg};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_path(name: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "voicy_supertonic_{}_{}_{}",
            std::process::id(),
            seq,
            name
        ))
    }

    #[test]
    fn settings_parsing_preserves_voice_lang_speed_steps() {
        let settings = json!({
            "python_bin": "python3",
            "default_voice": "F1",
            "lang": "fr",
            "speed": 1.1,
            "steps": 8,
            "preload": true
        });
        let cfg = Settings::from_value(&settings);
        assert_eq!(cfg.python_bin, "python3");
        assert_eq!(cfg.default_voice, "F1");
        assert_eq!(cfg.lang, "fr");
        assert_eq!(cfg.speed, 1.1);
        assert_eq!(cfg.steps, 8);
        assert!(cfg.preload);
    }

    #[test]
    fn worker_reuses_loaded_model_and_passes_configured_params() {
        let script_path = temp_path("worker.py");
        fs::write(
            &script_path,
            r#"
import sys, json, struct
loads = 0
def send(tag, payload):
    sys.stdout.buffer.write(tag + struct.pack("<I", len(payload)) + payload)
    sys.stdout.buffer.flush()
while True:
    line = sys.stdin.readline()
    if not line: break
    req = json.loads(line)
    if req["cmd"] == "load":
        loads += 1
        send(b"J", json.dumps({"ok": True, "sample_rate": 44100, "loads": loads}).encode())
    elif req["cmd"] == "synth":
        assert loads == 1, f"expected single load, got {loads}"
        assert req["voice"] == "F2"
        assert req["lang"] == "de"
        assert abs(req["speed"] - 1.3) < 1e-4
        assert req["steps"] == 7
        send(b"A", b"\x00\x00\x00\x00")
        send(b"E", json.dumps({"ok": True, "sample_rate": 44100}).encode())
"#,
        )
        .unwrap();

        let sock = temp_path("sock");
        let _ = fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        let sock_client = sock.clone();
        let client = thread::spawn(move || {
            let stream = connect_adapter_socket_at(&sock_client).unwrap();
            run_client(stream, "my-supertonic".to_string()).unwrap();
        });

        let (mut server, _) = listener.accept().unwrap();
        let _ = recv_adapter_msg(&mut server).unwrap().unwrap(); // Hello
        let _ = recv_adapter_msg(&mut server).unwrap().unwrap(); // IDLE
        send_core_msg(&mut server, &CoreMsg::Ping).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Pong {
                name: "my-supertonic".to_string(),
            }
        );
        send_core_msg(
            &mut server,
            &CoreMsg::Init {
                config: json!({
                    "settings": {
                        "worker_script": script_path,
                        "default_voice": "F2",
                        "lang": "de",
                        "speed": 1.3,
                        "steps": 7
                    }
                }),
            },
        )
        .unwrap();

        for req_id in [1u64, 2u64] {
            send_core_msg(
                &mut server,
                &CoreMsg::RequestText {
                    req_id,
                    text: "hallo".to_string(),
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
            match recv_adapter_msg(&mut server).unwrap().unwrap() {
                AdapterMsg::ResponseAudio { audio, flags, .. } => {
                    assert_eq!(audio.sample_rate, 44100);
                    assert_eq!(flags, FLAG_STREAM_CHUNK);
                }
                other => panic!("expected chunk, got {:?}", other),
            }
            match recv_adapter_msg(&mut server).unwrap().unwrap() {
                AdapterMsg::ResponseAudio { audio, flags, .. } => {
                    assert_eq!(audio.sample_rate, 44100);
                    assert_eq!(flags, FLAG_STREAM_END);
                }
                other => panic!("expected end, got {:?}", other),
            }
            assert_eq!(
                recv_adapter_msg(&mut server).unwrap().unwrap(),
                AdapterMsg::StateChanged {
                    state: AdapterState::IDLE,
                }
            );
        }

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
