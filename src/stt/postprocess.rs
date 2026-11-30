// INFO:
// -----------------------------------------------------------------------------
// Name: postprocess.rs
// Version: 1.0.0 (vulnerable, unoptimized, untested)
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: rithikrathan/voicy.git
// Project: voicy
// Created: 2026-11-28
// Description: Transcription post-processor, command macros, and rule router
// -----------------------------------------------------------------------------

use crate::utils::prompts::{self, VOICY_SUFFIX};
use lazy_static::lazy_static;
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

pub const RULES_CONFIG_FILENAME: &str = "rules.toml";
pub const RELATIVE_RULES_PATH: &str = ".config/voicy/rules.toml";

#[derive(Debug, Deserialize, Clone, Default)]
pub struct RulesConfig {
    #[serde(default)]
    pub exact: Vec<Rule>,
    #[serde(default)]
    pub starts_with: Vec<Rule>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Rule {
    pub pattern: String,
    pub replace: String,
}

struct CachedRules {
    last_modified: Option<SystemTime>,
    config: Option<RulesConfig>,
}

lazy_static! {
    static ref RULES_CACHE: Mutex<CachedRules> = Mutex::new(CachedRules {
        last_modified: None,
        config: None,
    });
}

fn config_path() -> PathBuf {
    #[cfg(test)]
    {
        return PathBuf::from("/nonexistent/path/for/voicy/rules.toml");
    }
    #[allow(unreachable_code)]
    if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(RELATIVE_RULES_PATH)
    } else {
        PathBuf::from(RELATIVE_RULES_PATH)
    }
}

// TODO: lean how this works
pub fn load_rules() -> Option<RulesConfig> {
    let path = config_path();
    let Ok(metadata) = fs::metadata(&path) else {
        return None;
    };
    let Ok(mtime) = metadata.modified() else {
        return None;
    };

    let mut cache = RULES_CACHE.lock().ok()?;

    if cache.last_modified == Some(mtime) {
        return cache.config.clone();
    }

    let content = fs::read_to_string(&path).ok()?;
    let parsed = toml::from_str::<RulesConfig>(&content).ok();

    cache.last_modified = Some(mtime);
    cache.config = parsed.clone();
    parsed
}

pub fn post_process(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // Normalize trailing punctuation for single-word command checks (e.g. "status." -> "status")
    let normalized = trimmed
        .trim_end_matches(['.', '?', '!', ',', ';', ':'])
        .trim()
        .to_ascii_lowercase();

    // =-=-=-=-=-=-=-= [ BUILT IN DEFAULTS ] =-=-=-=-=-=-=-=
    // Single word based post process
    match normalized.as_str() {
        "status" => return format!("/btw {} {}", prompts::PROMPT_STATUS, VOICY_SUFFIX),
        "resend" => return "__VOICY_RESEND__".to_string(),
        "explain" => return format!("/btw {} {}", prompts::PROMPT_EXPLAIN, VOICY_SUFFIX),
        "summary" => return format!("/btw {} {}", prompts::PROMPT_SUMMARY, VOICY_SUFFIX),
        _ => {}
    }

    // prefix based post process
    if let Some(rest) = strip_prefix(trimmed, "repeat") {
        return prompts::format_repeat_prompt(rest);
    }

    if let Some(rest) = strip_prefix(trimmed, "by the way").or_else(|| strip_prefix(trimmed, "btw"))
    {
        return if rest.is_empty() {
            "/btw".to_string()
        } else {
            format!("/btw {}", rest)
        };
    }

    if let Some(rest) = strip_prefix(trimmed, "log") {
        return prompts::format_log_command_prompt(rest);
    }

    // =-=-=-=-=-=-=-= [ USER DEFINED RULES FOR POST PROCESS ] =-=-=-=-=-=-=-=
    //  from ~/.config/voicy/rules.toml if present,
    if let Some(rules) = load_rules() {
        for rule in &rules.exact {
            if normalized == rule.pattern.to_ascii_lowercase() {
                return rule.replace.replace("${VOICY_SUFFIX}", VOICY_SUFFIX);
            }
        }

        for rule in &rules.starts_with {
            let pat = rule.pattern.to_ascii_lowercase();
            if let Some(rest) = strip_prefix(trimmed, &pat) {
                let mut out = rule.replace.replace("${VOICY_SUFFIX}", VOICY_SUFFIX);
                out = out.replace("${rest}", rest);
                return out;
            }
        }
    }
    trimmed.to_string()
}

fn strip_prefix<'input>(text: &'input str, prefix: &str) -> Option<&'input str> {
    let lower = text.to_ascii_lowercase();
    if !lower.starts_with(prefix) {
        return None;
    }
    let rest = &text[prefix.len()..];
    if let Some(c) = rest.chars().next() {
        if c.is_alphanumeric() || c == '_' {
            return None;
        }
    }
    Some(rest.trim_start_matches(|c: char| c == ',' || c == ':' || c == ';' || c.is_whitespace()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exact_matches() {
        assert_eq!(
            post_process("status"),
            format!("/btw whats the status? {}", VOICY_SUFFIX)
        );
        assert_eq!(
            post_process("Status."),
            format!("/btw whats the status? {}", VOICY_SUFFIX)
        );
        assert_eq!(
            post_process("EXPLAIN?"),
            format!(
                "/btw explain what we just did and the current state. {}",
                VOICY_SUFFIX
            )
        );
        assert_eq!(
            post_process("Summary!"),
            format!(
                "/btw provide a concise summary of recent workspace changes. {}",
                VOICY_SUFFIX
            )
        );
    }

    #[test]
    fn test_resend_and_repeat() {
        assert_eq!(post_process("resend"), "__VOICY_RESEND__");
        assert_eq!(post_process("Resend."), "__VOICY_RESEND__");
        assert_eq!(
            post_process("repeat"),
            format!("/btw repeat what you said earlier. {}", VOICY_SUFFIX)
        );
        assert_eq!(
            post_process("repeat with more details"),
            format!(
                "/btw repeat what you said earlier but also consider with more details. {}",
                VOICY_SUFFIX
            )
        );
    }

    #[test]
    fn test_prefix_matches() {
        assert_eq!(
            post_process("by the way what are you doing?"),
            "/btw what are you doing?"
        );
        assert_eq!(post_process("BTW, check this out"), "/btw check this out");
        assert_eq!(post_process("By the way: check"), "/btw check");
        assert_eq!(post_process("btw"), format!("/btw"));
    }

    #[test]
    fn test_unmatched_text() {
        assert_eq!(post_process("hello world"), "hello world");
        assert_eq!(post_process("  hello  "), "hello");
    }

    #[test]
    fn test_log_prefix() {
        let now = post_process("log now fixed the bug");
        assert!(now.starts_with("/btw "));
        assert!(now.contains("`log` command"));
        assert!(now.contains("User said: now fixed the bug"));
        assert!(now.contains(VOICY_SUFFIX));
    }
}
