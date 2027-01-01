use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};
use serde_json::json;
use voicy_protocol::{
    adapter_id, connect_adapter_socket, read_tagged_frame_le, recv_core_msg, send_adapter_msg,
    AdapterMsg, AdapterStage, AdapterState, AudioFrame, CoreMsg, SampleFormat, FLAG_STREAM_CHUNK,
    FLAG_STREAM_END,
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

#[derive(Clone, Debug)]
struct Settings {
    python_bin: String,
    worker_script: PathBuf,
    model_path: String,
    voices_path: String,
    backend: String,
    default_voice: String,
    language: String,
    speed: f32,
    sample_rate: u32,
    preload: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            python_bin: env::var("VOICY_PYTHON_BIN").unwrap_or_else(|_| "python3".into()),
            worker_script: resolve_worker_script(),
            model_path: "kokoro-v1.0.onnx".into(),
            voices_path: "voices-v1.0.bin".into(),
            backend: "onnx".into(),
            default_voice: "af_heart".into(),
            language: "en-us".into(),
            speed: 1.0,
            sample_rate: 24000,
            preload: false,
        }
    }
}

impl Settings {
    fn apply_config(&mut self, config: &serde_json::Value) {
        if let Some(settings) = config.get("settings") {
            if let Some(v) = settings.get("python_bin").and_then(|x| x.as_str()) {
                if !v.trim().is_empty() {
                    self.python_bin = v.to_string();
                }
            }
            if let Some(v) = settings.get("worker_script").and_then(|x| x.as_str()) {
                if !v.trim().is_empty() {
                    self.worker_script = PathBuf::from(v);
                }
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
                if v > 0 {
                    self.sample_rate = v as u32;
                }
            }
            if let Some(v) = settings.get("preload").and_then(|x| x.as_bool()) {
                self.preload = v;
            }
        }
    }

    fn load_key(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}",
            self.python_bin,
            self.worker_script.display(),
            self.backend,
            self.model_path,
            self.voices_path,
            self.language
        )
    }
}

fn resolve_worker_script() -> PathBuf {
    if let Ok(p) = env::var("VOICY_KOKORO_WORKER") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("python/worker.py");
            if candidate.exists() {
                return candidate;
            }
            let dev_candidate =
                parent.join("../../voicyAdapters/voicy_kokoro_tts_adapter/python/worker.py");
            if dev_candidate.exists() {
                return dev_candidate;
            }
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

fn send_cmd(stdin: &mut ChildStdin, cmd: &serde_json::Value) -> io::Result<()> {
    let mut s = serde_json::to_string(cmd)?;
    s.push('\n');
    stdin.write_all(s.as_bytes())?;
    stdin.flush()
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
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed to spawn kokoro worker: {}", e))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to open worker stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to open worker stdout".to_string())?;
        if let Some(stderr) = child.stderr.take() {
            thread::spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    match line {
                        Ok(l) => eprintln!("[kokoro-worker stderr] {}", l),
                        Err(_) => break,
                    }
                }
            });
        }
        guard.child = Some(child);
        guard.loaded_key = None;
        Ok((guard.gen, stdin, BufReader::new(stdout), true, settings.sample_rate))
    } else {
        let stdin = guard.stdin.take().unwrap();
        let stdout = guard.stdout.take().unwrap();
        Ok((guard.gen, stdin, stdout, false, guard.sample_rate))
    }
}

fn load_model(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    settings: &Settings,
) -> Result<u32, String> {
    let cmd = json!({
        "cmd": "load",
        "backend": settings.backend,
        "model_path": settings.model_path,
        "voices_path": settings.voices_path,
        "voice": settings.default_voice,
        "lang": settings.language,
        "sample_rate": settings.sample_rate,
    });
    send_cmd(stdin, &cmd).map_err(|e| e.to_string())?;
    let (tag, payload) = read_tagged_frame_le(stdout).map_err(|e| e.to_string())?;
    if tag != b'J' {
        return Err(format!("Unexpected tag {} during load", tag));
    }
    let resp: WorkerResponse = serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
    if !resp.ok {
        return Err(resp.error.unwrap_or_else(|| "Unknown load error".into()));
    }
    Ok(resp
        .sample_rate
        .filter(|&sr| sr > 0)
        .unwrap_or(settings.sample_rate))
}

fn main() -> io::Result<()> {
    let name = adapter_id("voicy_kokoro_tts_adapter");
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
        let core_msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("[voicy_kokoro_tts_adapter] error receiving core msg: {}", e);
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
                let cfg = {
                    let mut cfg = settings.lock().unwrap();
                    cfg.apply_config(&config);
                    cfg.clone()
                };
                if cfg.preload {
                    let slot = Arc::clone(&worker_slot);
                    let shared_w = Arc::clone(&shared);
                    thread::spawn(move || {
                        let key = cfg.load_key();
                        match checkout_worker(&slot, &cfg, &key) {
                            Ok((gen, mut stdin, mut stdout, needs_load, mut sr)) => {
                                let res = if needs_load {
                                    load_model(&mut stdin, &mut stdout, &cfg)
                                } else {
                                    Ok(sr)
                                };
                                match res {
                                    Ok(loaded_sr) => {
                                        sr = loaded_sr;
                                        let mut guard = slot.lock().unwrap();
                                        if guard.gen == gen {
                                            guard.stdin = Some(stdin);
                                            guard.stdout = Some(stdout);
                                            guard.loaded_key = Some(key);
                                            guard.sample_rate = sr;
                                        }
                                    }
                                    Err(e) => {
                                        let mut guard = slot.lock().unwrap();
                                        if guard.gen == gen {
                                            guard.kill_and_reap();
                                        }
                                        let mut s = shared_w.lock().unwrap();
                                        s.send(&AdapterMsg::Error {
                                            req_id: None,
                                            code: 500,
                                            message: format!("Preload failed: {}", e),
                                        });
                                    }
                                }
                            }
                            Err(e) => {
                                let mut s = shared_w.lock().unwrap();
                                s.send(&AdapterMsg::Error {
                                    req_id: None,
                                    code: 500,
                                    message: format!("Preload failed: {}", e),
                                });
                            }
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
                    let voice_val = meta
                        .as_ref()
                        .and_then(|m| m.get("voice"))
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&cfg.default_voice)
                        .to_string();
                    let speed_val = meta
                        .as_ref()
                        .and_then(|m| m.get("speed"))
                        .and_then(|x| x.as_f64())
                        .map(|x| x as f32)
                        .unwrap_or(cfg.speed);
                    let lang_val = meta
                        .as_ref()
                        .and_then(|m| m.get("lang"))
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&cfg.language)
                        .to_string();
                    let load_key = cfg.load_key();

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
                            sr = load_model(&mut stdin, &mut stdout, &cfg)?;
                        }
                        if cancel.load(Ordering::SeqCst) {
                            return Err("Cancelled".into());
                        }
                        let cmd = json!({
                            "cmd": "synth",
                            "req_id": req_id,
                            "text": text,
                            "voice": voice_val,
                            "speed": speed_val,
                            "lang": lang_val,
                        });
                        send_cmd(&mut stdin, &cmd).map_err(|e| e.to_string())?;

                        loop {
                            if cancel.load(Ordering::SeqCst) {
                                return Err("Cancelled".into());
                            }
                            let (tag, payload) =
                                read_tagged_frame_le(&mut stdout).map_err(|e| e.to_string())?;
                            if tag == b'A' {
                                let mut s = shared_w.lock().unwrap();
                                if !s.is_active(req_id, &cancel) {
                                    return Err("Cancelled".into());
                                }
                                s.send(&AdapterMsg::ResponseAudio {
                                    req_id,
                                    audio: AudioFrame {
                                        sample_rate: sr,
                                        channels: 1,
                                        format: SampleFormat::F32LE,
                                        samples: payload,
                                    },
                                    meta: None,
                                    flags: FLAG_STREAM_CHUNK,
                                });
                            } else if tag == b'E' {
                                let resp: WorkerResponse =
                                    serde_json::from_slice(&payload).unwrap_or(WorkerResponse {
                                        ok: true,
                                        error: None,
                                        sample_rate: None,
                                        voices: None,
                                    });
                                if !resp.ok {
                                    return Err(resp
                                        .error
                                        .unwrap_or_else(|| "Synthesis error".into()));
                                }
                                if let Some(end_sr) = resp.sample_rate {
                                    if end_sr > 0 {
                                        sr = end_sr;
                                    }
                                }
                                let mut s = shared_w.lock().unwrap();
                                if !s.is_active(req_id, &cancel) {
                                    return Err("Cancelled".into());
                                }
                                s.send(&AdapterMsg::ResponseAudio {
                                    req_id,
                                    audio: AudioFrame {
                                        sample_rate: sr,
                                        channels: 1,
                                        format: SampleFormat::F32LE,
                                        samples: Vec::new(),
                                    },
                                    meta: None,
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
                    let msg = res.err().map(|message| AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: if message == "Cancelled" { 499 } else { 500 },
                        message,
                    });
                    s.finish_active(req_id, &cancel, msg);
                });
            }
            CoreMsg::RequestAudio { req_id, .. }
            | CoreMsg::RequestJson { req_id, .. }
            | CoreMsg::RequestAudioStream { req_id, .. } => {
                let mut s = shared.lock().unwrap();
                s.send(&AdapterMsg::Error {
                    req_id: Some(req_id),
                    code: 400,
                    message: "Invalid request type for TTS adapter".into(),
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
        std::env::temp_dir().join(format!("voicy_kokoro_{}_{}_{}", std::process::id(), seq, name))
    }

    #[test]
    fn settings_defaults_and_apply_config() {
        let mut s = Settings::default();
        assert_eq!(s.backend, "onnx");
        assert_eq!(s.default_voice, "af_heart");
        assert_eq!(s.sample_rate, 24000);
        s.apply_config(&json!({
            "settings": {
                "backend": "pytorch",
                "default_voice": "bf_emma",
                "speed": 1.2
            }
        }));
        assert_eq!(s.backend, "pytorch");
        assert_eq!(s.default_voice, "bf_emma");
        assert_eq!(s.speed, 1.2);
    }

    #[test]
    fn no_deadlock_streaming_and_immediate_cancel() {
        let script_path = temp_path("worker.py");
        fs::write(
            &script_path,
            r#"
import sys, json, struct, time
def send(tag, payload):
    sys.stdout.buffer.write(tag + struct.pack("<I", len(payload)) + payload)
    sys.stdout.buffer.flush()
while True:
    line = sys.stdin.readline()
    if not line: break
    req = json.loads(line)
    if req["cmd"] == "load":
        send(b"J", json.dumps({"ok": True, "sample_rate": 24000}).encode())
    elif req["cmd"] == "synth":
        if "slow" in req["text"]:
            time.sleep(5)
        send(b"A", b"\x00\x00\x80\x3f")
        send(b"E", json.dumps({"ok": True, "sample_rate": 24000}).encode())
"#,
        )
        .unwrap();

        let sock = temp_path("sock");
        let _ = fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        let sock_client = sock.clone();
        let client = thread::spawn(move || {
            let stream = connect_adapter_socket_at(&sock_client).unwrap();
            run_client(stream, "kokoro-test".to_string()).unwrap();
        });

        let (mut server, _) = listener.accept().unwrap();
        let _ = recv_adapter_msg(&mut server).unwrap().unwrap(); // Hello
        let _ = recv_adapter_msg(&mut server).unwrap().unwrap(); // IDLE
        send_core_msg(
            &mut server,
            &CoreMsg::Init {
                config: json!({
                    "settings": { "worker_script": script_path }
                }),
            },
        )
        .unwrap();

        // Fast synthesis succeeds without socket deadlock (proves reader/writer split & <I framing).
        send_core_msg(
            &mut server,
            &CoreMsg::RequestText {
                req_id: 1,
                text: "fast".to_string(),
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
        assert!(matches!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::ResponseAudio {
                req_id: 1,
                flags: FLAG_STREAM_CHUNK,
                ..
            }
        ));
        assert!(matches!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::ResponseAudio {
                req_id: 1,
                flags: FLAG_STREAM_END,
                ..
            }
        ));
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::IDLE,
            }
        );

        // Slow synthesis cancels immediately with a single Error(499) + IDLE.
        send_core_msg(
            &mut server,
            &CoreMsg::RequestText {
                req_id: 2,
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
        let t0 = std::time::Instant::now();
        send_core_msg(&mut server, &CoreMsg::Cancel { req_id: 2 }).unwrap();
        assert!(matches!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Error {
                req_id: Some(2),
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
        assert!(t0.elapsed().as_secs() < 2);

        // Ping/Pong confirms no stray duplicate Error/IDLE was queued.
        send_core_msg(&mut server, &CoreMsg::Ping).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Pong {
                name: "kokoro-test".to_string(),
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
        let _ = fs::remove_file(&script_path);
    }
}
