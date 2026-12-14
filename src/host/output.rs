// INFO:
// -----------------------------------------------------------------------------
// Name: output.rs
// Version: 1.0.0
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-12-10
// Description: Text delivery, clipboard copy, and keystroke injection helpers
//              for Wayland, X11, tmux, and RAIN targets.
// -----------------------------------------------------------------------------

// WARN: risky!! and vulnerable:
// Prone to Prompt Injection and command Injection

use super::tmux;
use crate::stt::postprocess;
use crate::utils::prompts;
use lazy_static::lazy_static;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

lazy_static! {
    static ref LAST_DELIVERED: Mutex<Option<String>> = Mutex::new(None);
}

/// Needed for repeat/inspection commands or avoiding duplicate deliveries.
pub fn get_last_delivered() -> Option<String> {
    LAST_DELIVERED.lock().ok().and_then(|guard| guard.clone())
}

/// Needed so later actions can reference or replay the last output.
pub fn set_last_delivered(text: &str) {
    if let Ok(mut guard) = LAST_DELIVERED.lock() {
        *guard = Some(text.to_string());
    }
}

/// Resolves the active Wayland display socket name from env or XDG_RUNTIME_DIR.
/// Needed because background daemons may lack WAYLAND_DISPLAY in their environment.
fn get_wayland_display() -> Option<String> {
    if let Ok(disp) = std::env::var("WAYLAND_DISPLAY") {
        if !disp.is_empty() {
            return Some(disp);
        }
    }

    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        for name in &["wayland-1", "wayland-0"] {
            if PathBuf::from(&runtime_dir).join(name).exists() {
                return Some((*name).to_string());
            }
        }
    }

    None
}

/// Propagates Wayland/X11 display environment variables to a spawned command.
/// Needed so clipboard and typing tools (`wl-copy`, `wtype`, `xdotool`) can connect to the compositor.
fn apply_display_env(cmd: &mut Command) {
    if let Some(disp) = get_wayland_display() {
        cmd.env("WAYLAND_DISPLAY", disp);
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        cmd.env("XDG_RUNTIME_DIR", runtime_dir);
    }
    if let Ok(x11_disp) = std::env::var("DISPLAY") {
        cmd.env("DISPLAY", x11_disp);
    }
}

/// Copies text to the system clipboard using `wl-copy` (Wayland) or `xclip` (X11).
/// Needed so users can paste transcribed text even if direct typing or tmux delivery is unavailable.
pub fn copy_to_clipboard(text: &str) {
    // 1. Try wl-copy (Wayland default)
    let mut wl_cmd = Command::new("wl-copy");
    apply_display_env(&mut wl_cmd);
    wl_cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    if let Ok(mut child) = wl_cmd.spawn() {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        if let Ok(status) = child.wait() {
            if status.success() {
                return;
            }
        }
    }

    // 2. Fallback to xclip (X11 / universal clipboard)
    let mut xclip_cmd = Command::new("xclip");
    apply_display_env(&mut xclip_cmd);
    xclip_cmd
        .args(["-selection", "clipboard"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    if let Ok(mut child) = xclip_cmd.spawn() {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

/// Formats a `/btw` agent instruction prompt from raw transcribed text.
pub fn format_btw_instruction(raw_text: &str) -> String {
    prompts::format_btw_instruction(raw_text)
}

/// Sends an Enter keystroke to the tmux target (if active) or the focused window.
pub fn press_enter_key(is_dictate: bool, target: Option<&str>) {
    if !is_dictate
        && target
            .filter(|t| *t != "none" && !t.is_empty())
            .is_some_and(|t| tmux::push_text(t, "", true).is_ok())
    {
        return;
    }

    // Fallback to typing enter on active window
    type_text("", true);
}

/// Types text into the active window using `wtype`, `ydotool`, or `xdotool`.
pub fn type_text(text: &str, press_enter: bool) {
    // 1. Try wtype (Wayland wlroots compositor default: Hyprland, Sway, River)
    let mut wtype_cmd = Command::new("wtype");
    apply_display_env(&mut wtype_cmd);
    wtype_cmd.arg("-d").arg("10").arg(text);

    if let Ok(status) = wtype_cmd.status() {
        if status.success() {
            if press_enter {
                let mut ret_cmd = Command::new("wtype");
                apply_display_env(&mut ret_cmd);
                let _ = ret_cmd.arg("-k").arg("Return").status();
            }
            return;
        }
    }

    // 2. Fallback to ydotool (Universal Linux / uinput: works on GNOME Wayland, KDE, Sway, Hyprland)
    let mut ydo_cmd = Command::new("ydotool");
    apply_display_env(&mut ydo_cmd);
    ydo_cmd.arg("type").arg(text);

    if let Ok(status) = ydo_cmd.status() {
        if status.success() {
            if press_enter {
                let mut enter_cmd = Command::new("ydotool");
                apply_display_env(&mut enter_cmd);
                let _ = enter_cmd.arg("key").arg("28:1").arg("28:0").status();
            }
            return;
        }
    }

    // 3. Fallback to xdotool (X11 environments)
    let mut xdo_cmd = Command::new("xdotool");
    apply_display_env(&mut xdo_cmd);
    xdo_cmd.args(["type", "--clearmodifiers", text]);
    if let Ok(status) = xdo_cmd.status() {
        if status.success() && press_enter {
            let mut enter_cmd = Command::new("xdotool");
            apply_display_env(&mut enter_cmd);
            let _ = enter_cmd.args(["key", "Return"]).status();
        }
    }
}

// =-=-=-=-=-=-=-= [ DATASET COLLECTION ] =-=-=-=-=-=-=-=
pub fn save_audio_sample_with_metadata(
    samples: &[f32],
    sample_rate: u32,
    transcript: &str,
    audio_dir: &Path,
    embed_metadata: bool,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(audio_dir)?;

    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let filename = format!("voicy_sample_{}.wav", timestamp);
    let filepath = audio_dir.join(filename);

    // Convert f32 samples (-1.0 to 1.0) to 16-bit signed PCM
    let mut pcm_bytes = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let val = (clamped * 32767.0) as i16;
        pcm_bytes.extend_from_slice(&val.to_le_bytes());
    }

    // Prepare RIFF INFO chunk if metadata embedding is enabled
    let mut info_chunk = Vec::new();
    if embed_metadata && !transcript.trim().is_empty() {
        let text_bytes = transcript.trim().as_bytes();
        let mut inam_sub = Vec::new();
        inam_sub.extend_from_slice(b"INAM"); // Title / Transcript
        let len = (text_bytes.len() + 1) as u32; // Include null terminator
        inam_sub.extend_from_slice(&len.to_le_bytes());
        inam_sub.extend_from_slice(text_bytes);
        inam_sub.push(0); // Null byte
        if inam_sub.len() % 2 != 0 {
            inam_sub.push(0); // Word padding
        }

        let mut list_body = Vec::new();
        list_body.extend_from_slice(b"INFO");
        list_body.extend_from_slice(&inam_sub);

        info_chunk.extend_from_slice(b"LIST");
        info_chunk.extend_from_slice(&(list_body.len() as u32).to_le_bytes());
        info_chunk.extend_from_slice(&list_body);
    }

    let channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let byte_rate = sample_rate * channels as u32 * (bits_per_sample as u32 / 8);
    let block_align = channels * (bits_per_sample / 8);
    let data_len = pcm_bytes.len() as u32;

    // RIFF header
    // 4 (WAVE) + 24 (fmt chunk) + 8 + data_len + info_chunk.len()
    let riff_size = 4 + 24 + 8 + data_len + info_chunk.len() as u32;

    let mut wav_file = std::fs::File::create(&filepath)?;
    wav_file.write_all(b"RIFF")?;
    wav_file.write_all(&riff_size.to_le_bytes())?;
    wav_file.write_all(b"WAVE")?;

    // 'fmt ' subchunk
    wav_file.write_all(b"fmt ")?;
    wav_file.write_all(&16u32.to_le_bytes())?; // Subchunk1Size for PCM
    wav_file.write_all(&1u16.to_le_bytes())?; // AudioFormat 1 = PCM
    wav_file.write_all(&channels.to_le_bytes())?;
    wav_file.write_all(&sample_rate.to_le_bytes())?;
    wav_file.write_all(&byte_rate.to_le_bytes())?;
    wav_file.write_all(&block_align.to_le_bytes())?;
    wav_file.write_all(&bits_per_sample.to_le_bytes())?;

    // 'data' subchunk
    wav_file.write_all(b"data")?;
    wav_file.write_all(&data_len.to_le_bytes())?;
    wav_file.write_all(&pcm_bytes)?;

    // Embedded RIFF INFO metadata subchunk
    if !info_chunk.is_empty() {
        wav_file.write_all(&info_chunk)?;
    }

    wav_file.flush()?;
    crate::log_info!(
        "[voicy] [dataset] Saved audio sample ({}s) with embedded transcript to {}",
        samples.len() as f32 / sample_rate as f32,
        filepath.display()
    );

    Ok(filepath)
}

pub fn append_to_dataset_log(text: &str, log_file: Option<&Path>) {
    let path = match log_file {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => return, // Logging disabled if None or empty path
    };

    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.is_empty() {
        return;
    }

    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{}", single_line);
    }
}

/// Unified multi-channel delivery router
fn format_delivered_text(text: &str, is_btw: bool, is_first: bool) -> String {
    if is_btw {
        format_btw_instruction(text)
    } else if is_first {
        postprocess::post_process(text)
    } else {
        text.to_string()
    }
}

pub fn deliver_text(
    text: &str,
    is_dictate: bool,
    target: Option<&str>,
    log_file: Option<&Path>,
    is_first: bool,
    press_enter: bool,
) {
    deliver_text_with_mode(
        text,
        is_dictate,
        false,
        is_first,
        target,
        log_file,
        press_enter,
    );
}

pub fn deliver_text_with_mode(
    text: &str,
    is_dictate: bool,
    is_btw: bool,
    is_first: bool,
    target: Option<&str>,
    log_file: Option<&Path>,
    press_enter: bool,
) {
    if text.trim().is_empty() {
        return;
    }

    append_to_dataset_log(text, log_file);

    // Channel 1: Dictation Mode (Active GUI Window typing)
    if is_dictate {
        crate::log_info!("[voicy] [output] Delivering via desktop dictation (wtype/ydotool)...");
        let delivered_text = format_delivered_text(text, is_btw, is_first);
        type_text(&delivered_text, press_enter);
        return;
    }

    // Channel 2: Targeted Mode (Tmux PTY injection with dictation fallback)
    if let Some(t) = target {
        if t != "none" && !t.is_empty() {
            crate::log_info!("[voicy] [output] Delivering to tmux target '{}'...", t);
            let processed_text = format_delivered_text(text, is_btw, is_first);

            // Check for resend command
            let text_to_send = if processed_text.trim() == "__VOICY_RESEND__" {
                if let Some(prev) = get_last_delivered() {
                    crate::log_info!("[voicy] [output] Resending last delivered message...");
                    prev
                } else {
                    crate::log_info!("[voicy] [output] Resend requested but no previous message recorded.");
                    return;
                }
            } else {
                set_last_delivered(&processed_text);
                processed_text
            };

            match tmux::push_text(t, &text_to_send, press_enter) {
                Ok(_) => {
                    return;
                }
                Err(e) => {
                    crate::log_warn!(
                        "[voicy] [output] Tmux target '{}' failed ({}), falling back to desktop dictation.",
                        t, e
                    );
                }
            }
        }
    }

    // Target is None or Tmux failed -> Clean Fallback to Desktop Dictation
    crate::log_info!("[voicy] [output] No active target set; falling back to desktop dictation...");
    let delivered_text = if is_btw {
        format_btw_instruction(text)
    } else {
        text.to_string()
    };
    type_text(&delivered_text, press_enter);
}
