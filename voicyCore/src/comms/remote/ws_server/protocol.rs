use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "type")]
pub enum ClientInMessage {
    #[serde(rename = "DELIVER_TEXT")]
    DeliverText {
        text: String,
        #[serde(default)]
        is_btw: bool,
        #[serde(default)]
        is_dictate: bool,
        #[serde(default)]
        slot: Option<u8>,
        #[serde(default)]
        target: Option<String>,
        #[serde(default = "default_true")]
        press_enter: bool,
    },
    #[serde(rename = "KEY_PRESS")]
    KeyPress {
        key: String,
        #[serde(default)]
        is_dictate: bool,
        #[serde(default)]
        slot: Option<u8>,
        #[serde(default)]
        target: Option<String>,
    },
    #[serde(rename = "CLIENT_STATE")]
    ClientState { state: String },
    #[serde(rename = "SET_TTS_ROUTING")]
    SetTtsRouting { route_to_phone: bool },
    #[serde(rename = "ACTION")]
    Action {
        action: String,
        #[serde(default)]
        payload: Option<Value>,
        #[serde(default)]
        request_id: Option<String>,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "type")]
pub enum DaemonOutMessage {
    #[serde(rename = "STATUS_UPDATE")]
    StatusUpdate {
        target: Option<String>,
        #[serde(rename = "is_btw")]
        is_btw: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        target_name: Option<String>,
    },
    #[serde(rename = "CLIENT_STATUS")]
    ClientStatus { enabled: bool },
    #[serde(rename = "STATE_UPDATE")]
    StateUpdate { state: String },
    #[serde(rename = "TTS_PROMPT")]
    TtsPrompt { text: String },
    #[serde(rename = "TARGETS_UPDATE")]
    TargetsUpdate {
        primary: Option<String>,
        slots: HashMap<u8, String>,
        pane_names: HashMap<String, String>,
    },
    #[serde(rename = "ACTION_RESULT")]
    ActionResult {
        action: String,
        success: bool,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
}

pub(super) fn payload_str(payload: Option<&Value>, key: &str) -> Option<String> {
    payload
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

pub(super) fn payload_u8(payload: Option<&Value>, key: &str) -> Option<u8> {
    payload
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_u64())
        .and_then(|n| u8::try_from(n).ok())
}

pub(super) fn payload_bool(payload: Option<&Value>) -> Option<bool> {
    match payload {
        Some(Value::Bool(b)) => Some(*b),
        Some(v) => v.get("enabled").and_then(|e| e.as_bool()),
        None => None,
    }
}

pub(super) fn normalize_target_dest(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("clear")
        || trimmed.eq_ignore_ascii_case("null")
    {
        "none".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(super) fn snapshot_json(primary: &Option<String>, slots: &HashMap<u8, String>) -> String {
    serde_json::json!({
        "primary": primary,
        "slots": slots,
    })
    .to_string()
}
