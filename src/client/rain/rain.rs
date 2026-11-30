// INFO:
// -----------------------------------------------------------------------------
// Name: rain.rs
// Version: 1.0.0 (vulnerable, unoptimized, untested)
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-11-30
// Description: RAIN agent integration protocol, message schema, and event payloads
// -----------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use std::time::SystemTime;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RainMessage {
    pub event: String,
    pub text: String,
    pub timestamp: u128,
}

impl RainMessage {
    pub fn new(event: &str, text: &str) -> Self {
        let timestamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self {
            event: event.to_string(),
            text: text.to_string(),
            timestamp,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn speech(text: &str) -> String {
        Self::new("speech", text).to_json()
    }

    pub fn greeting() -> String {
        Self::new("greeting", "hala rain!").to_json()
    }
}
