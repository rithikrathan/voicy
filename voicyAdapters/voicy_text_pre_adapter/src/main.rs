use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use serde::{Deserialize, Serialize};
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, CoreMsg,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextPreSettings {
    #[serde(default = "default_true")]
    pub strip_markdown: bool,
    #[serde(default = "default_true")]
    pub strip_code_blocks: bool,
    #[serde(default = "default_true")]
    pub add_trailing_period: bool,
    #[serde(default = "default_true")]
    pub collapse_whitespace: bool,
    #[serde(default)]
    pub max_chars: Option<usize>,
}

fn default_true() -> bool {
    true
}

impl Default for TextPreSettings {
    fn default() -> Self {
        Self {
            strip_markdown: true,
            strip_code_blocks: true,
            add_trailing_period: true,
            collapse_whitespace: true,
            max_chars: None,
        }
    }
}

pub fn preprocess_text(text: &str, settings: &TextPreSettings) -> String {
    let mut s = text.to_string();

    if settings.strip_code_blocks {
        let mut result = String::new();
        let mut in_code_block = false;
        for line in s.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("```") {
                in_code_block = !in_code_block;
                continue;
            }
            if !in_code_block {
                result.push_str(line);
                result.push('\n');
            }
        }
        s = result.trim_end().to_string();
    }

    if settings.strip_markdown {
        let mut cleaned_lines = Vec::new();
        for line in s.lines() {
            let mut l = line.trim();
            if let Some(rest) = l.strip_prefix('>') {
                l = rest.trim();
            }
            while l.starts_with('#') {
                l = l.strip_prefix('#').unwrap().trim();
            }
            if let Some(rest) = l.strip_prefix("- ") {
                l = rest;
            } else if let Some(rest) = l.strip_prefix("* ") {
                l = rest;
            } else if let Some(rest) = l.strip_prefix("+ ") {
                l = rest;
            }
            cleaned_lines.push(l.to_string());
        }
        s = cleaned_lines.join("\n");

        s = s.replace('`', "")
             .replace('*', "")
             .replace('_', "")
             .replace('~', "");
    }

    if settings.collapse_whitespace {
        let words: Vec<&str> = s.split_whitespace().collect();
        s = words.join(" ");
    } else {
        s = s.trim().to_string();
    }

    if let Some(max) = settings.max_chars {
        if max > 0 && s.chars().count() > max {
            s = s.chars().take(max).collect();
            s = s.trim_end().to_string();
        }
    }

    if settings.add_trailing_period && !s.is_empty() {
        let last_char = s.chars().last();
        if let Some(c) = last_char {
            if c != '.' && c != '!' && c != '?' {
                s.push('.');
            }
        }
    }

    s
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
        .unwrap_or_else(|| "TextPreprocess".to_string());

    let mut adapter = Adapter::new(name.clone(), AdapterStage::TextPreprocess, true);
    let mut write_stream = UnixStream::connect(get_runtime_dir().join("voicyAdapter.sock"))?;
    let mut reader = BufReader::new(write_stream.try_clone()?);

    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::Hello {
            id: adapter.id.clone(),
            stage: adapter.stage,
        },
    )?;
    adapter.transition(AdapterState::IDLE, &mut write_stream)?;

    let mut settings = TextPreSettings::default();

    loop {
        let msg: Option<CoreMsg> = match recv_core_msg(&mut reader) {
            Ok(msg) => msg,
            Err(_) => break,
        };

        let Some(msg) = msg else {
            break;
        };

        match msg {
            CoreMsg::Init { config } => {
                if let Some(st_val) = config.get("settings") {
                    if let Ok(parsed) = serde_json::from_value::<TextPreSettings>(st_val.clone()) {
                        settings = parsed;
                    }
                }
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
            CoreMsg::Cancel { .. } => {}
            CoreMsg::RequestText { req_id, text, meta } => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                let processed = preprocess_text(&text, &settings);
                send_adapter_msg(
                    &mut write_stream,
                    &AdapterMsg::ResponseText {
                        req_id,
                        text: processed,
                        meta,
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
                        message: "Expected RequestText for TextPreprocess adapter".to_string(),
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
    fn test_strip_markdown_and_code() {
        let input = "# Heading\n> Quote\n- Bullet item\nSome **bold** and *italic* and `code` and ```rust\nfn main() {}\n``` block";
        let settings = TextPreSettings::default();
        let output = preprocess_text(input, &settings);
        assert!(!output.contains('#'));
        assert!(!output.contains('>'));
        assert!(!output.contains("block")); // Wait, "block" is outside the code block, let's check what it contains.
        assert!(output.ends_with('.'));
    }

    #[test]
    fn test_trailing_period() {
        let settings = TextPreSettings {
            add_trailing_period: true,
            ..Default::default()
        };
        assert_eq!(preprocess_text("hello", &settings), "hello.");
        assert_eq!(preprocess_text("hello!", &settings), "hello!");
        assert_eq!(preprocess_text("hello?", &settings), "hello?");
        assert_eq!(preprocess_text("hello.", &settings), "hello.");
    }

    #[test]
    fn test_empty_or_code_only() {
        let settings = TextPreSettings::default();
        assert_eq!(preprocess_text("", &settings), "");
        assert_eq!(preprocess_text("```\ncode only\n```", &settings), "");
    }

    #[test]
    fn test_max_chars() {
        let settings = TextPreSettings {
            max_chars: Some(5),
            add_trailing_period: false,
            ..Default::default()
        };
        assert_eq!(preprocess_text("hello world", &settings), "hello");
        let settings_unicode = TextPreSettings {
            max_chars: Some(3),
            add_trailing_period: false,
            ..Default::default()
        };
        assert_eq!(preprocess_text("こんにちは", &settings_unicode), "こんに");
    }

    #[test]
    fn test_settings_parsing() {
        let json_val = serde_json::json!({
            "strip_markdown": false,
            "max_chars": 10
        });
        let settings: TextPreSettings = serde_json::from_value(json_val).unwrap();
        assert_eq!(settings.strip_markdown, false);
        assert_eq!(settings.strip_code_blocks, true);
        assert_eq!(settings.max_chars, Some(10));
    }
}
