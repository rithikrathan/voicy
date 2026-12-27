use serde::Deserialize;
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, CoreMsg,
};

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Rule {
    pub pattern: String,
    pub replace: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TextPostSettings {
    #[serde(default = "default_true")]
    pub enable_defaults: bool,
    #[serde(default = "default_true")]
    pub trim: bool,
    #[serde(default)]
    pub exact: Vec<Rule>,
    #[serde(default)]
    pub starts_with: Vec<Rule>,
}

fn default_true() -> bool {
    true
}

impl Default for TextPostSettings {
    fn default() -> Self {
        Self {
            enable_defaults: true,
            trim: true,
            exact: Vec::new(),
            starts_with: Vec::new(),
        }
    }
}

pub fn strip_prefix<'input>(text: &'input str, prefix: &str) -> Option<&'input str> {
    let lower = text.to_ascii_lowercase();
    if !lower.starts_with(prefix) {
        return None;
    }
    let rest = &text[prefix.len()..];
    if let Some(c) = rest.chars().next() {
        if c.is_alphanumeric() || c == '_' {
            return None;
        }
    }
    Some(rest.trim_start_matches(|c: char| c == ',' || c == ':' || c == ';' || c.is_whitespace()))
}

pub fn postprocess_text(text: &str, settings: &TextPostSettings) -> String {
    let text = if settings.trim {
        text.trim()
    } else {
        text
    };
    if text.is_empty() {
        return String::new();
    }

    let normalized = text
        .trim_end_matches(['.', '?', '!', ',', ';', ':'])
        .trim()
        .to_ascii_lowercase();

    for rule in &settings.exact {
        if normalized == rule.pattern.to_ascii_lowercase() {
            let mut out = rule.replace.clone();
            if out.contains("${rest}") {
                out = out.replace("${rest}", "");
            }
            return out;
        }
    }

    for rule in &settings.starts_with {
        let pat = rule.pattern.to_ascii_lowercase();
        if let Some(rest) = strip_prefix(text, &pat) {
            let mut out = rule.replace.clone();
            out = out.replace("${rest}", rest);
            return out;
        }
    }

    if settings.enable_defaults {
        if let Some(rest) = strip_prefix(text, "by the way").or_else(|| strip_prefix(text, "btw")) {
            let rest = rest.trim_end_matches(['.', '?', '!', ',', ';', ':']).trim();
            return if rest.is_empty() {
                "/btw".to_string()
            } else {
                format!("/btw {}", rest)
            };
        }
    }

    text.to_string()
}

fn get_runtime_dir() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !runtime_dir.trim().is_empty() {
            return PathBuf::from(runtime_dir);
        }
    }
    PathBuf::from("/tmp")
}

fn main() -> io::Result<()> {
    let name = std::env::var("VOICY_ADAPTER_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "TextPostprocess".to_string());

    let mut adapter = Adapter::new(name.clone(), AdapterStage::TextPostprocess, true);
    let socket_path = get_runtime_dir().join("voicyAdapter.sock");
    let mut write_stream = UnixStream::connect(socket_path)?;
    let mut reader = BufReader::new(write_stream.try_clone()?);

    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::Hello {
            id: adapter.id.clone(),
            stage: adapter.stage,
        },
    )?;
    adapter.transition(AdapterState::IDLE, &mut write_stream)?;

    let mut settings = TextPostSettings::default();

    loop {
        let msg: Option<CoreMsg> = match recv_core_msg(&mut reader) {
            Ok(msg) => msg,
            Err(e) => {
                eprintln!("Invalid message: {}", e);
                continue;
            }
        };

        let Some(msg) = msg else {
            break;
        };

        match msg {
            CoreMsg::Ping => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                send_adapter_msg(&mut write_stream, &AdapterMsg::Pong { name: name.clone() })?;
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::Halt => {
                adapter.transition(AdapterState::HALT, &mut write_stream)?;
                break;
            }
            CoreMsg::Suspend => {
                adapter.transition(AdapterState::SUSPEND, &mut write_stream)?;
            }
            CoreMsg::Resume => {
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::Init { config } => {
                if let Some(val) = config.get("settings") {
                    if let Ok(parsed) = serde_json::from_value::<TextPostSettings>(val.clone()) {
                        settings = parsed;
                    }
                }
            }
            CoreMsg::Cancel { .. } => {}
            CoreMsg::RequestText { req_id, text, .. } => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                let processed = postprocess_text(&text, &settings);
                send_adapter_msg(
                    &mut write_stream,
                    &AdapterMsg::ResponseText {
                        req_id,
                        text: processed,
                        meta: None,
                        flags: 0,
                    },
                )?;
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::RequestAudio { req_id, .. } | CoreMsg::RequestJson { req_id, .. } => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                send_adapter_msg(
                    &mut write_stream,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Expected RequestText for TextPostprocess adapter".to_string(),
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

    #[test]
    fn test_exact_rules() {
        let settings = TextPostSettings {
            enable_defaults: false,
            trim: true,
            exact: vec![Rule {
                pattern: "hello".to_string(),
                replace: "greetings".to_string(),
            }],
            starts_with: vec![],
        };
        assert_eq!(postprocess_text("Hello!", &settings), "greetings");
        assert_eq!(postprocess_text("hello.", &settings), "greetings");
    }

    #[test]
    fn test_starts_with_rules() {
        let settings = TextPostSettings {
            enable_defaults: false,
            trim: true,
            exact: vec![],
            starts_with: vec![Rule {
                pattern: "note".to_string(),
                replace: "NOTE: ${rest}".to_string(),
            }],
        };
        assert_eq!(postprocess_text("note: buy milk", &settings), "NOTE: buy milk");
        // Word boundary check: "notebook" should not match prefix "note"
        assert_eq!(postprocess_text("notebook", &settings), "notebook");
    }

    #[test]
    fn test_defaults() {
        let settings = TextPostSettings::default();
        assert_eq!(postprocess_text("by the way, hi", &settings), "/btw hi");
        assert_eq!(postprocess_text("btw.", &settings), "/btw");

        let disabled_settings = TextPostSettings {
            enable_defaults: false,
            ..Default::default()
        };
        assert_eq!(postprocess_text("btw hi", &disabled_settings), "btw hi");
    }

    #[test]
    fn test_unmatched_and_empty() {
        let settings = TextPostSettings::default();
        assert_eq!(postprocess_text("  some random text  ", &settings), "some random text");
        assert_eq!(postprocess_text("   ", &settings), "");
    }
}
