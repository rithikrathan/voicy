// MCP tool definitions and execution for the Voicy daemon.
// Every tool is a thin wrapper over a command on the Voicy IPC socket.

use std::process::Command;

use serde_json::{json, Value};

use crate::comms::ipc::{self, Sockets};
use crate::host::tmux;

pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "speak",
            "description": "Queue text for local TTS playback through the Voicy daemon.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Text to speak. Markdown is cleaned by Voicy." },
                    "voice": { "type": "string", "description": "Optional voice name (for example 'Alba', 'Aldo', 'Alfie'). Defaults to the daemon voice." },
                    "volume": { "type": "number", "minimum": 0.0, "maximum": 1.0, "description": "Optional playback volume from 0.0 to 1.0." }
                },
                "required": ["text"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "stop_tts",
            "description": "Stop the TTS utterance currently playing.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "queue_free",
            "description": "Stop current TTS playback and clear every queued speech job.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "list_voices",
            "description": "List the available on-device TTS voices and their descriptions.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "get_status",
            "description": "Return the daemon's full status: state, active target and slots, STT/TTS models, speaking/recording flags, and dataset settings.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "list_targets",
            "description": "List the primary delivery target and the configured target slots.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "set_target",
            "description": "Set or clear the active delivery target or a target slot. Use target 'here' to resolve the current tmux pane, 'none'/'clear' to clear, or 'clear_all' to wipe every target.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "tmux target such as '%12', 'session:window.pane', 'here', or 'none' to clear." },
                    "slot": { "type": "integer", "minimum": 0, "maximum": 255, "description": "Target slot to set, clear, or query. Omit to operate on the primary target." },
                    "clear_all": { "type": "boolean", "description": "Clear the primary target and every slot." }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_tmux_panes",
            "description": "List tmux panes with their pane id, location, running command, and title, for delivery target selection.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
    ]
}

/// Executes a `tools/call` request and builds the MCP result object.
pub fn call(params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    match dispatch(name, &args) {
        Ok(text) => json!({
            "content": [{ "type": "text", "text": text }],
            "isError": false
        }),
        Err(message) => json!({
            "content": [{ "type": "text", "text": message }],
            "isError": true
        }),
    }
}

fn dispatch(name: &str, args: &Value) -> Result<String, String> {
    match name {
        "speak" => speak(args),
        "stop_tts" => simple("STOP_TTS", "Stopped the current TTS utterance."),
        "queue_free" => simple(
            "TTS_CLEAR_AND_STOP",
            "Stopped playback and cleared the TTS queue.",
        ),
        "list_voices" => send_trimmed("LIST_VOICES"),
        "get_status" => send_trimmed("STATUS_FULL"),
        "list_targets" => send_trimmed("TARGET:LIST"),
        "set_target" => set_target(args),
        "list_tmux_panes" => list_tmux_panes(),
        other => Err(format!("Unknown tool: {}", other)),
    }
}

fn speak(args: &Value) -> Result<String, String> {
    let text = args
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or("Missing required argument 'text'.")?;

    let mut payload = json!({ "text": text });

    if let Some(voice) = args
        .get("voice")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|voice| !voice.is_empty())
    {
        payload["voice"] = json!(canonical_voice(voice)?);
    }

    if let Some(volume) = args.get("volume").and_then(Value::as_f64) {
        if !(0.0..=1.0).contains(&volume) {
            return Err("Argument 'volume' must be between 0.0 and 1.0.".to_string());
        }
        payload["volume"] = json!(volume);
    }

    let response = send(&format!("SPEAK:{}", payload))?;
    Ok(match response.trim() {
        "ok" => "Speech queued.".to_string(),
        other => other.to_string(),
    })
}

/// Resolves a requested voice against the daemon's catalog, normalizing its casing.
fn canonical_voice(requested: &str) -> Result<String, String> {
    let catalog = send("LIST_VOICES")?;
    let voices = parse_voices(&catalog);

    if voices.is_empty() {
        return Err(format!(
            "Cannot validate voice '{}': the daemon returned no voice catalog.",
            requested
        ));
    }

    match voices
        .iter()
        .find(|name| name.eq_ignore_ascii_case(requested))
    {
        Some(name) => Ok(name.clone()),
        None => Err(format!(
            "Unknown voice '{}'. Available voices: {}.",
            requested,
            voices.join(", ")
        )),
    }
}

/// Extracts voice names from the daemon's `LIST_VOICES` text (`- Name: description`).
fn parse_voices(catalog: &str) -> Vec<String> {
    catalog
        .lines()
        .filter_map(|line| {
            let entry = line.trim().strip_prefix("- ")?;
            let (name, _) = entry.split_once(':')?;
            let name = name.trim();
            if name.is_empty() || name.eq_ignore_ascii_case("error") {
                None
            } else {
                Some(name.to_string())
            }
        })
        .collect()
}

fn set_target(args: &Value) -> Result<String, String> {
    if args
        .get("clear_all")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return send_trimmed("TARGET:CLR_ALL");
    }

    let slot = match args.get("slot").filter(|slot| !slot.is_null()) {
        Some(value) => Some(
            value
                .as_u64()
                .filter(|slot| *slot <= 255)
                .ok_or("Argument 'slot' must be an integer from 0 to 255.")?
                as u8,
        ),
        None => None,
    };

    let target = args
        .get("target")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|target| !target.is_empty());

    match (target, slot) {
        (Some(target), Some(slot)) => {
            if is_clear(target) {
                send_trimmed(&format!("TARGET::SLOT:{}", slot))
            } else {
                let resolved = resolve_target(target)?;
                send_trimmed(&format!("TARGET:{}:SLOT:{}", resolved, slot))
            }
        }
        (Some(target), None) => {
            if is_clear(target) {
                send_trimmed("TARGET:none")
            } else {
                let resolved = resolve_target(target)?;
                send_trimmed(&format!("TARGET:{}", resolved))
            }
        }
        (None, Some(slot)) => send_trimmed(&format!("TARGET:SLOT:{}", slot)),
        (None, None) => Err("Provide 'target', 'slot', or 'clear_all'.".to_string()),
    }
}

fn resolve_target(target: &str) -> Result<String, String> {
    if target.eq_ignore_ascii_case("here") || target.eq_ignore_ascii_case("this") {
        return tmux::get_env_tmux_pane()
            .or_else(tmux::get_active_pane)
            .ok_or_else(|| "Cannot resolve the current tmux pane (not running inside tmux).".to_string());
    }

    if target.starts_with('%') {
        return Ok(target.to_string());
    }

    Ok(tmux::resolve_pane_id(target).unwrap_or_else(|| target.to_string()))
}

fn is_clear(target: &str) -> bool {
    matches!(
        target.to_ascii_lowercase().as_str(),
        "none" | "clear" | "null"
    )
}

fn list_tmux_panes() -> Result<String, String> {
    let output = Command::new("tmux")
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{?session_attached,attached,detached}\t#{session_name}:#{window_index}.#{pane_index}\t#{pane_id}\t#{pane_current_command}\t#{pane_title}",
        ])
        .output()
        .map_err(|err| format!("Failed to run tmux: {}", err))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("tmux list-panes failed: {}", stderr.trim()));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.splitn(5, '\t');
        let attached = parts.next().unwrap_or("detached");
        let location = parts.next().unwrap_or("");
        let pane_id = parts.next().unwrap_or("");
        let command = parts.next().unwrap_or("");
        let title = parts.next().unwrap_or("");

        if pane_id.is_empty() {
            continue;
        }

        let mut entry = format!("{} ({}) {} [{}]", pane_id, attached, location, command);
        if !title.trim().is_empty() {
            entry.push(' ');
            entry.push_str(title.trim());
        }
        lines.push(entry);
    }

    if lines.is_empty() {
        return Ok("No tmux panes found.".to_string());
    }
    Ok(lines.join("\n"))
}

fn send(cmd: &str) -> Result<String, String> {
    ipc::send_command(Sockets::Voicy, cmd).map_err(|err| err.to_string())
}

fn send_trimmed(cmd: &str) -> Result<String, String> {
    Ok(send(cmd)?.trim().to_string())
}

fn simple(cmd: &str, ok_message: &str) -> Result<String, String> {
    let response = send(cmd)?;
    Ok(match response.trim() {
        "ok" => ok_message.to_string(),
        other => other.to_string(),
    })
}
