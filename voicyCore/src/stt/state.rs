use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

use crate::paths::get_stt_state_path;

/// Persisted language-pack state for the primary STT adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SttState {
    pub active_language: String,
    pub loaded_languages: Vec<String>,
}

impl Default for SttState {
    fn default() -> Self {
        Self {
            active_language: "en".to_string(),
            loaded_languages: vec!["en".to_string()],
        }
    }
}

impl SttState {
    pub fn load() -> Self {
        let path = get_stt_state_path();
        Self::load_from(&path).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Option<Self> {
        let content = fs::read_to_string(path).ok()?;
        let mut state: SttState = serde_json::from_str(&content).ok()?;
        state.normalize();
        Some(state)
    }

    pub fn save(&self) -> Result<(), Box<dyn std::error::Error>> {
        let path = get_stt_state_path();
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let mut normalized = self.clone();
        normalized.normalize();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&normalized)?;
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        fs::write(&tmp, json)?;
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(Box::new(e));
        }
        Ok(())
    }

    pub fn normalize(&mut self) {
        self.active_language = self.active_language.trim().to_ascii_lowercase();
        if self.active_language.is_empty() {
            self.active_language = "en".to_string();
        }
        let mut seen = Vec::new();
        for lang in self.loaded_languages.drain(..) {
            let lang = lang.trim().to_ascii_lowercase();
            if !lang.is_empty() && !seen.contains(&lang) {
                seen.push(lang);
            }
        }
        if !seen.contains(&self.active_language) {
            seen.push(self.active_language.clone());
        }
        self.loaded_languages = seen;
    }

    pub fn add_loaded(&mut self, lang: &str) {
        let lang = lang.trim().to_ascii_lowercase();
        if !lang.is_empty() && !self.loaded_languages.contains(&lang) {
            self.loaded_languages.push(lang);
        }
    }

    pub fn remove_loaded(&mut self, lang: &str) {
        let lang = lang.trim().to_ascii_lowercase();
        self.loaded_languages.retain(|l| l != &lang);
    }

    pub fn set_active(&mut self, lang: &str) {
        let lang = lang.trim().to_ascii_lowercase();
        if !lang.is_empty() {
            self.active_language = lang;
            self.add_loaded(&self.active_language.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_state_is_english() {
        let state = SttState::default();
        assert_eq!(state.active_language, "en");
        assert_eq!(state.loaded_languages, vec!["en"]);
    }

    #[test]
    fn save_and_load_normalizes_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!("voicy-stt-state-test-{}", std::process::id()));
        let path = dir.join("stt_state.json");
        let _ = fs::remove_dir_all(&dir);
        let state = SttState {
            active_language: " EN ".to_string(),
            loaded_languages: vec!["EN".to_string(), "ja".to_string(), "en".to_string()],
        };
        state.save_to(&path).unwrap();
        let loaded = SttState::load_from(&path).unwrap();
        assert_eq!(loaded.active_language, "en");
        assert_eq!(loaded.loaded_languages, vec!["en", "ja"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removes_active_from_loaded_keeps_active() {
        let mut state = SttState::default();
        state.add_loaded("ru");
        state.remove_loaded("ru");
        assert_eq!(state.loaded_languages, vec!["en"]);
        state.set_active("ja");
        assert_eq!(state.active_language, "ja");
        assert_eq!(state.loaded_languages, vec!["en", "ja"]);
    }
}
