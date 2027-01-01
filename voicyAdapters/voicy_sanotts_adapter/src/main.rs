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

fn resolve_worker_script(configured: Option<&str>) -> PathBuf {
    if let Some(path) = configured.filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(path);
    }
    if let Ok(path) = env::var("VOICY_SANOTTS_WORKER") {
        if !path.trim().is_empty() {
            return PathBuf::from(path);
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("python/worker.py");
            if candidate.exists() {
                return candidate;
            }
            let dev_candidate =
                parent.join("../../voicyAdapters/voicy_sanotts_adapter/python/worker.py");
            if dev_candidate.exists() {
                return dev_candidate;
            }
        }
    }
    let current = PathBuf::from("python/worker.py");
    if current.exists() {
        return current;
    }
    if let Ok(manifest) = env::var("CARGO_MANIFEST_DIR") {
        let p = PathBuf::from(manifest).join("python/worker.py");
        if p.exists() {
            return p;
        }
    }
    current
}

fn send_cmd(stdin: &mut ChildStdin, cmd: &Value) -> Result<(), String> {
    let mut s = serde_json::to_string(cmd).map_err(|e| e.to_string())?;
    s.push('\n');
    stdin
        .write_all(s.as_bytes())
        .and_then(|_| stdin.flush())
        .map_err(|e| e.to_string())
}

fn checkout_worker(
    slot: &Arc<Mutex<WorkerSlot>>,
    settings: &Settings,
    script_path: &PathBuf,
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
            .arg(script_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("Failed to spawn sanotts worker: {}", e))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to open worker stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to open worker stdout".to_string())?;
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
    voice: &str,
    model_dir: Option<&str>,
    fallback_rate: u32,
) -> Result<u32, String> {
    let load_cmd = json!({
        "cmd": "load",
        "voice": voice,
        "model_dir": model_dir,
    });
    send_cmd(stdin, &load_cmd)?;
    let (tag, payload) = read_tagged_frame_le(stdout)
        .map_err(|e| format!("Failed to read sanotts load response: {}", e))?;
    if tag != b'J' {
        return Err(format!("Unexpected sanotts load response tag: {}", tag));
    }
    let resp: Value = serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
    if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let err = resp
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown load error");
        return Err(err.to_string());
    }
    Ok(resp
        .get("sample_rate")
        .and_then(|v| v.as_u64())
        .map(|sr| sr as u32)
        .filter(|&sr| sr > 0)
        .unwrap_or(fallback_rate))
}

fn main() -> io::Result<()> {
    let name = adapter_id("sanotts-tts");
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

    let worker_slot = Arc::new(Mutex::new(WorkerSlot::new()));
    let settings = Arc::new(Mutex::new(Settings::default()));

    loop {
        let core_msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("[voicy_sanotts_adapter] socket read error: {}", e);
                break;
            }
        };

        match core_msg {
            CoreMsg::Init { config } => {
                let cfg = {
                    let mut set_guard = settings.lock().unwrap();
                    if let Some(s) = config.get("settings") {
                        if let Some(py) = s.get("python_bin").and_then(|v| v.as_str()) {
                            if !py.trim().is_empty() {
                                set_guard.python_bin = py.to_string();
                            }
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
                            if sr > 0 {
                                set_guard.sample_rate = sr as u32;
                            }
                        }
                        if let Some(pr) = s.get("preload").and_then(|v| v.as_bool()) {
                            set_guard.preload = pr;
                        }
                    }
                    set_guard.clone()
                };

                if cfg.preload {
                    let slot = Arc::clone(&worker_slot);
                    let shared_w = Arc::clone(&shared);
                    thread::spawn(move || {
                        let script_path = resolve_worker_script(cfg.worker_script.as_deref());
                        let key = format!(
                            "{}|{}|{}|{}",
                            cfg.python_bin,
                            script_path.display(),
                            cfg.default_voice,
                            cfg.model_dir.as_deref().unwrap_or("")
                        );
                        match checkout_worker(&slot, &cfg, &script_path, &key) {
                            Ok((gen, mut stdin, mut stdout, needs_load, mut sr)) => {
                                let res = if needs_load {
                                    load_worker(
                                        &mut stdin,
                                        &mut stdout,
                                        &cfg.default_voice,
                                        cfg.model_dir.as_deref(),
                                        cfg.sample_rate,
                                    )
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
            CoreMsg::Resume => {
                let mut s = shared.lock().unwrap();
                if s.state == AdapterState::SUSPEND {
                    s.transition(AdapterState::IDLE);
                }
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
                    let voice = meta
                        .as_ref()
                        .and_then(|m| m.get("voice"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&cfg.default_voice)
                        .to_string();
                    let script_path = resolve_worker_script(cfg.worker_script.as_deref());
                    let load_key = format!(
                        "{}|{}|{}|{}",
                        cfg.python_bin,
                        script_path.display(),
                        cfg.default_voice,
                        cfg.model_dir.as_deref().unwrap_or("")
                    );

                    let checked = checkout_worker(&slot, &cfg, &script_path, &load_key);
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
                            sr = load_worker(
                                &mut stdin,
                                &mut stdout,
                                &cfg.default_voice,
                                cfg.model_dir.as_deref(),
                                cfg.sample_rate,
                            )?;
                        }
                        if cancel.load(Ordering::SeqCst) {
                            return Err("Cancelled".to_string());
                        }
                        let synth_cmd = json!({
                            "cmd": "synth",
                            "req_id": req_id,
                            "text": text,
                            "voice": voice,
                        });
                        send_cmd(&mut stdin, &synth_cmd)?;

                        loop {
                            if cancel.load(Ordering::SeqCst) {
                                return Err("Cancelled".to_string());
                            }
                            let (tag, payload) = read_tagged_frame_le(&mut stdout)
                                .map_err(|e| format!("Worker read error: {}", e))?;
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
                                let resp: Value =
                                    serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
                                if let Some(end_sr) = resp.get("sample_rate").and_then(|v| v.as_u64())
                                {
                                    if end_sr > 0 {
                                        sr = end_sr as u32;
                                    }
                                }
                                if resp.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                                    let err = resp
                                        .get("error")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("Synthesis failed");
                                    return Err(err.to_string());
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
        std::env::temp_dir().join(format!("voicy_sanotts_{}_{}_{}", std::process::id(), seq, name))
    }

    #[test]
    fn settings_default() {
        let settings = Settings::default();
        assert_eq!(settings.python_bin, "python3");
        assert_eq!(settings.default_voice, "heart-nano");
        assert_eq!(settings.sample_rate, 24000);
        assert!(!settings.preload);
    }

    #[test]
    fn client_connects_reads_worker_sample_rate_and_handles_suspend() {
        let script_path = temp_path("worker.py");
        fs::write(
            &script_path,
            r#"
import sys, json, struct
def send(tag, payload):
    sys.stdout.buffer.write(tag + struct.pack("<I", len(payload)) + payload)
    sys.stdout.buffer.flush()
while True:
    line = sys.stdin.readline()
    if not line: break
    req = json.loads(line)
    if req["cmd"] == "load":
        send(b"J", json.dumps({"ok": True, "sample_rate": 16000}).encode())
    elif req["cmd"] == "synth":
        send(b"A", b"\x00\x00\x00\x00")
        send(b"E", json.dumps({"ok": True, "sample_rate": 16000}).encode())
"#,
        )
        .unwrap();

        let sock = temp_path("sock");
        let _ = fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        let sock_client = sock.clone();
        let client = thread::spawn(move || {
            let stream = connect_adapter_socket_at(&sock_client).unwrap();
            run_client(stream, "sanotts-test".to_string()).unwrap();
        });

        let (mut server, _) = listener.accept().unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Hello {
                id: "sanotts-test".to_string(),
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
                        "worker_script": script_path,
                        "sample_rate": 24000
                    }
                }),
            },
        )
        .unwrap();
        send_core_msg(
            &mut server,
            &CoreMsg::RequestText {
                req_id: 2,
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
        match recv_adapter_msg(&mut server).unwrap().unwrap() {
            AdapterMsg::ResponseAudio { audio, flags, .. } => {
                assert_eq!(audio.sample_rate, 16000);
                assert_eq!(flags, FLAG_STREAM_CHUNK);
            }
            other => panic!("expected chunk, got {:?}", other),
        }
        match recv_adapter_msg(&mut server).unwrap().unwrap() {
            AdapterMsg::ResponseAudio { audio, flags, .. } => {
                assert_eq!(audio.sample_rate, 16000);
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
        send_core_msg(&mut server, &CoreMsg::Suspend).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::SUSPEND,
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
