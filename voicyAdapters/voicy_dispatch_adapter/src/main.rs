use std::fs::{self, OpenOptions};
use std::io::{self, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, CoreMsg,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchSettings {
    #[serde(default = "default_stdout_echo")]
    pub stdout_echo: bool,
    #[serde(default)]
    pub log_path: Option<String>,
    #[serde(default = "default_format")]
    pub format: String,
}

fn default_stdout_echo() -> bool {
    true
}

fn default_format() -> String {
    "jsonl".to_string()
}

impl Default for DispatchSettings {
    fn default() -> Self {
        Self {
            stdout_echo: true,
            log_path: None,
            format: default_format(),
        }
    }
}

impl DispatchSettings {
    pub fn from_config(config: Option<&Value>) -> Self {
        if let Some(cfg) = config {
            if let Some(settings_val) = cfg.get("settings") {
                if let Ok(settings) = serde_json::from_value::<DispatchSettings>(settings_val.clone()) {
                    return settings;
                }
            }
            if let Ok(settings) = serde_json::from_value::<DispatchSettings>(cfg.clone()) {
                return settings;
            }
        }
        Self::default()
    }
}

fn get_runtime_dir() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !runtime_dir.trim().is_empty() {
            return PathBuf::from(runtime_dir);
        }
    }
    PathBuf::from("/tmp")
}

fn dispatch_event(text: &str, meta: Option<&Value>, settings: &DispatchSettings) -> io::Result<Value> {
    let timestamp_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    let record = json!({
        "timestamp_ms": timestamp_ms,
        "text": text,
        "meta": meta
    });

    let line = if settings.format == "text" {
        text.to_string()
    } else {
        serde_json::to_string(&record)?
    };

    if settings.stdout_echo {
        println!("{}", line);
    }

    let mut logged = false;
    if let Some(path_str) = &settings.log_path {
        if !path_str.trim().is_empty() {
            let path = PathBuf::from(path_str);
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)?;
                }
            }
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            writeln!(file, "{}", line)?;
            logged = true;
        }
    }

    Ok(json!({
        "dispatched": true,
        "format": settings.format,
        "logged": logged
    }))
}

fn main() -> io::Result<()> {
    let name = std::env::var("VOICY_ADAPTER_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Dispatch".to_string());

    let mut adapter = Adapter::new(name.clone(), AdapterStage::Dispatch, true);
    let socket_path = get_runtime_dir().join("voicyAdapter.sock");
    let mut write_stream = match UnixStream::connect(&socket_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[dispatch:{}] Failed to connect to socket at {:?}: {}", name, socket_path, e);
            return Err(e);
        }
    };
    let mut reader = BufReader::new(write_stream.try_clone()?);

    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::Hello {
            id: adapter.id.clone(),
            stage: adapter.stage,
        },
    )?;
    adapter.transition(AdapterState::IDLE, &mut write_stream)?;

    let mut settings = DispatchSettings::default();

    loop {
        let msg: Option<CoreMsg> = match recv_core_msg(&mut reader) {
            Ok(msg) => msg,
            Err(e) => {
                eprintln!("[dispatch:{}] Invalid message: {}", name, e);
                continue;
            }
        };

        let Some(msg) = msg else {
            break;
        };

        match msg {
            CoreMsg::Init { config } => {
                settings = DispatchSettings::from_config(Some(&config));
            }
            CoreMsg::Ping => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                send_adapter_msg(&mut write_stream, &AdapterMsg::Pong { name: name.clone() })?;
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::Suspend => {
                adapter.transition(AdapterState::SUSPEND, &mut write_stream)?;
            }
            CoreMsg::Resume => {
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::Halt => {
                adapter.transition(AdapterState::HALT, &mut write_stream)?;
                break;
            }
            CoreMsg::Cancel { req_id } => {
                let _ = req_id;
            }
            CoreMsg::RequestText { req_id, text, meta } => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                match dispatch_event(&text, meta.as_ref(), &settings) {
                    Ok(payload) => {
                        send_adapter_msg(
                            &mut write_stream,
                            &AdapterMsg::ResponseJson {
                                req_id,
                                payload,
                                flags: 0,
                            },
                        )?;
                    }
                    Err(e) => {
                        send_adapter_msg(
                            &mut write_stream,
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 500,
                                message: e.to_string(),
                            },
                        )?;
                    }
                }
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::RequestJson { req_id, payload } => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                let text = payload
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| payload.to_string());
                let meta = payload.get("meta");

                match dispatch_event(&text, meta, &settings) {
                    Ok(resp_payload) => {
                        send_adapter_msg(
                            &mut write_stream,
                            &AdapterMsg::ResponseJson {
                                req_id,
                                payload: resp_payload,
                                flags: 0,
                            },
                        )?;
                    }
                    Err(e) => {
                        send_adapter_msg(
                            &mut write_stream,
                            &AdapterMsg::Error {
                                req_id: Some(req_id),
                                code: 500,
                                message: e.to_string(),
                            },
                        )?;
                    }
                }
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::RequestAudio { req_id, .. } => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                send_adapter_msg(
                    &mut write_stream,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Expected RequestText or RequestJson for Dispatch adapter".to_string(),
                    },
                )?;
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_dispatch_settings_defaults_and_parsing() {
        let defaults = DispatchSettings::default();
        assert!(defaults.stdout_echo);
        assert_eq!(defaults.log_path, None);
        assert_eq!(defaults.format, "jsonl");

        let json_config = json!({
            "settings": {
                "stdout_echo": false,
                "log_path": "/tmp/test_voicy_dispatch.log",
                "format": "text"
            }
        });
        let settings = DispatchSettings::from_config(Some(&json_config));
        assert!(!settings.stdout_echo);
        assert_eq!(settings.log_path, Some("/tmp/test_voicy_dispatch.log".to_string()));
        assert_eq!(settings.format, "text");
    }

    #[test]
    fn test_dispatch_event_jsonl() {
        let tmp_file = std::env::temp_dir().join(format!("voicy_dispatch_test_{}.jsonl", uuid_lite()));
        let settings = DispatchSettings {
            stdout_echo: false,
            log_path: Some(tmp_file.to_str().unwrap().to_string()),
            format: "jsonl".to_string(),
        };

        let res = dispatch_event("hello world", Some(&json!({"confidence": 0.99})), &settings);
        assert!(res.is_ok());
        let val = res.unwrap();
        assert_eq!(val["dispatched"], true);
        assert_eq!(val["format"], "jsonl");
        assert_eq!(val["logged"], true);

        let content = fs::read_to_string(&tmp_file).unwrap();
        assert!(content.contains("hello world"));
        assert!(content.contains("confidence"));

        let _ = fs::remove_file(&tmp_file);
    }

    #[test]
    fn test_dispatch_event_text() {
        let tmp_file = std::env::temp_dir().join(format!("voicy_dispatch_test_{}.txt", uuid_lite()));
        let settings = DispatchSettings {
            stdout_echo: false,
            log_path: Some(tmp_file.to_str().unwrap().to_string()),
            format: "text".to_string(),
        };

        let res = dispatch_event("plain text transcript", None, &settings);
        assert!(res.is_ok());
        let val = res.unwrap();
        assert_eq!(val["dispatched"], true);
        assert_eq!(val["format"], "text");
        assert_eq!(val["logged"], true);

        let content = fs::read_to_string(&tmp_file).unwrap();
        assert_eq!(content.trim(), "plain text transcript");

        let _ = fs::remove_file(&tmp_file);
    }

    fn uuid_lite() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos() as u64
    }
}
