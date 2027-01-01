use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
#[cfg(feature = "native")]
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use voicy_protocol::{
    adapter_id, connect_adapter_socket, decode_pcm_mono_f32, recv_core_msg, send_adapter_msg,
    AdapterMsg, AdapterStage, AdapterState, CoreMsg,
};
#[cfg(feature = "native")]
use voicy_protocol::FLAG_STREAM_END;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AdapterConfig {
    #[serde(default = "default_model_path")]
    model_path: String,
    language: Option<String>,
    threads: Option<u32>,
    #[serde(default = "default_backend")]
    backend: String,
    #[serde(default)]
    preload: bool,
}

fn default_model_path() -> String {
    "models/ggml-model.bin".to_string()
}

fn default_backend() -> String {
    "auto".to_string()
}

struct ModelState {
    config: AdapterConfig,
    raw_config: Value,
    #[cfg(feature = "native")]
    model: Option<transcribe_cpp::Model>,
    #[cfg(not(feature = "native"))]
    model: Option<()>,
}

impl ModelState {
    fn new() -> Self {
        Self {
            config: AdapterConfig {
                model_path: default_model_path(),
                language: None,
                threads: None,
                backend: default_backend(),
                preload: false,
            },
            raw_config: Value::Null,
            model: None,
        }
    }

    fn drop_model(&mut self) {
        self.model = None;
    }

    #[cfg(feature = "native")]
    fn ensure_model(&mut self) -> Result<&transcribe_cpp::Model, String> {
        if self.model.is_none() {
            let path = Path::new(&self.config.model_path);
            if !path.exists() {
                return Err(format!("Model file not found at: {}", self.config.model_path));
            }
            let model = transcribe_cpp::Model::load(path)
                .map_err(|e| format!("Failed to load transcribe-cpp model: {:?}", e))?;
            self.model = Some(model);
        }
        Ok(self.model.as_ref().unwrap())
    }

    #[cfg(not(feature = "native"))]
    fn ensure_model(&mut self) -> Result<&(), String> {
        Err("Adapter compiled without --features native. Rebuild with --features native to enable transcribe-cpp STT support.".to_string())
    }
}

fn config_model_path_from_meta(config: &Value, model_name: &str) -> Option<String> {
    config
        .get("models")
        .and_then(|m| m.get(model_name))
        .and_then(|m| m.get("path"))
        .and_then(|p| p.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn transition_and_send(
    state: &mut AdapterState,
    next: AdapterState,
    writer: &mut UnixStream,
) -> io::Result<()> {
    if state.try_transition(next).is_ok() {
        send_adapter_msg(writer, &AdapterMsg::StateChanged { state: next })?;
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let name = adapter_id("voicy_transcribe_cpp_adapter");
    let stream = connect_adapter_socket()?;
    run_client(stream, name)
}

fn run_client(stream: UnixStream, adapter_name: String) -> io::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    send_adapter_msg(
        &mut writer,
        &AdapterMsg::Hello {
            id: adapter_name.clone(),
            stage: AdapterStage::STT,
        },
    )?;

    let mut current_state = AdapterState::LAZY;
    transition_and_send(&mut current_state, AdapterState::IDLE, &mut writer)?;

    let mut model_state = ModelState::new();

    loop {
        let msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("[voicy_transcribe_cpp_adapter] socket read error: {}", e);
                break;
            }
        };

        match msg {
            CoreMsg::Ping => {
                send_adapter_msg(
                    &mut writer,
                    &AdapterMsg::Pong {
                        name: adapter_name.clone(),
                    },
                )?;
            }
            CoreMsg::Init { config } => {
                model_state.raw_config = config.clone();
                if let Some(settings) = config.get("settings") {
                    match serde_json::from_value::<AdapterConfig>(settings.clone()) {
                        Ok(cfg) => {
                            if cfg.model_path != model_state.config.model_path {
                                model_state.drop_model();
                            }
                            model_state.config = cfg;
                        }
                        Err(e) => {
                            eprintln!("[voicy_transcribe_cpp_adapter] invalid settings: {}", e);
                        }
                    }
                }
                if model_state.config.preload && current_state == AdapterState::IDLE {
                    let _ = model_state.ensure_model();
                }
            }
            CoreMsg::Suspend => {
                model_state.drop_model();
                transition_and_send(&mut current_state, AdapterState::SUSPEND, &mut writer)?;
            }
            CoreMsg::Resume => {
                transition_and_send(&mut current_state, AdapterState::IDLE, &mut writer)?;
                if model_state.config.preload {
                    let _ = model_state.ensure_model();
                }
            }
            CoreMsg::Halt => {
                model_state.drop_model();
                transition_and_send(&mut current_state, AdapterState::HALT, &mut writer)?;
                break;
            }
            CoreMsg::Cancel { req_id } => {
                // In-process requests execute synchronously; acknowledge stale/queued cancels cleanly.
                send_adapter_msg(
                    &mut writer,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 499,
                        message: "Cancelled".to_string(),
                    },
                )?;
                if current_state == AdapterState::BUSY {
                    transition_and_send(&mut current_state, AdapterState::IDLE, &mut writer)?;
                }
            }
            CoreMsg::RequestAudio {
                req_id,
                audio,
                meta,
            } => {
                if current_state != AdapterState::IDLE {
                    send_adapter_msg(
                        &mut writer,
                        &AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: 409,
                            message: format!("Adapter not IDLE (state: {:?})", current_state),
                        },
                    )?;
                    continue;
                }
                transition_and_send(&mut current_state, AdapterState::BUSY, &mut writer)?;

                if let Some(model_name) = meta
                    .as_ref()
                    .and_then(|m| m.get("model"))
                    .and_then(|v| v.as_str())
                {
                    if let Some(path) =
                        config_model_path_from_meta(&model_state.raw_config, model_name)
                    {
                        if path != model_state.config.model_path {
                            model_state.config.model_path = path;
                            model_state.drop_model();
                        }
                    }
                }

                match decode_pcm_mono_f32(&audio) {
                    Err(e) => {
                        send_adapter_msg(
                            &mut writer,
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 400,
                                message: e,
                            },
                        )?;
                    }
                    Ok(samples) => match model_state.ensure_model() {
                        Err(e) => {
                            let _ = samples;
                            send_adapter_msg(
                                &mut writer,
                                &AdapterMsg::Error {
                                    req_id: Some(req_id),
                                    code: 501,
                                    message: e,
                                },
                            )?;
                        }
                        Ok(model) => {
                            #[cfg(feature = "native")]
                            {
                                match model.session() {
                                    Err(err) => {
                                        send_adapter_msg(
                                            &mut writer,
                                            &AdapterMsg::Error {
                                                req_id: Some(req_id),
                                                code: 500,
                                                message: format!(
                                                    "Failed to create session: {:?}",
                                                    err
                                                ),
                                            },
                                        )?;
                                    }
                                    Ok(mut session) => {
                                        if let Some(lang) = &model_state.config.language {
                                            let _ = session.set_language(Some(lang));
                                        }
                                        if let Some(threads) = model_state.config.threads {
                                            let _ = session.set_threads(threads as i32);
                                        }
                                        match session.run(&samples) {
                                            Ok(text) => {
                                                send_adapter_msg(
                                                    &mut writer,
                                                    &AdapterMsg::ResponseText {
                                                        req_id,
                                                        text,
                                                        meta: None,
                                                        flags: FLAG_STREAM_END,
                                                    },
                                                )?;
                                            }
                                            Err(err) => {
                                                send_adapter_msg(
                                                    &mut writer,
                                                    &AdapterMsg::Error {
                                                        req_id: Some(req_id),
                                                        code: 500,
                                                        message: format!(
                                                            "Inference error: {:?}",
                                                            err
                                                        ),
                                                    },
                                                )?;
                                            }
                                        }
                                    }
                                }
                            }
                            #[cfg(not(feature = "native"))]
                            {
                                let _ = (model, samples);
                            }
                        }
                    },
                }

                transition_and_send(&mut current_state, AdapterState::IDLE, &mut writer)?;
            }
            CoreMsg::RequestText { req_id, .. }
            | CoreMsg::RequestJson { req_id, .. }
            | CoreMsg::RequestAudioStream { req_id, .. } => {
                send_adapter_msg(
                    &mut writer,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Expected RequestAudio for STT adapter".to_string(),
                    },
                )?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use voicy_protocol::{connect_adapter_socket_at, recv_adapter_msg, send_core_msg, AudioFrame, SampleFormat};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn model_override_reads_real_config() {
        let cfg = serde_json::json!({
            "models": {
                "tiny": { "path": "/models/ggml-tiny.bin" }
            }
        });
        assert_eq!(
            config_model_path_from_meta(&cfg, "tiny").as_deref(),
            Some("/models/ggml-tiny.bin")
        );
        assert_eq!(config_model_path_from_meta(&cfg, "missing"), None);
    }

    #[test]
    fn suspend_drops_model_and_stays_suspended() {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let sock = std::env::temp_dir().join(format!(
            "voicy_tcpp_{}_{}.sock",
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();

        let sock_client = sock.clone();
        let client = thread::spawn(move || {
            let stream = connect_adapter_socket_at(&sock_client).unwrap();
            run_client(stream, "tcpp-test".to_string()).unwrap();
        });

        let (mut server, _) = listener.accept().unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Hello {
                id: "tcpp-test".to_string(),
                stage: AdapterStage::STT,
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
                config: serde_json::json!({
                    "settings": { "model_path": "default.bin" },
                    "models": { "fast": { "path": "fast.bin" } }
                }),
            },
        )
        .unwrap();
        send_core_msg(
            &mut server,
            &CoreMsg::RequestAudio {
                req_id: 3,
                audio: AudioFrame {
                    sample_rate: 16000,
                    channels: 1,
                    format: SampleFormat::I16LE,
                    samples: vec![0, 0, 10, 0],
                },
                meta: Some(serde_json::json!({ "model": "fast" })),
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
            AdapterMsg::Error {
                req_id: Some(3),
                code: 501,
                ..
            }
        ));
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
        // Confirm adapter stays in SUSPEND until Resume (Ping does not emit IDLE).
        send_core_msg(&mut server, &CoreMsg::Ping).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::Pong {
                name: "tcpp-test".to_string(),
            }
        );
        send_core_msg(&mut server, &CoreMsg::Resume).unwrap();
        assert_eq!(
            recv_adapter_msg(&mut server).unwrap().unwrap(),
            AdapterMsg::StateChanged {
                state: AdapterState::IDLE,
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
        let _ = std::fs::remove_file(&sock);
    }
}
