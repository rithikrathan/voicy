// WARN: risky!! and vulnerable:
// Prone to Prompt Injection and command Injection

// INFO:
// -----------------------------------------------------------------------------
// Name: tmux.rs
// Version: 1.0.0 (vulnerable, unoptimized, untested)
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-11-25
// Description: tmux handler for voicy, vociy uses this to send texts to agents
//   running the tmux sessions
// -----------------------------------------------------------------------------

// #![allow(dead_code)]

use std::process::Command;

/// Checks if tmux server is running and accessible
pub fn is_tmux_running() -> bool {
    Command::new("tmux")
        .arg("ls")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Detects the current pane ID from the calling process environment ($TMUX_PANE)
pub fn get_env_tmux_pane() -> Option<String> {
    if let Ok(pane) = std::env::var("TMUX_PANE") {
        let trimmed = pane.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Detects the active pane across attached clients
pub fn get_active_pane() -> Option<String> {
    // Queries all panes across sessions formatted with client activity and pane ID
    let output = Command::new("tmux")
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{?session_attached,1,0} #{client_activity} #{pane_id}",
        ])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    // Find the attached pane with the highest activity timestamp
    let mut best_pane: Option<(u64, String)> = None;

    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3 {
            let is_attached = parts[0] == "1";
            let activity = parts[1].parse::<u64>().unwrap_or(0);
            let pane_id = parts[2].to_string();

            if is_attached {
                if let Some((best_act, _)) = best_pane {
                    if activity > best_act {
                        best_pane = Some((activity, pane_id));
                    }
                } else {
                    best_pane = Some((activity, pane_id));
                }
            }
        }
    }

    best_pane.map(|(_, pane_id)| pane_id)
}

/// Resolves a target expression (like "session:window", "window.pane", or "%pane_id") into its unique %pane_id
pub fn resolve_pane_id(target: &str) -> Option<String> {
    let output = Command::new("tmux")
        .args(["display-message", "-t", target, "-p", "#{pane_id}"])
        .output()
        .ok()?;
    if output.status.success() {
        let pane_id = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !pane_id.is_empty() {
            return Some(pane_id);
        }
    }
    None
}

/// Verifies whether a specific pane or session target currently exists
pub fn is_pane_alive(target: &str) -> bool {
    Command::new("tmux")
        .args(["has-session", "-t", target])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
        || Command::new("tmux")
            .args(["display-message", "-t", target, "-p", "#{pane_id}"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
}

/// Injects literal text and optionally Enter into the target tmux pane
pub fn push_text(target: &str, text: &str, press_enter: bool) -> Result<(), String> {
    if !text.is_empty() {
        // 1. Send literal characters without tmux key name lookup (-l)
        let status = Command::new("tmux")
            .args(["send-keys", "-t", target, "-l", "--", text])
            .status()
            .map_err(|e| format!("Failed to invoke tmux send-keys: {}", e))?;

        if !status.success() {
            return Err(format!(
                "tmux send-keys returned exit code {:?}",
                status.code()
            ));
        }
    }

    // 2. Send Enter key if requested
    if press_enter {
        let enter_status = Command::new("tmux")
            .args(["send-keys", "-t", target, "Enter"])
            .status()
            .map_err(|e| format!("Failed to send Enter key: {}", e))?;

        if !enter_status.success() {
            return Err("tmux send-keys Enter failed".to_string());
        }
    }

    Ok(())
}

/// Sends a special key name (e.g. Enter, Backspace, Arrow keys, C-c) to the tmux pane
pub fn send_key(target: &str, key: &str) -> Result<(), String> {
    let tmux_key = match key {
        "Enter" => "Enter",
        "Backspace" => "BSpace",
        "Tab" => "Tab",
        "Escape" => "Escape",
        "ArrowUp" | "Up" => "Up",
        "ArrowDown" | "Down" => "Down",
        "ArrowLeft" | "Left" => "Left",
        "ArrowRight" | "Right" => "Right",
        "C-c" | "ctrl+c" => "C-c",
        "C-d" | "ctrl+d" => "C-d",
        "C-z" | "ctrl+z" => "C-z",
        other => other,
    };

    let status = Command::new("tmux")
        .args(["send-keys", "-t", target, tmux_key])
        .status()
        .map_err(|e| format!("Failed to send key '{}': {}", key, e))?;

    if !status.success() {
        return Err(format!(
            "tmux send-keys key failed with exit code {:?}",
            status.code()
        ));
    }
    Ok(())
}
