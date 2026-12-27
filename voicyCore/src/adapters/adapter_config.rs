use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crate::adapters::manager::{
    AdapterSpec, SpawnMode, DEFAULT_IDLE_TIMEOUT, DEFAULT_MAX_FAILURES,
    DEFAULT_REQUEST_TIMEOUT,
};
use crate::paths::get_adapters_config_path;
use voicy_protocol::{AdapterMode, AdapterStage};

fn is_empty_json_value(value: &serde_json::Value) -> bool {
    value.is_null()
        || value
            .as_object()
            .map(|map| map.is_empty())
            .unwrap_or(false)
}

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
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub config: serde_json::Value,
    pub mode: Option<AdapterMode>,
    pub skip_stages: Vec<AdapterStage>,
    pub request_timeout_secs: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
    #[serde(skip_serializing_if = "is_empty_json_value")]
    pub settings: serde_json::Value,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub models: HashMap<String, serde_json::Value>,
}

impl Default for AdapterEntry {
    fn default() -> Self {
        Self {
            name: String::new(),
            bin_path: PathBuf::new(),
            stage: AdapterStage::Test,
            is_primary: false,
            enabled: true,
            idle_timeout_secs: DEFAULT_IDLE_TIMEOUT.as_secs(),
            max_failures: DEFAULT_MAX_FAILURES,
            config: serde_json::Value::Null,
            mode: None,
            skip_stages: Vec::new(),
            request_timeout_secs: DEFAULT_REQUEST_TIMEOUT.as_secs(),
            args: Vec::new(),
            env: HashMap::new(),
            settings: serde_json::Value::Object(Default::default()),
            models: HashMap::new(),
        }
    }
}

impl AdapterEntry {
    pub fn to_spec(&self) -> AdapterSpec {
        let mut folded = match &self.config {
            serde_json::Value::Null => serde_json::Map::new(),
            serde_json::Value::Object(map) => map.clone(),
            other => {
                let mut map = serde_json::Map::new();
                map.insert("config".to_string(), other.clone());
                map
            }
        };
        folded.insert(
            "stage".to_string(),
            serde_json::to_value(self.stage).unwrap_or(serde_json::Value::Null),
        );
        folded.insert(
            "mode".to_string(),
            match self.mode {
                Some(mode) => serde_json::to_value(mode).unwrap_or(serde_json::Value::Null),
                None => serde_json::Value::Null,
            },
        );
        folded.insert(
            "skip_stages".to_string(),
            serde_json::to_value(&self.skip_stages).unwrap_or(serde_json::Value::Null),
        );
        folded.insert("settings".to_string(), self.settings.clone());
        folded.insert(
            "models".to_string(),
            serde_json::to_value(&self.models).unwrap_or(serde_json::Value::Null),
        );

        AdapterSpec {
            name: Some(self.name.clone()),
            stage: Some(self.stage),
            bin_path: self.bin_path.clone(),
            config: serde_json::Value::Object(folded),
            is_primary: self.is_primary,
            idle_timeout: Duration::from_secs(self.idle_timeout_secs),
            max_failures: self.max_failures,
            spawn_mode: if self.is_primary {
                SpawnMode::Primary
            } else {
                SpawnMode::Auxiliary
            },
            request_timeout: Duration::from_secs(self.request_timeout_secs),
            args: self.args.clone(),
            env: self.env.clone(),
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

    pub fn find_by_name(&self, name: &str) -> Option<&AdapterEntry> {
        self.adapters.iter().find(|entry| entry.name == name)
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

            if let Some(mode) = entry.mode {
                if !entry.stage.supports_mode(mode) {
                    println!(
                        "[voicy] Warning: Adapter '{}' mode {:?} is not supported for stage {:?}; clearing mode",
                        entry.name, mode, entry.stage
                    );
                    entry.mode = None;
                }
            }

            if entry.request_timeout_secs == 0 {
                println!(
                    "[voicy] Warning: Adapter '{}' request_timeout_secs is 0; resetting to {}s",
                    entry.name,
                    DEFAULT_REQUEST_TIMEOUT.as_secs()
                );
                entry.request_timeout_secs = DEFAULT_REQUEST_TIMEOUT.as_secs();
            }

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

#[cfg(test)]
mod tests {
    use super::*;
    use voicy_protocol::AdapterStage;

    #[test]
    fn parses_minimal_legacy_toml() {
        let raw = r#"
[[adapters]]
name = "alpha"
bin_path = "/bin/alpha"
stage = "Test"
is_primary = true
enabled = true
idle_timeout_secs = 50
max_failures = 3

[[adapters]]
name = "beta"
bin_path = "/bin/beta"
stage = "Test"
is_primary = false
enabled = true
"#;
        let cfg: AdaptersConfig = toml::from_str(raw).unwrap();
        assert_eq!(cfg.adapters.len(), 2);
        let alpha = &cfg.adapters[0];
        assert_eq!(alpha.mode, None);
        assert!(alpha.skip_stages.is_empty());
        assert_eq!(alpha.request_timeout_secs, DEFAULT_REQUEST_TIMEOUT.as_secs());
        assert!(alpha.args.is_empty());
        assert!(alpha.env.is_empty());
        assert_eq!(alpha.settings, serde_json::json!({}));
        assert!(alpha.models.is_empty());
        assert_eq!(alpha.config, serde_json::Value::Null);
    }

    #[test]
    fn parses_full_phase1_schema_and_folds_spec() {
        let raw = r#"
[[adapters]]
name = "whisper-fast"
bin_path = "/bin/whisper"
stage = "STT"
is_primary = true
enabled = true
mode = "extend"
skip_stages = ["AudioPostprocess"]
request_timeout_secs = 45
args = ["--threads", "4"]

[adapters.env]
API_KEY = "secret"

[adapters.settings]
provider = "cpu"
num_threads = 4

[adapters.models.small-int8]
path = "/models/small"
language = "en"
"#;
        let mut cfg: AdaptersConfig = toml::from_str(raw).unwrap();
        cfg.validate();
        assert_eq!(cfg.adapters.len(), 1);
        let entry = cfg.find_by_name("whisper-fast").unwrap();
        // STT does not support mode, so validation clears it.
        assert_eq!(entry.mode, None);
        assert_eq!(entry.skip_stages, vec![AdapterStage::AudioPostprocess]);
        assert_eq!(entry.request_timeout_secs, 45);
        assert_eq!(entry.args, vec!["--threads", "4"]);
        assert_eq!(entry.env.get("API_KEY").map(String::as_str), Some("secret"));
        assert_eq!(entry.settings["provider"], "cpu");
        assert_eq!(entry.models["small-int8"]["language"], "en");

        let spec = entry.to_spec();
        assert_eq!(spec.request_timeout, Duration::from_secs(45));
        assert_eq!(spec.args, vec!["--threads", "4"]);
        assert_eq!(spec.env.get("API_KEY").map(String::as_str), Some("secret"));
        assert_eq!(spec.config["stage"], "STT");
        assert!(spec.config["mode"].is_null());
        assert_eq!(spec.config["skip_stages"][0], "AudioPostprocess");
        assert_eq!(spec.config["settings"]["provider"], "cpu");
        assert_eq!(spec.config["models"]["small-int8"]["language"], "en");
    }

    #[test]
    fn preserves_non_null_config_fields_in_spec() {
        let mut entry = AdapterEntry::default();
        entry.name = "alpha".into();
        entry.stage = AdapterStage::Dispatch;
        entry.mode = Some(AdapterMode::Extend);
        entry.config = serde_json::json!({"legacy": 7});
        let spec = entry.to_spec();
        assert_eq!(spec.config["legacy"], 7);
        assert_eq!(spec.config["stage"], "Dispatch");
        assert_eq!(spec.config["mode"], "extend");
    }

    #[test]
    fn toml_save_reload_roundtrip() {
        // save/load uses the user's config path; test the serialization path directly.
        let mut cfg = AdaptersConfig::default();
        cfg.adapters.push(AdapterEntry {
            name: "pre".into(),
            bin_path: PathBuf::from("/bin/pre"),
            stage: AdapterStage::AudioPreprocess,
            is_primary: true,
            enabled: true,
            mode: Some(AdapterMode::Override),
            skip_stages: vec![AdapterStage::Dispatch],
            request_timeout_secs: 30,
            args: vec!["--fast".into()],
            env: HashMap::from([("FOO".into(), "bar".into())]),
            settings: serde_json::json!({"k": "v"}),
            models: HashMap::from([("m".into(), serde_json::json!({"path": "/m"}))]),
            ..Default::default()
        });
        cfg.adapters.push(AdapterEntry {
            name: "legacy".into(),
            bin_path: PathBuf::from("/bin/legacy"),
            stage: AdapterStage::Test,
            ..Default::default()
        });
        let serialized = toml::to_string_pretty(&cfg).unwrap();
        let mut parsed: AdaptersConfig = toml::from_str(&serialized).unwrap();
        parsed.validate();
        assert_eq!(parsed.adapters.len(), 2);
        let pre = parsed.find_by_name("pre").unwrap();
        assert_eq!(pre.mode, Some(AdapterMode::Override));
        assert_eq!(pre.skip_stages, vec![AdapterStage::Dispatch]);
        assert_eq!(pre.request_timeout_secs, 30);
        assert_eq!(pre.args, vec!["--fast"]);
        assert_eq!(pre.env.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(pre.settings["k"], "v");
        assert_eq!(pre.models["m"]["path"], "/m");
        let legacy = parsed.find_by_name("legacy").unwrap();
        assert_eq!(legacy.request_timeout_secs, DEFAULT_REQUEST_TIMEOUT.as_secs());
        assert_eq!(legacy.settings, serde_json::json!({}));
    }

    #[test]
    fn validate_clears_invalid_mode_and_resets_zero_timeout() {
        let raw = r#"
[[adapters]]
name = "dispatch-override"
bin_path = "/bin/a"
stage = "Dispatch"
is_primary = true
mode = "override"
request_timeout_secs = 0

[[adapters]]
name = "stt-extend"
bin_path = "/bin/b"
stage = "STT"
is_primary = true
enabled = false
mode = "extend"
"#;
        let mut cfg: AdaptersConfig = toml::from_str(raw).unwrap();
        cfg.validate();
        let d = cfg.find_by_name("dispatch-override").unwrap();
        assert_eq!(d.mode, None);
        assert_eq!(d.request_timeout_secs, DEFAULT_REQUEST_TIMEOUT.as_secs());
        let s = cfg.find_by_name("stt-extend").unwrap();
        assert_eq!(s.mode, None);
    }

    #[test]
    fn validate_allows_dispatch_extend_and_preprocess_modes() {
        let raw = r#"
[[adapters]]
name = "dispatch"
bin_path = "/bin/a"
stage = "Dispatch"
is_primary = true
mode = "extend"

[[adapters]]
name = "post"
bin_path = "/bin/b"
stage = "TextPostprocess"
is_primary = true
mode = "override"
"#;
        let mut cfg: AdaptersConfig = toml::from_str(raw).unwrap();
        cfg.validate();
        assert_eq!(cfg.find_by_name("dispatch").unwrap().mode, Some(AdapterMode::Extend));
        assert_eq!(cfg.find_by_name("post").unwrap().mode, Some(AdapterMode::Override));
    }

    #[test]
    fn validate_demotes_duplicate_primaries_and_skips_bad_names() {
        let raw = r#"
[[adapters]]
name = "  "
bin_path = "/bin/empty"
stage = "Test"

[[adapters]]
name = "first"
bin_path = "/bin/a"
stage = "STT"
is_primary = true

[[adapters]]
name = "first"
bin_path = "/bin/dup"
stage = "STT"
is_primary = true

[[adapters]]
name = "second"
bin_path = "/bin/b"
stage = "STT"
is_primary = true
"#;
        let mut cfg: AdaptersConfig = toml::from_str(raw).unwrap();
        cfg.validate();
        assert_eq!(cfg.adapters.len(), 2);
        let first = cfg.find_by_name("first").unwrap();
        let second = cfg.find_by_name("second").unwrap();
        assert!(first.is_primary);
        assert!(!second.is_primary);
    }
}
