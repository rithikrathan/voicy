use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct DatasetVerifiedEntry {
    pub sample_id: String,
    pub file_sha256: String,
    pub status: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct DatasetFailedEntry {
    pub sample_id: String,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "type")]
pub enum ClientInMessage {
    #[serde(rename = "AUTH")]
    Auth { token: String },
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
        #[serde(default)]
        request_id: Option<String>,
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
    #[serde(rename = "TTS_ACK")]
    TtsAck {
        request_id: String,
        status: String,
        #[serde(default)]
        message: Option<String>,
    },
    #[serde(rename = "DATASET_DUMP_BEGIN")]
    DatasetDumpBegin {
        dump_id: String,
        expected_count: u64,
        total_bytes: u64,
    },
    #[serde(rename = "DATASET_SAMPLE_BEGIN")]
    DatasetSampleBegin {
        dump_id: String,
        sample_id: String,
        source: String,
        filename: String,
        size_bytes: u64,
        file_sha256: String,
        sample_rate: u32,
        duration_ms: u64,
        created_at: String,
    },
    #[serde(rename = "DATASET_SAMPLE_END")]
    DatasetSampleEnd { dump_id: String, sample_id: String },
    #[serde(rename = "DATASET_DUMP_COMMIT")]
    DatasetDumpCommit { dump_id: String },
    #[serde(rename = "DATASET_DUMP_ABORT")]
    DatasetDumpAbort { dump_id: String },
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
    #[serde(rename = "AUTH_RESULT")]
    AuthResult {
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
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
    TtsPrompt {
        request_id: String,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        raw_text: Option<String>,
        preprocessed: bool,
        interrupt: bool,
    },
    #[serde(rename = "TTS_CANCEL")]
    TtsCancel {
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    #[serde(rename = "TTS_CLEAR")]
    TtsClear {},
    #[serde(rename = "DATASET_DUMP_READY")]
    DatasetDumpReady {
        dump_id: String,
        max_chunk_bytes: u64,
        max_file_bytes: u64,
        max_batch_files: u64,
        max_batch_bytes: u64,
    },
    #[serde(rename = "DATASET_SAMPLE_ACK")]
    DatasetSampleAck {
        dump_id: String,
        sample_id: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    #[serde(rename = "DATASET_DUMP_ACK")]
    DatasetDumpAck {
        dump_id: String,
        verified: Vec<DatasetVerifiedEntry>,
        failed: Vec<DatasetFailedEntry>,
    },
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
