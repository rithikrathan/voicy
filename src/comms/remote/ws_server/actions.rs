use serde_json::Value;
use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tungstenite::protocol::WebSocket;

use crate::host::target::TargetState;

use super::panes::{list_tmux_panes, pane_names_for_targets, resolve_pane_names};
use super::protocol::{
    normalize_target_dest, payload_bool, payload_str, payload_u8, snapshot_json,
};
use super::{broadcast_msg, DaemonOutMessage, SharedDaemonState};

pub(super) fn ipc(state: &SharedDaemonState, cmd: &str) -> Result<String, String> {
    crate::comms::ipc::send_command_to_path(&state.socket_path, cmd).map_err(|e| e.to_string())
}

pub(super) fn broadcast_targets(
    clients: &Arc<Mutex<HashMap<usize, WebSocket<TcpStream>>>>,
    primary: &Option<String>,
    slots: &HashMap<u8, String>,
) {
    let resolved = resolve_pane_names();
    let pane_names = pane_names_for_targets(&resolved, primary, slots);
    broadcast_msg(
        clients,
        &DaemonOutMessage::TargetsUpdate {
            primary: primary.clone(),
            slots: slots.clone(),
            pane_names,
        },
    );
}

fn current_snapshot(
    state: &SharedDaemonState,
) -> (Option<String>, HashMap<u8, String>) {
    let ts = TargetState::load();
    let primary = state.active_target.lock().ok().and_then(|t| t.clone());
    (primary, ts.slots)
}

fn load_voices_json() -> Option<String> {
    for path in crate::paths::get_voices_json_paths() {
        if path.exists() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if let Ok(voices) = serde_json::from_str::<Vec<Value>>(&content) {
                    let list: Vec<Value> = voices
                        .iter()
                        .map(|v| {
                            serde_json::json!({
                                "name": v["name"].as_str().unwrap_or("Unknown"),
                                "description": v["description"].as_str().unwrap_or(""),
                            })
                        })
                        .collect();
                    return Some(Value::Array(list).to_string());
                }
            }
        }
    }
    None
}

fn parse_voices_text(text: &str) -> Value {
    let list: Vec<Value> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix("- ")?;
            let (name, description) = rest.split_once(':').unwrap_or((rest, ""));
            let name = name.trim();
            if name.is_empty() || name.starts_with("Error") {
                return None;
            }
            Some(serde_json::json!({
                "name": name,
                "description": description.trim(),
            }))
        })
        .collect();
    Value::Array(list)
}

fn dataset_flags_from_status(resp: &str) -> Option<Value> {
    let val: Value = serde_json::from_str(resp.trim()).ok()?;
    let dataset = val.get("dataset")?;
    Some(serde_json::json!({
        "audio_enabled": dataset.get("audio_enabled").and_then(|v| v.as_bool()).unwrap_or(false),
        "text_enabled": dataset.get("text_enabled").and_then(|v| v.as_bool()).unwrap_or(false),
    }))
}

pub(super) fn dispatch_action(
    action: &str,
    payload: Option<&Value>,
    state: &SharedDaemonState,
    clients: &Arc<Mutex<HashMap<usize, WebSocket<TcpStream>>>>,
) -> (bool, String) {
    let normalized = action.trim().to_lowercase();
    match normalized.as_str() {
        "stop_tts" | "stop-tts" | "tts_stop" => match ipc(state, "STOP_TTS") {
            Ok(resp) => (true, resp.trim().to_string()),
            Err(e) => (false, e),
        },
        "queue_free" | "queue-free" | "tts_clear" | "clear_tts" => {
            match ipc(state, "TTS_CLEAR_AND_STOP") {
                Ok(resp) => (true, resp.trim().to_string()),
                Err(e) => (false, e),
            }
        }
        "speak" => {
            let cmd = match payload {
                Some(Value::String(s)) => format!("SPEAK:{}", s),
                Some(val) => format!("SPEAK:{}", val),
                None => return (false, "Missing payload for speak action".to_string()),
            };
            match ipc(state, &cmd) {
                Ok(resp) => (true, resp.trim().to_string()),
                Err(e) => (false, e),
            }
        }
        "status" | "status_full" => match ipc(state, "STATUS_FULL") {
            Ok(resp) => {
                let trimmed = resp.trim();
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(mut val) => {
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert(
                                "client_mode_enabled".to_string(),
                                Value::Bool(state.client_mode_enabled.load(Ordering::SeqCst)),
                            );
                            obj.insert(
                                "client_connected".to_string(),
                                Value::Bool(state.client_connected.load(Ordering::SeqCst)),
                            );
                            obj.insert(
                                "route_tts_to_phone".to_string(),
                                Value::Bool(state.route_tts_to_phone.load(Ordering::SeqCst)),
                            );
                        }
                        (true, val.to_string())
                    }
                    Err(_) => (true, trimmed.to_string()),
                }
            }
            Err(e) => (false, e),
        },
        "list_voices" => {
            if let Some(json) = load_voices_json() {
                return (true, json);
            }
            match ipc(state, "LIST_VOICES") {
                Ok(resp) => (true, parse_voices_text(&resp).to_string()),
                Err(e) => (false, e),
            }
        }
        "target_list" => {
            let (primary, slots) = current_snapshot(state);
            (true, snapshot_json(&primary, &slots))
        }
        "target_set" => {
            let Some(raw_target) = payload_str(payload, "target") else {
                return (false, "Missing payload for target_set action".to_string());
            };
            let dest = normalize_target_dest(&raw_target);
            match ipc(state, &format!("TARGET:{}", dest)) {
                Ok(resp) => {
                    let (primary, slots) = current_snapshot(state);
                    broadcast_targets(clients, &primary, &slots);
                    crate::log_info!("[voicy] [ws] target_set -> {}", resp.trim());
                    (true, snapshot_json(&primary, &slots))
                }
                Err(e) => (false, e),
            }
        }
        "target_slot_set" => {
            let slot = payload_u8(payload, "slot");
            let raw_target = payload_str(payload, "target");
            match (slot, raw_target) {
                (Some(slot), Some(raw_target)) => {
                    let dest = normalize_target_dest(&raw_target);
                    match ipc(state, &format!("TARGET:{}:SLOT:{}", dest, slot)) {
                        Ok(resp) => {
                            let (primary, slots) = current_snapshot(state);
                            broadcast_targets(clients, &primary, &slots);
                            crate::log_info!("[voicy] [ws] target_slot_set -> {}", resp.trim());
                            (true, snapshot_json(&primary, &slots))
                        }
                        Err(e) => (false, e),
                    }
                }
                _ => (false, "Missing payload for target_slot_set action".to_string()),
            }
        }
        "target_slot_clear" => {
            let Some(slot) = payload_u8(payload, "slot") else {
                return (false, "Missing payload for target_slot_clear action".to_string());
            };
            match ipc(state, &format!("TARGET:none:SLOT:{}", slot)) {
                Ok(resp) => {
                    let (primary, slots) = current_snapshot(state);
                    broadcast_targets(clients, &primary, &slots);
                    crate::log_info!("[voicy] [ws] target_slot_clear -> {}", resp.trim());
                    (true, snapshot_json(&primary, &slots))
                }
                Err(e) => (false, e),
            }
        }
        "target_clear_all" => match ipc(state, "TARGET:CLR_ALL") {
            Ok(resp) => {
                let empty_slots: HashMap<u8, String> = HashMap::new();
                broadcast_targets(clients, &None, &empty_slots);
                crate::log_info!("[voicy] [ws] target_clear_all -> {}", resp.trim());
                (
                    true,
                    serde_json::json!({ "primary": null, "slots": {} }).to_string(),
                )
            }
            Err(e) => (false, e),
        },
        "list_tmux_panes" => (true, list_tmux_panes()),
        "list_models" => match ipc(state, "MODEL") {
            Ok(resp) => {
                let mut active = String::new();
                let mut available: Vec<String> = Vec::new();
                for line in resp.lines() {
                    let line = line.trim();
                    if let Some(rest) = line.strip_prefix("Active STT model:") {
                        active = rest.trim().to_string();
                    } else if let Some(rest) = line.strip_prefix("Available models:") {
                        available = rest
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                    }
                }
                (
                    true,
                    serde_json::json!({ "active": active, "available": available }).to_string(),
                )
            }
            Err(e) => (false, e),
        },
        "set_model" => {
            let Some(name) = payload_str(payload, "name") else {
                return (false, "Missing payload for set_model action".to_string());
            };
            match ipc(state, &format!("MODEL:{}", name.trim())) {
                Ok(resp) => {
                    let trimmed = resp.trim().to_string();
                    let success = trimmed.starts_with("Successfully switched");
                    (success, trimmed)
                }
                Err(e) => (false, e),
            }
        }
        "dataset_status" => match ipc(state, "STATUS_FULL") {
            Ok(resp) => match dataset_flags_from_status(&resp) {
                Some(flags) => (true, flags.to_string()),
                None => (true, resp.trim().to_string()),
            },
            Err(e) => (false, e),
        },
        "dataset_audio" => {
            let Some(enabled) = payload_bool(payload) else {
                return (false, "Missing payload for dataset_audio action".to_string());
            };
            let cmd = if enabled {
                "DATASET:AUDIO:ON"
            } else {
                "DATASET:AUDIO:OFF"
            };
            match ipc(state, cmd) {
                Ok(resp) => {
                    let message = ipc(state, "STATUS_FULL")
                        .ok()
                        .and_then(|status| dataset_flags_from_status(&status))
                        .map(|flags| flags.to_string())
                        .unwrap_or_else(|| resp.trim().to_string());
                    (true, message)
                }
                Err(e) => (false, e),
            }
        }
        "dataset_text" => {
            let Some(enabled) = payload_bool(payload) else {
                return (false, "Missing payload for dataset_text action".to_string());
            };
            let cmd = if enabled {
                "DATASET:TEXT:ON"
            } else {
                "DATASET:TEXT:OFF"
            };
            match ipc(state, cmd) {
                Ok(resp) => {
                    let message = ipc(state, "STATUS_FULL")
                        .ok()
                        .and_then(|status| dataset_flags_from_status(&status))
                        .map(|flags| flags.to_string())
                        .unwrap_or_else(|| resp.trim().to_string());
                    (true, message)
                }
                Err(e) => (false, e),
            }
        }
        _ => (
            false,
            format!(
                "Unsupported action '{}': remote clients may not trigger desktop microphone commands",
                action
            ),
        ),
    }
}
