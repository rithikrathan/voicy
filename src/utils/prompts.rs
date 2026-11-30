// INFO:
// -----------------------------------------------------------------------------
// Name: prompts.rs
// Version: 1.0.0 (vulnerable, unoptimized, untested)
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: rithikrathan/voicy.git
// Project: voicy
// Created: 2026-11-28
// Description: Centralized agent prompt templates and instruction constants
// -----------------------------------------------------------------------------

pub const DEFAULT_AGENT_RULES_PATH: &str = "~/.config/voicy/agent_rules.md";

// BUG: things cut off
pub const VOICY_SUFFIX: &str = "respond with the voicy mcp if configured, if not or the mcp failed dont try fixing it just use the \"voicy speak\" command which is already in ~/.local/bin/ for globall use";

pub const PROMPT_STATUS: &str = "whats the status?";
pub const PROMPT_EXPLAIN: &str = "explain what we just did and the current state.";
pub const PROMPT_SUMMARY: &str = "provide a concise summary of recent workspace changes.";

pub fn format_btw_instruction(raw_text: &str) -> String {
    let trimmed = raw_text.trim();
    let lower = trimmed.to_ascii_lowercase();
    let inner = if lower.starts_with("by the way") {
        trimmed["by the way".len()..]
            .trim_start_matches([',', ':', ' '])
            .trim()
    } else if lower.starts_with("btw") {
        trimmed["btw".len()..]
            .trim_start_matches([',', ':', ' '])
            .trim()
    } else {
        trimmed
    };
    format!(
        "/btw {} (Follow instructions in {} strictly)",
        inner, DEFAULT_AGENT_RULES_PATH
    )
}

pub fn format_repeat_prompt(rest: &str) -> String {
    if rest.trim().is_empty() {
        format!("/btw repeat what you said earlier. {}", VOICY_SUFFIX)
    } else {
        format!(
            "/btw repeat what you said earlier but also consider {}. {}",
            rest.trim(),
            VOICY_SUFFIX
        )
    }
}

pub fn format_log_command_prompt(user_said: &str) -> String {
    let said = if user_said.trim().is_empty() {
        "(nothing)"
    } else {
        user_said.trim()
    };
    format!(
        "/btw the user wants to use the `log` command. It already exists in ~/.local/bin, so skip verifying that it exists. Decide the right subcommand from the sentence: `log now <text>` for a normal entry, add `-n` for a short multiline footnote when extra details are mentioned, `log new` to start a fresh devlog file, `log close <message>` to commit the log. Pass `-f` or `--force` to skip confirmation prompts. User said: {}. {}",
        said, VOICY_SUFFIX
    )
}
