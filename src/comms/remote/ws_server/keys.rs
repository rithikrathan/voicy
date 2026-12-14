use std::path::PathBuf;
use std::process::Command;

pub(super) fn normalize_key_for_tmux(raw: &str) -> &str {
    match raw.trim().to_lowercase().as_str() {
        "enter" | "return" => "Enter",
        "backspace" | "bspace" => "BSpace",
        "tab" => "Tab",
        "escape" | "esc" => "Escape",
        "arrowup" | "up" => "Up",
        "arrowdown" | "down" => "Down",
        "arrowleft" | "left" => "Left",
        "arrowright" | "right" => "Right",
        "ctrl+c" | "c-c" => "C-c",
        "ctrl+d" | "c-d" => "C-d",
        "ctrl+z" | "c-z" => "C-z",
        "ctrl+l" | "c-l" => "C-l",
        "alt+m" | "m-m" => "M-m",
        _ => raw,
    }
}

fn desktop_display_env(cmd: &mut Command) {
    let wayland_display = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|d| !d.is_empty())
        .or_else(|| {
            std::env::var("XDG_RUNTIME_DIR").ok().and_then(|runtime_dir| {
                ["wayland-1", "wayland-0"]
                    .iter()
                    .find(|name| PathBuf::from(&runtime_dir).join(name).exists())
                    .map(|name| (*name).to_string())
            })
        });

    if let Some(disp) = wayland_display {
        cmd.env("WAYLAND_DISPLAY", disp);
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    }
    if let Ok(x11_display) = std::env::var("DISPLAY") {
        cmd.env("DISPLAY", x11_display);
    }
}

/// Splits a normalized key into (wtype modifiers, key name for wtype).
fn split_key_for_desktop(key: &str) -> (Vec<&'static str>, String) {
    match key {
        "C-c" => (vec!["ctrl"], "c".to_string()),
        "C-d" => (vec!["ctrl"], "d".to_string()),
        "C-z" => (vec!["ctrl"], "z".to_string()),
        "C-l" => (vec!["ctrl"], "l".to_string()),
        "M-m" => (vec!["alt"], "m".to_string()),
        "Enter" => (vec![], "Return".to_string()),
        "BSpace" => (vec![], "BackSpace".to_string()),
        other => (vec![], other.to_string()),
    }
}

/// Maps a normalized key to raw Linux evdev press/release pairs for `ydotool key`.
fn split_key_for_ydotool(key: &str) -> Option<&'static [&'static str]> {
    match key {
        "Enter" => Some(&["28:1", "28:0"]),
        "Escape" => Some(&["1:1", "1:0"]),
        "Tab" => Some(&["15:1", "15:0"]),
        "BSpace" => Some(&["14:1", "14:0"]),
        "Up" => Some(&["103:1", "103:0"]),
        "Down" => Some(&["108:1", "108:0"]),
        "Left" => Some(&["105:1", "105:0"]),
        "Right" => Some(&["106:1", "106:0"]),
        "C-c" => Some(&["29:1", "46:1", "46:0", "29:0"]),
        "C-d" => Some(&["29:1", "32:1", "32:0", "29:0"]),
        "C-z" => Some(&["29:1", "44:1", "44:0", "29:0"]),
        "C-l" => Some(&["29:1", "38:1", "38:0", "29:0"]),
        "M-m" => Some(&["56:1", "50:1", "50:0", "56:0"]),
        _ => None,
    }
}

pub(super) fn send_desktop_key(key: &str) -> Result<(), String> {
    let (mods, name) = split_key_for_desktop(key);

    // 1. Try wtype (Wayland wlroots compositor default: Hyprland, Sway, River)
    let mut wtype_cmd = Command::new("wtype");
    desktop_display_env(&mut wtype_cmd);
    for modifier in &mods {
        wtype_cmd.arg("-M").arg(modifier);
    }
    wtype_cmd.arg("-k").arg(&name);
    if let Ok(status) = wtype_cmd.status() {
        if status.success() {
            return Ok(());
        }
    }

    // 2. Fall back to ydotool (evdev/uinput; works without a compositor protocol)
    if let Some(seq) = split_key_for_ydotool(key) {
        let mut ydo_cmd = Command::new("ydotool");
        desktop_display_env(&mut ydo_cmd);
        ydo_cmd.arg("key").args(seq);
        if let Ok(status) = ydo_cmd.status() {
            if status.success() {
                return Ok(());
            }
        }
    }

    // 3. Fallback to xdotool (X11 environments)
    let combo = if mods.is_empty() {
        name.clone()
    } else {
        format!("{}+{}", mods.join("+"), name)
    };
    let mut xdo_cmd = Command::new("xdotool");
    desktop_display_env(&mut xdo_cmd);
    xdo_cmd.arg("key").arg(&combo);
    match xdo_cmd.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!(
            "Failed to simulate key '{}': xdotool exited with code {:?}",
            key,
            status.code()
        )),
        Err(e) => Err(format!(
            "Failed to simulate key '{}': neither wtype nor xdotool is available ({})",
            key, e
        )),
    }
}
