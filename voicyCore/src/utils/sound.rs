//! UI sound effect loading and playback utilities.

use crate::utils::audio_out::ValidatedOutputStream;
use lazy_static::lazy_static;
use rodio::{Decoder, Sink};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

const IDLE_STREAM_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const SOUND_POLL_INTERVAL: Duration = Duration::from_millis(200);

fn get_sound_path(filename: &str) -> PathBuf {
    crate::paths::get_ui_sound_path(filename)
}

fn load_sound_bytes(filename: &str) -> Option<Vec<u8>> {
    let path = get_sound_path(filename);
    std::fs::read(&path).ok()
}

#[derive(Debug, Clone, Copy)]
pub enum SoundCue {
    Start,
    Delivered,
    TtsStart,
    Rejected,
}

struct SoundPlayer {
    sender: SyncSender<SoundCue>,
}

lazy_static! {
    static ref PLAYER: Option<SoundPlayer> = init_player();
}

impl SoundCue {
    fn filename(self) -> &'static str {
        match self {
            SoundCue::Start => "agentPop.mp3",
            SoundCue::Delivered => "delivered.mp3",
            SoundCue::TtsStart => "tts_start.wav",
            SoundCue::Rejected => "timeout.mp3",
        }
    }
}

fn play_fallback(cue: SoundCue) {
    let path = get_sound_path(cue.filename());
    if path.exists() {
        let _ = std::process::Command::new("pw-play")
            .arg("--media-role=Notification")
            .arg(&path)
            .status()
            .or_else(|_| {
                std::process::Command::new("paplay")
                    .arg("--property=media.role=notification")
                    .arg(&path)
                    .status()
            });
    }
}

fn init_player() -> Option<SoundPlayer> {
    let (tx, rx) = sync_channel::<SoundCue>(16);

    thread::Builder::new()
        .name("sound-player".to_string())
        .spawn(move || {
            let mut output: Option<ValidatedOutputStream> = None;
            let mut active_sinks: Vec<Sink> = Vec::new();
            let mut last_cue_at: Option<Instant> = None;

            loop {
                let cue = match rx.recv_timeout(SOUND_POLL_INTERVAL) {
                    Ok(cue) => cue,
                    Err(RecvTimeoutError::Timeout) => {
                        active_sinks.retain(|sink| !sink.empty());
                        let should_close = output.as_ref().is_some_and(|stream| {
                            stream.is_failed()
                                || (active_sinks.is_empty()
                                    && last_cue_at
                                        .is_some_and(|t| t.elapsed() >= IDLE_STREAM_CLOSE_TIMEOUT))
                        });
                        if should_close {
                            active_sinks.clear();
                            output = None;
                            last_cue_at = None;
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                };

                active_sinks.retain(|sink| !sink.empty());
                if output.as_ref().is_some_and(ValidatedOutputStream::is_failed) {
                    active_sinks.clear();
                    output = None;
                }

                let filename = cue.filename();
                if let Some(bytes) = load_sound_bytes(filename) {
                    let cursor = Cursor::new(bytes);
                    match Decoder::new(cursor) {
                        Ok(source) => {
                            if output.is_none() {
                                match ValidatedOutputStream::open_default() {
                                    Ok(stream) => output = Some(stream),
                                    Err(e) => {
                                        crate::log_warn!(
                                            "[voicy] [sound] Notice: Audio output stream init: {}. Using system fallback.",
                                            e
                                        );
                                    }
                                }
                            }
                            if let Some(ref stream) = output {
                                let sink = stream.play_sink();
                                let volume = match cue {
                                    SoundCue::Start => 0.80,
                                    SoundCue::Delivered => 0.26,
                                    SoundCue::TtsStart => 0.60,
                                    SoundCue::Rejected => 0.75,
                                };
                                sink.set_volume(volume);
                                sink.append(source);
                                active_sinks.push(sink);
                                last_cue_at = Some(Instant::now());
                            } else {
                                play_fallback(cue);
                            }
                        }
                        Err(_) => play_fallback(cue),
                    }
                } else {
                    play_fallback(cue);
                }
            }
        })
        .ok()?;

    Some(SoundPlayer { sender: tx })
}

/// Plays a sound cue non-blockingly via persistent in-daemon audio stream
pub fn play_cue(cue: SoundCue) {
    if let Some(player) = PLAYER.as_ref() {
        let _ = player.sender.try_send(cue);
    } else {
        std::thread::spawn(move || {
            play_fallback(cue);
        });
    }
}

/// Plays the start recording sound cue
pub fn play_start_sound() {
    play_cue(SoundCue::Start);
}

/// Plays the delivery confirmation chime
pub fn play_delivered_sound() {
    play_cue(SoundCue::Delivered);
}

/// Plays the TTS start sound cue
pub fn play_tts_start_sound() {
    play_cue(SoundCue::TtsStart);
}

/// Plays the rejected / timeout error chime
pub fn play_rejected_sound() {
    play_cue(SoundCue::Rejected);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sound_paths_exist() {
        for name in &["agentPop.mp3", "timeout.mp3", "delivered.mp3"] {
            let p = get_sound_path(name);
            assert!(p.exists(), "Sound file {} should exist at {:?}", name, p);
        }
    }

    #[test]
    fn test_load_sound_bytes() {
        let bytes = load_sound_bytes("delivered.mp3");
        assert!(
            bytes.is_some(),
            "delivered.mp3 bytes should load successfully"
        );
        let _ = PLAYER.as_ref();
    }
}
