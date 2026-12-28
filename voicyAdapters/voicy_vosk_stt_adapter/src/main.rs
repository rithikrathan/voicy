use std::env;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::Value;

use voicy_protocol::{
    recv_core_msg, send_adapter_msg, AdapterMsg, AdapterStage, AdapterState,
    AudioFrame, CoreMsg, SampleFormat,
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
            worker_script: "".to_string(),
            model_dir: "".to_string(),
            sample_rate: 16000,
            words: false,
            grammar: None,
            preload: false,
        }
    }
}

struct WorkerProcess {
    child: Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

impl WorkerProcess {
    fn new(python_bin: &str, script_path: &str) -> Result<Self, String> {
        let mut child = Command::new(python_bin)
            .arg(script_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("Failed to spawn worker subprocess: {}", e))?;

        let stdin = child.stdin.take().ok_or("Failed to acquire worker stdin")?;
        let stdout_raw = child.stdout.take().ok_or("Failed to acquire worker stdout")?;
        let stdout = BufReader::new(stdout_raw);

        Ok(Self { child, stdin, stdout })
    }

    fn send_command(&mut self, cmd: &Value, payload_bytes: Option<&[u8]>) -> Result<Value, String> {
        let mut line = serde_json::to_string(cmd).map_err(|e| e.to_string())?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .map_err(|e| e.to_string())?;
        if let Some(bytes) = payload_bytes {
            self.stdin
                .write_all(bytes)
                .map_err(|e| e.to_string())?;
        }
        self.stdin.flush().map_err(|e| e.to_string())?;

        let mut resp_line = String::new();
        self.stdout
            .read_line(&mut resp_line)
            .map_err(|e| format!("Failed to read from worker: {}", e))?;
        if resp_line.is_empty() {
            return Err("Worker closed stdout unexpectedly".to_string());
        }

        let resp: Value = serde_json::from_str(&resp_line)
            .map_err(|e| format!("Invalid worker JSON response: {} (line: {})", e, resp_line.trim()))?;
        Ok(resp)
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct AdapterWorkerManager {
    python_bin: String,
    worker_script: String,
    current_worker: Option<WorkerProcess>,
    loaded_model_dir: Option<String>,
}

impl AdapterWorkerManager {
    fn new(python_bin: String, worker_script: String) -> Self {
        Self {
            python_bin,
            worker_script,
            current_worker: None,
            loaded_model_dir: None,
        }
    }

    fn ensure_worker(&mut self) -> Result<&mut WorkerProcess, String> {
        if self.current_worker.is_none() {
            let worker = WorkerProcess::new(&self.python_bin, &self.worker_script)?;
            self.current_worker = Some(worker);
            self.loaded_model_dir = None;
        }
        Ok(self.current_worker.as_mut().unwrap())
    }

    fn load_model(&mut self, model_dir: &str, sample_rate: u32, words: bool) -> Result<(), String> {
        if self.loaded_model_dir.as_deref() == Some(model_dir) {
            // Already loaded
            let worker = self.ensure_worker()?;
            let cmd = serde_json::json!({
                "cmd": "ping"
            });
            if let Ok(resp) = worker.send_command(&cmd, None) {
                if resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                    return Ok(());
                }
            }
        }

        let worker = self.ensure_worker()?;
        let cmd = serde_json::json!({
            "cmd": "load",
            "model_dir": model_dir,
            "sample_rate": sample_rate,
            "words": words
        });
        let resp = worker.send_command(&cmd, None)?;
        if resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            self.loaded_model_dir = Some(model_dir.to_string());
            Ok(())
        } else {
            let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
            Err(format!("Failed to load model in worker: {}", err))
        }
    }

    fn transcribe(
        &mut self,
        model_dir: &str,
        sample_rate: u32,
        words: bool,
        grammar: Option<&Vec<String>>,
        pcm_bytes: &[u8],
    ) -> Result<String, String> {
        self.load_model(model_dir, sample_rate, words)?;
        let worker = self.ensure_worker()?;

        let mut cmd = serde_json::json!({
            "cmd": "transcribe",
            "sample_rate": sample_rate,
            "byte_len": pcm_bytes.len()
        });
        if let Some(g) = grammar {
            cmd["grammar"] = serde_json::json!(g);
        } else {
            cmd["grammar"] = Value::Null;
        }

        let resp = worker.send_command(&cmd, Some(pcm_bytes))?;
        if resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            let text = resp.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
            Ok(text)
        } else {
            let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("unknown error");
            Err(format!("Transcription failed in worker: {}", err))
        }
    }

    fn terminate(&mut self) {
        if let Some(mut worker) = self.current_worker.take() {
            worker.kill();
        }
        self.loaded_model_dir = None;
    }
}

fn convert_audio_to_mono_i16le(audio: &AudioFrame) -> Result<Vec<u8>, String> {
    let channels = audio.channels.max(1) as usize;
    let samples_bytes = &audio.samples;

    match audio.format {
        SampleFormat::I16LE => {
            if samples_bytes.len() % 2 != 0 {
                return Err("I16LE audio buffer length is not even".to_string());
            }
            let total_shorts = samples_bytes.len() / 2;
            let mut i16_samples = Vec::with_capacity(total_shorts);
            for chunk in samples_bytes.chunks_exact(2) {
                let val = i16::from_le_bytes([chunk[0], chunk[1]]);
                i16_samples.push(val);
            }

            // Downmix to mono if multi-channel
            let num_frames = i16_samples.len() / channels;
            let mut mono_samples = Vec::with_capacity(num_frames);
            for f in 0..num_frames {
                let mut sum: i32 = 0;
                for c in 0..channels {
                    sum += i16_samples[f * channels + c] as i32;
                }
                let avg = (sum / channels as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                mono_samples.push(avg);
            }

            let mut out_bytes = Vec::with_capacity(mono_samples.len() * 2);
            for s in mono_samples {
                out_bytes.extend_from_slice(&s.to_le_bytes());
            }
            Ok(out_bytes)
        }
        SampleFormat::F32LE => {
            if samples_bytes.len() % 4 != 0 {
                return Err("F32LE audio buffer length is not multiple of 4".to_string());
            }
            let total_floats = samples_bytes.len() / 4;
            let mut f32_samples = Vec::with_capacity(total_floats);
            for chunk in samples_bytes.chunks_exact(4) {
                let val = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                f32_samples.push(val);
            }

            let num_frames = f32_samples.len() / channels;
            let mut mono_samples = Vec::with_capacity(num_frames);
            for f in 0..num_frames {
                let mut sum: f32 = 0.0;
                for c in 0..channels {
                    sum += f32_samples[f * channels + c];
                }
                let avg = sum / channels as f32;
                let scaled = (avg * 32767.0).clamp(i16::MIN as f32, i16::MAX as f32) as i16;
                mono_samples.push(scaled);
            }

            let mut out_bytes = Vec::with_capacity(mono_samples.len() * 2);
            for s in mono_samples {
                out_bytes.extend_from_slice(&s.to_le_bytes());
            }
            Ok(out_bytes)
        }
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
    // Sibling python/worker.py relative to cargo manifest or current dir
    let relative = "python/worker.py";
    if Path::new(relative).exists() {
        return relative.to_string();
    }
    // Fallback
    "python/worker.py".to_string()
}

fn resolve_model_dir(settings: &Settings, config: &Value, meta: &Option<Value>) -> String {
    // Check meta.model first if provided
    if let Some(m) = meta {
        if let Some(model_name) = m.get("model").and_then(|v| v.as_str()) {
            if let Some(models_map) = config.get("models").and_then(|v| v.as_object()) {
                if let Some(model_cfg) = models_map.get(model_name) {
                    if let Some(p) = model_cfg.get("path").and_then(|v| v.as_str()) {
                        if !p.is_empty() {
                            return p.to_string();
                        }
                    }
                    if let Some(p) = model_cfg.get("model_dir").and_then(|v| v.as_str()) {
                        if !p.is_empty() {
                            return p.to_string();
                        }
                    }
                }
            }
        }
    }

    if !settings.model_dir.is_empty() {
        return settings.model_dir.clone();
    }

    // Default model lookup or empty
    "".to_string()
}

fn main() {
    let adapter_id = env::var("VOICY_ADAPTER_ID")
        .unwrap_or_else(|_| "voicy_vosk_stt_adapter".to_string());

    let socket_path = env::var("XDG_RUNTIME_DIR")
        .map(|dir| {
            if dir.trim().is_empty() {
                "/tmp/voicyAdapter.sock".to_string()
            } else {
                format!("{}/voicyAdapter.sock", dir)
            }
        })
        .unwrap_or_else(|_| "/tmp/voicyAdapter.sock".to_string());

    let socket_path = if socket_path.trim().is_empty() {
        "/tmp/voicyAdapter.sock".to_string()
    } else {
        socket_path
    };

    let _stage = AdapterStage::STT;

    eprintln!("Connecting to socket at {}...", socket_path);
    let stream = match std::os::unix::net::UnixStream::connect(&socket_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to connect to UnixStream at {}: {}", socket_path, e);
            std::process::exit(1);
        }
    };

    let stream_clone = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to clone UnixStream: {}", e);
            std::process::exit(1);
        }
    };

    let state = Arc::new(Mutex::new((AdapterState::LAZY, stream_clone)));

    // Send Hello
    {
        let mut guard = state.lock().unwrap();
        if let Err(e) = send_adapter_msg(
            &mut guard.1,
            &AdapterMsg::Hello {
                id: adapter_id.clone(),
                stage: AdapterStage::STT,
            },
        ) {
            eprintln!("Failed to send Hello: {}", e);
            std::process::exit(1);
        }
        guard.0 = AdapterState::IDLE;
        let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
    }

    let settings = Arc::new(Mutex::new(Settings::default()));
    let config_val = Arc::new(Mutex::new(Value::Null));
    let manager = Arc::new(Mutex::new(AdapterWorkerManager::new(
        Settings::default().python_bin,
        Settings::default().worker_script,
    )));

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let active_req_id = Arc::new(Mutex::new(None::<u64>));

    let reader_stream = stream;
    let mut reader = BufReader::new(reader_stream);

    loop {
        let core_msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) => {
                eprintln!("Connection closed or read error: {}", e);
                break;
            }
        };

        match core_msg {
            CoreMsg::Ping => {
                let mut guard = state.lock().unwrap();
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::Pong { name: adapter_id.clone() });
            }
            CoreMsg::Suspend => {
                let mut guard = state.lock().unwrap();
                guard.0 = AdapterState::SUSPEND;
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::SUSPEND });
                drop(guard);

                let mut mgr = manager.lock().unwrap();
                mgr.terminate();
            }
            CoreMsg::Resume => {
                let mut guard = state.lock().unwrap();
                guard.0 = AdapterState::IDLE;
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
            }
            CoreMsg::Halt => {
                let mut guard = state.lock().unwrap();
                guard.0 = AdapterState::HALT;
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::HALT });
                drop(guard);

                let mut mgr = manager.lock().unwrap();
                mgr.terminate();
                break;
            }
            CoreMsg::Cancel { req_id } => {
                let active = *active_req_id.lock().unwrap();
                if active == Some(req_id) {
                    cancel_flag.store(true, Ordering::SeqCst);
                    let mut mgr = manager.lock().unwrap();
                    mgr.terminate();
                }
                let mut guard = state.lock().unwrap();
                guard.0 = AdapterState::IDLE;
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
                let _ = send_adapter_msg(
                    &mut guard.1,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 499,
                        message: "Cancelled".to_string(),
                    },
                );
            }
            CoreMsg::Init { config } => {
                let mut s = Settings::default();
                if let Some(set_map) = config.get("settings").and_then(|v| v.as_object()) {
                    if let Some(pb) = set_map.get("python_bin").and_then(|v| v.as_str()) {
                        s.python_bin = pb.to_string();
                    }
                    if let Some(ws) = set_map.get("worker_script").and_then(|v| v.as_str()) {
                        s.worker_script = resolve_script_path(ws);
                    } else {
                        s.worker_script = resolve_script_path("");
                    }
                    if let Some(md) = set_map.get("model_dir").and_then(|v| v.as_str()) {
                        s.model_dir = md.to_string();
                    }
                    if let Some(sr) = set_map.get("sample_rate").and_then(|v| v.as_u64()) {
                        s.sample_rate = sr as u32;
                    }
                    if let Some(w) = set_map.get("words").and_then(|v| v.as_bool()) {
                        s.words = w;
                    }
                    if let Some(g_arr) = set_map.get("grammar").and_then(|v| v.as_array()) {
                        let mut g_vec = Vec::new();
                        for item in g_arr {
                            if let Some(st) = item.as_str() {
                                g_vec.push(st.to_string());
                            }
                        }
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
                *config_val.lock().unwrap() = config.clone();

                let mut mgr = manager.lock().unwrap();
                mgr.python_bin = s.python_bin.clone();
                mgr.worker_script = s.worker_script.clone();

                if s.preload && !s.model_dir.is_empty() {
                    let _ = mgr.load_model(&s.model_dir, s.sample_rate, s.words);
                }

                let mut guard = state.lock().unwrap();
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
            }
            CoreMsg::RequestAudio { req_id, audio, meta } => {
                let mut guard = state.lock().unwrap();
                guard.0 = AdapterState::BUSY;
                let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::BUSY });
                drop(guard);

                *active_req_id.lock().unwrap() = Some(req_id);
                cancel_flag.store(false, Ordering::SeqCst);

                let settings_clone = settings.lock().unwrap().clone();
                let config_clone = config_val.lock().unwrap().clone();
                let manager_clone = Arc::clone(&manager);
                let state_clone = Arc::clone(&state);
                let active_req_clone = Arc::clone(&active_req_id);
                let cancel_clone = Arc::clone(&cancel_flag);

                thread::spawn(move || {
                    let model_dir = resolve_model_dir(&settings_clone, &config_clone, &meta);
                    let sample_rate = if audio.sample_rate > 0 {
                        audio.sample_rate
                    } else {
                        settings_clone.sample_rate
                    };

                    let res = if model_dir.is_empty() {
                        Err("No model_dir specified in settings or request metadata".to_string())
                    } else {
                        match convert_audio_to_mono_i16le(&audio) {
                            Ok(pcm_bytes) => {
                                if cancel_clone.load(Ordering::SeqCst) {
                                    Err("Cancelled".to_string())
                                } else {
                                    let mut mgr = manager_clone.lock().unwrap();
                                    mgr.transcribe(
                                        &model_dir,
                                        sample_rate,
                                        settings_clone.words,
                                        settings_clone.grammar.as_ref(),
                                        &pcm_bytes,
                                    )
                                }
                            }
                            Err(e) => Err(format!("Audio conversion error: {}", e)),
                        }
                    };

                    let mut guard = state_clone.lock().unwrap();
                    *active_req_clone.lock().unwrap() = None;

                    match res {
                        Ok(text) => {
                            let _ = send_adapter_msg(
                                &mut guard.1,
                                &AdapterMsg::ResponseText {
                                    req_id,
                                    text,
                                    meta: None,
                                    flags: 0,
                                },
                            );
                        }
                        Err(err) => {
                            if err == "Cancelled" {
                                let _ = send_adapter_msg(
                                    &mut guard.1,
                                    &AdapterMsg::Error {
                                        req_id: Some(req_id),
                                        code: 499,
                                        message: "Cancelled".to_string(),
                                    },
                                );
                            } else {
                                let _ = send_adapter_msg(
                                    &mut guard.1,
                                    &AdapterMsg::Error {
                                        req_id: Some(req_id),
                                        code: 500,
                                        message: err,
                                    },
                                );
                            }
                        }
                    }

                    guard.0 = AdapterState::IDLE;
                    let _ = send_adapter_msg(&mut guard.1, &AdapterMsg::StateChanged { state: AdapterState::IDLE });
                });
            }
            CoreMsg::RequestText { req_id, .. } | CoreMsg::RequestJson { req_id, .. } => {
                let mut guard = state.lock().unwrap();
                let _ = send_adapter_msg(
                    &mut guard.1,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "STT adapter expects RequestAudio, not Text or Json".to_string(),
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_audio_conversion_i16le_mono() {
        let samples = vec![0u8, 1u8, 2u8, 3u8]; // two i16 samples: 256, 772
        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples,
        };
        let converted = convert_audio_to_mono_i16le(&frame).unwrap();
        assert_eq!(converted.len(), 4);
        assert_eq!(converted, vec![0u8, 1u8, 2u8, 3u8]);
    }

    #[test]
    fn test_audio_conversion_i16le_stereo_downmix() {
        // Two stereo frames: left=(100, 0), right=(200, 0) -> avg = 150
        let mut samples = Vec::new();
        samples.extend_from_slice(&100_i16.to_le_bytes());
        samples.extend_from_slice(&200_i16.to_le_bytes());

        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 2,
            format: SampleFormat::I16LE,
            samples,
        };
        let converted = convert_audio_to_mono_i16le(&frame).unwrap();
        assert_eq!(converted.len(), 2);
        let val = i16::from_le_bytes([converted[0], converted[1]]);
        assert_eq!(val, 150);
    }

    #[test]
    fn test_audio_conversion_f32le_mono() {
        let mut samples = Vec::new();
        samples.extend_from_slice(&0.0f32.to_le_bytes());
        samples.extend_from_slice(&1.0f32.to_le_bytes());

        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::F32LE,
            samples,
        };
        let converted = convert_audio_to_mono_i16le(&frame).unwrap();
        assert_eq!(converted.len(), 4);
        let s1 = i16::from_le_bytes([converted[0], converted[1]]);
        let s2 = i16::from_le_bytes([converted[2], converted[3]]);
        assert_eq!(s1, 0);
        assert_eq!(s2, 32767);
    }

    #[test]
    fn test_settings_and_model_resolution() {
        let settings = Settings {
            python_bin: "python3".to_string(),
            worker_script: "python/worker.py".to_string(),
            model_dir: "/default/model".to_string(),
            sample_rate: 16000,
            words: false,
            grammar: None,
            preload: false,
        };

        let config = serde_json::json!({
            "models": {
                "en": {
                    "path": "/custom/en/model"
                }
            }
        });

        // Default model dir
        assert_eq!(resolve_model_dir(&settings, &config, &None), "/default/model");

        // Meta model override
        let meta = Some(serde_json::json!({ "model": "en" }));
        assert_eq!(resolve_model_dir(&settings, &config, &meta), "/custom/en/model");
    }
}
