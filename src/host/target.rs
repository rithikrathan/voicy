// INFO:
// -----------------------------------------------------------------------------
// Name: target.rs
// Version: 1.0.0
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-12-10
// Description: Persistent primary and slot-based target state management.
// -----------------------------------------------------------------------------

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;

use crate::paths::get_runtime_target_file_path;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TargetState {
    pub target: Option<String>,
    #[serde(default)]
    pub slots: HashMap<u8, String>, // 256 unique slots
}

impl TargetState {
    pub fn load() -> Self {
        let runtime_path = get_runtime_target_file_path();
        if runtime_path.exists() {
            match fs::read_to_string(&runtime_path) {
                Ok(content) => match serde_json::from_str::<TargetState>(&content) {
                    Ok(state) => return state,
                    Err(e) => crate::log_info!(
                        "[voicy] Warning: Failed to parse {}: {}",
                        runtime_path.display(),
                        e
                    ),
                },
                Err(e) => {
                    crate::log_info!(
                        "[voicy] Warning: Failed to read {}: {}",
                        runtime_path.display(),
                        e
                    )
                }
            }
        }
        TargetState::default()
    }

    // save current target configuration so this persist across daemon restart
    pub fn save(&self) {
        let runtime_path = get_runtime_target_file_path();
        let json_str = match serde_json::to_string_pretty(self) {
            Ok(s) => s,
            Err(e) => {
                crate::log_info!("[voicy] Warning: Failed to serialize target state: {}", e);
                return;
            }
        };

        if let Some(parent) = runtime_path.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                crate::log_info!(
                    "[voicy] Warning: Failed to create runtime dir {}: {}",
                    parent.display(),
                    e
                );
                return;
            }
        }

        if let Err(e) = fs::write(&runtime_path, &json_str) {
            crate::log_info!(
                "[voicy] Warning: Failed to write {}: {}",
                runtime_path.display(),
                e
            );
        }
    }

    pub fn set_primary(&mut self, target: Option<&str>) {
        self.target = target.map(|s| s.to_string());
        self.save();
    }

    pub fn set_slot(&mut self, slot: u8, target: Option<&str>) {
        match target {
            Some(t) if !t.is_empty() && t != "none" => {
                self.slots.insert(slot, t.to_string());
            }
            _ => {
                self.slots.remove(&slot);
            }
        }
        self.save();
    }

    pub fn get_slot(&self, slot: u8) -> Option<&String> {
        self.slots.get(&slot)
    }

    pub fn clear_slot(&mut self, slot: u8) {
        self.slots.remove(&slot);
        self.save();
    }

    pub fn clear_primary(&mut self) {
        self.target = None;
        self.save();
    }

    pub fn clear_all(&mut self) {
        self.target = None;
        self.slots.clear();
        self.save();
    }
}
