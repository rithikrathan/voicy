// WARN: risky!! and vulnerable:
// Prone to Prompt Injection and command Injection

use super::tmux;
use crate::mode::RecordingMode;
use crate::stt::postprocess;
use crate::utils::mutex::MutexExt;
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
    LAST_DELIVERED.lock_recover().clone()
}

/// Needed so later actions can reference or replay the last output.
pub fn set_last_delivered(text: &str) {
    *LAST_DELIVERED.lock_recover() = Some(text.to_string());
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
pub fn press_enter_key(mode: RecordingMode, target: Option<&str>) {
    if !mode.is_dictate()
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
    let mut filepath = audio_dir.join(format!("voicy_sample_{}.wav", timestamp));
    if filepath.exists() {
        let mut suffix = 1u32;
        loop {
            let candidate = audio_dir.join(format!("voicy_sample_{}_{}.wav", timestamp, suffix));
            if !candidate.exists() {
                filepath = candidate;
                break;
            }
            suffix += 1;
        }
    }

    // Convert f32 samples (-1.0 to 1.0) to 16-bit signed PCM
    let mut pcm_bytes = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let val = (clamped * 32767.0) as i16;
        pcm_bytes.extend_from_slice(&val.to_le_bytes());
    }

    let tags = super::wav_meta::WavInfoTags {
        inam: if embed_metadata && !transcript.trim().is_empty() {
            Some(transcript.trim().to_string())
        } else {
            None
        },
        ..Default::default()
    };

    super::wav_meta::write_pcm16_wav(&filepath, sample_rate, &pcm_bytes, &tags)?;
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
fn format_delivered_text(
    text: &str,
    mode: RecordingMode,
    is_first: bool,
    skip_postprocess: bool,
) -> String {
    if mode.is_btw() {
        format_btw_instruction(text)
    } else if is_first && !skip_postprocess {
        postprocess::post_process(text)
    } else {
        text.to_string()
    }
}

/// Structured parameters for a single text delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryRequest<'a> {
    pub text: &'a str,
    pub mode: RecordingMode,
    pub target: Option<&'a str>,
    pub log_file: Option<&'a Path>,
    pub is_first: bool,
    pub press_enter: bool,
    pub skip_postprocess: bool,
}

impl<'a> DeliveryRequest<'a> {
    pub fn new(text: &'a str, mode: RecordingMode) -> Self {
        Self {
            text,
            mode,
            target: None,
            log_file: None,
            is_first: true,
            press_enter: false,
            skip_postprocess: false,
        }
    }

    pub fn target(mut self, target: Option<&'a str>) -> Self {
        self.target = target;
        self
    }

    pub fn log_file(mut self, log_file: Option<&'a Path>) -> Self {
        self.log_file = log_file;
        self
    }

    pub fn is_first(mut self, is_first: bool) -> Self {
        self.is_first = is_first;
        self
    }

    pub fn press_enter(mut self, press_enter: bool) -> Self {
        self.press_enter = press_enter;
        self
    }

    pub fn skip_postprocess(mut self, skip_postprocess: bool) -> Self {
        self.skip_postprocess = skip_postprocess;
        self
    }
}

/// Choose the text to deliver and whether built-in post-processing should be skipped.
///
/// When an external postprocess adapter produced output, we deliver that output
/// and skip built-in post-processing so it is not applied twice.
pub fn resolve_postprocessed_delivery<'a>(
    raw: &'a str,
    postprocessed: Option<&'a str>,
) -> (&'a str, bool) {
    match postprocessed {
        Some(processed) => (processed, true),
        None => (raw, false),
    }
}

pub fn deliver(req: DeliveryRequest<'_>) {
    if req.text.trim().is_empty() {
        return;
    }

    append_to_dataset_log(req.text, req.log_file);

    // Channel 1: Dictation Mode (Active GUI Window typing)
    if req.mode.is_dictate() {
        crate::log_info!("[voicy] [output] Delivering via desktop dictation (wtype/ydotool)...");
        let delivered_text =
            format_delivered_text(req.text, req.mode, req.is_first, req.skip_postprocess);
        type_text(&delivered_text, req.press_enter);
        return;
    }

    // Channel 2: Targeted Mode (Tmux PTY injection with dictation fallback)
    if let Some(t) = req.target {
        if t != "none" && !t.is_empty() {
            crate::log_info!("[voicy] [output] Delivering to tmux target '{}'...", t);
            let processed_text =
                format_delivered_text(req.text, req.mode, req.is_first, req.skip_postprocess);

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

            match tmux::push_text(t, &text_to_send, req.press_enter) {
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
    let delivered_text = if req.mode.is_btw() {
        format_btw_instruction(req.text)
    } else {
        req.text.to_string()
    };
    type_text(&delivered_text, req.press_enter);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_request_defaults_and_builders() {
        let log = Path::new("/tmp/voicy-test.log");
        let req = DeliveryRequest::new("hello", RecordingMode::Dictate)
            .target(Some("0:1.0"))
            .log_file(Some(log))
            .is_first(false)
            .press_enter(true)
            .skip_postprocess(true);

        assert_eq!(req.text, "hello");
        assert_eq!(req.mode, RecordingMode::Dictate);
        assert_eq!(req.target, Some("0:1.0"));
        assert_eq!(req.log_file, Some(log));
        assert!(!req.is_first);
        assert!(req.press_enter);
        assert!(req.skip_postprocess);

        let default_req = DeliveryRequest::new("hi", RecordingMode::Targeted);
        assert_eq!(default_req.target, None);
        assert_eq!(default_req.log_file, None);
        assert!(default_req.is_first);
        assert!(!default_req.press_enter);
        assert!(!default_req.skip_postprocess);
    }

    #[test]
    fn resolve_postprocessed_delivery_skips_builtin_only_when_present() {
        assert_eq!(
            resolve_postprocessed_delivery("raw text", Some("processed text")),
            ("processed text", true)
        );
        assert_eq!(
            resolve_postprocessed_delivery("raw text", None),
            ("raw text", false)
        );
    }

    #[test]
    fn format_delivered_text_respects_mode_and_skip_flag() {
        assert_eq!(
            format_delivered_text("hello", RecordingMode::Targeted, true, true),
            "hello"
        );
        assert_eq!(
            format_delivered_text("hello", RecordingMode::Targeted, false, false),
            "hello"
        );
        assert_eq!(
            format_delivered_text("check logs", RecordingMode::Btw, true, true),
            format_btw_instruction("check logs")
        );
    }
}
