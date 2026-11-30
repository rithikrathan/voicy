use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;

use crate::paths::get_runtime_target_file_path;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TargetState {
    pub target: Option<String>,
    #[serde(default)]
    pub slots: HashMap<u8, String>,
}

impl TargetState {
    pub fn load() -> Self {
        let runtime_path = get_runtime_target_file_path();
        if runtime_path.exists() {
            if let Ok(content) = fs::read_to_string(&runtime_path) {
                if let Ok(state) = serde_json::from_str::<TargetState>(&content) {
                    return state;
                }
            }
        }
        TargetState::default()
    }

    pub fn save(&self) {
        if let Ok(json_str) = serde_json::to_string_pretty(self) {
            let runtime_path = get_runtime_target_file_path();
            if let Some(parent) = runtime_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&runtime_path, &json_str);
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
                if slot == 0 {
                    self.slots.insert(10, t.to_string());
                } else if slot == 10 {
                    self.slots.insert(0, t.to_string());
                }
            }
            _ => {
                self.slots.remove(&slot);
                if slot == 0 {
                    self.slots.remove(&10);
                } else if slot == 10 {
                    self.slots.remove(&0);
                }
            }
        }
        self.save();
    }

    pub fn get_slot(&self, slot: u8) -> Option<&String> {
        if slot == 0 {
            self.slots.get(&0).or_else(|| self.slots.get(&10))
        } else if slot == 10 {
            self.slots.get(&10).or_else(|| self.slots.get(&0))
        } else {
            self.slots.get(&slot)
        }
    }

    pub fn clear_all(&mut self) {
        self.target = None;
        self.slots.clear();
        self.save();
    }
}
