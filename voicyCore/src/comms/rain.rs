// INFO:
// -----------------------------------------------------------------------------
// Name: rain.rs
// Version: 1.0.0
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-12-10
// Description: Structured RAIN IPC message and event definitions.
// -----------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RainEvent {
    Greeting,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RainMessage {
    pub event: RainEvent,
    pub text: String,
    pub timestamp: u128,
}

impl RainMessage {
    pub fn new(event: RainEvent, text: &str) -> Self {
        let timestamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self {
            event,
            text: text.to_string(),
            timestamp,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn greeting() -> String {
        Self::new(RainEvent::Greeting, "hala rain!").to_json()
    }
}
