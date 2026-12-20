use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crate::adapters::manager::{AdapterSpec, SpawnMode};
use crate::paths::get_adapters_config_path;
use voicy_protocol::AdapterStage;

const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 50;
const DEFAULT_MAX_FAILURES: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AdapterEntry {
    pub name: String,
    pub bin_path: PathBuf,
    pub stage: AdapterStage,
    pub is_primary: bool,
    pub enabled: bool,
    pub idle_timeout_secs: u64,
    pub max_failures: u32,
    pub config: serde_json::Value,
}

impl Default for AdapterEntry {
    fn default() -> Self {
        Self {
            name: String::new(),
            bin_path: PathBuf::new(),
            stage: AdapterStage::Test,
            is_primary: false,
            enabled: true,
            idle_timeout_secs: DEFAULT_IDLE_TIMEOUT_SECS,
            max_failures: DEFAULT_MAX_FAILURES,
            config: serde_json::Value::Null,
        }
    }
}

impl AdapterEntry {
    pub fn to_spec(&self) -> AdapterSpec {
        AdapterSpec {
            name: Some(self.name.clone()),
            bin_path: self.bin_path.clone(),
            config: self.config.clone(),
            is_primary: self.is_primary,
            idle_timeout: Duration::from_secs(self.idle_timeout_secs),
            max_failures: self.max_failures,
            spawn_mode: if self.is_primary {
                SpawnMode::Primary
            } else {
                SpawnMode::Auxiliary
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AdaptersConfig {
    pub adapters: Vec<AdapterEntry>,
}

impl AdaptersConfig {
    pub fn load() -> Self {
        let path = get_adapters_config_path();
        if !path.exists() {
            let template = "# Voicy adapter configuration\n# Example:\n# [[adapters]]\n# name = \"Template\"\n# bin_path = \"/path/to/adapter\"\n# stage = \"Test\"\n# is_primary = true\n# enabled = true\n# idle_timeout_secs = 50\n# max_failures = 3\nadapters = []\n";
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Err(e) = fs::write(&path, template) {
                println!(
                    "[voicy] Warning: Could not create default adapters config at {}: {}",
                    path.display(),
                    e
                );
            } else {
                println!(
                    "[voicy] Created default adapters configuration at {}",
                    path.display()
                );
            }
            return AdaptersConfig::default();
        }

        let content = match fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => {
                println!(
                    "[voicy] Warning: Could not read {}, using empty adapters config: {}",
                    path.display(),
                    e
                );
                return AdaptersConfig::default();
            }
        };

        let mut cfg = match toml::from_str::<AdaptersConfig>(&content) {
            Ok(c) => c,
            Err(e) => {
                println!(
                    "[voicy] Warning: Failed to parse {}, using empty adapters config: {}",
                    path.display(),
                    e
                );
                return AdaptersConfig::default();
            }
        };
        cfg.validate();
        cfg
    }

    pub fn save(&self) -> Result<(), Box<dyn std::error::Error>> {
        let path = get_adapters_config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let toml_str = toml::to_string_pretty(self)?;
        fs::write(&path, toml_str)?;
        Ok(())
    }

    fn validate(&mut self) {
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut valid: Vec<AdapterEntry> = Vec::new();
        for entry in self.adapters.drain(..) {
            let name = entry.name.trim().to_string();
            if name.is_empty() {
                println!("[voicy] Warning: Skipping adapter entry with empty name");
                continue;
            }
            if !seen_names.insert(name.clone()) {
                println!(
                    "[voicy] Warning: Skipping duplicate adapter entry named '{}'",
                    name
                );
                continue;
            }
            let mut entry = entry;
            entry.name = name;
            valid.push(entry);
        }

        let mut primaries: HashMap<AdapterStage, String> = HashMap::new();
        for entry in &mut valid {
            if entry.enabled && entry.is_primary {
                if let Some(first) = primaries.get(&entry.stage) {
                    println!(
                        "[voicy] Warning: Adapter '{}' is marked primary for stage {:?}, but '{}' is already primary; demoting '{}'",
                        entry.name, entry.stage, first, entry.name
                    );
                    entry.is_primary = false;
                } else {
                    primaries.insert(entry.stage, entry.name.clone());
                }
            }
        }

        self.adapters = valid;
    }
}
