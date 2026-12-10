// INFO:
// -----------------------------------------------------------------------------
// Name: sink.rs
// Version: 1.0.0
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-12-10
// Description: Media playback pause/resume management during voice recording.
// -----------------------------------------------------------------------------

use std::collections::HashSet;
use std::process::Command;
use std::sync::Mutex;

struct MediaPauseState {
    ref_count: usize,
    paused_players: HashSet<String>,
}

lazy_static::lazy_static! {
    static ref MEDIA_STATE: Mutex<MediaPauseState> = Mutex::new(MediaPauseState {
        ref_count: 0,
        paused_players: HashSet::new(),
    });
}

/// Identifies active MPRIS media players that are currently "Playing" and pauses them.
/// Increments an internal reference count so nested callers (e.g. STT + TTS) do not overwrite
/// or prematurely resume paused players.
pub fn pause_media() {
    let should_pause = {
        let mut state = match MEDIA_STATE.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.ref_count += 1;
        state.ref_count == 1
    };

    if !should_pause {
        return;
    }

    let output = match Command::new("playerctl").arg("-l").output() {
        Ok(out) if out.status.success() => out,
        _ => return,
    };

    let mut newly_paused = Vec::new();
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let player = line.trim();
        if player.is_empty() {
            continue;
        }

        if let Ok(status_out) = Command::new("playerctl")
            .args(["-p", player, "status"])
            .output()
        {
            let status = String::from_utf8_lossy(&status_out.stdout)
                .trim()
                .to_lowercase();
            if status == "playing" {
                if let Ok(res) = Command::new("playerctl")
                    .args(["-p", player, "pause"])
                    .status()
                {
                    if res.success() {
                        newly_paused.push(player.to_string());
                    }
                }
            }
        }
    }

    if newly_paused.is_empty() {
        return;
    }

    // Re-check ref_count under lock so a concurrent resume doesn't leave players stuck paused
    let rollback = {
        let mut state = match MEDIA_STATE.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if state.ref_count > 0 {
            for p in newly_paused {
                state.paused_players.insert(p);
            }
            Vec::new()
        } else {
            newly_paused
        }
    };

    for player in rollback {
        let _ = Command::new("playerctl")
            .args(["-p", &player, "play"])
            .status();
    }
}

/// Decrements the pause reference count. When the count drops to zero, resumes
/// all MPRIS media players that were paused by `pause_media`.
pub fn resume_media() {
    let players_to_resume = {
        let mut state = match MEDIA_STATE.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        if state.ref_count > 0 {
            state.ref_count -= 1;
        }

        if state.ref_count == 0 {
            std::mem::take(&mut state.paused_players)
        } else {
            HashSet::new()
        }
    };

    for player in players_to_resume {
        let _ = Command::new("playerctl")
            .arg("-p")
            .arg(&player)
            .arg("play")
            .status();
    }
}

/// Immediately resets the reference counter and resumes all tracked players.
/// Useful on daemon exit, error unwinding, or full cancellation.
pub fn force_resume_media() {
    let players_to_resume = {
        let mut state = match MEDIA_STATE.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.ref_count = 0;
        std::mem::take(&mut state.paused_players)
    };

    for player in players_to_resume {
        let _ = Command::new("playerctl")
            .arg("-p")
            .arg(&player)
            .arg("play")
            .status();
    }
}
