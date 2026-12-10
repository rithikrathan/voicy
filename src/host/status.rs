// INFO:
// -----------------------------------------------------------------------------
// Name: status.rs
// Version: 1.0.0
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-12-10
// Description: Human-readable status and target table formatter for `voicy status`.
// -----------------------------------------------------------------------------

use serde_json::Value;
use std::collections::BTreeMap;
// need better status stats

/// Prints the detailed human-readable status
pub fn print_status(val: &Value) {
    let state = val["state"].as_str().unwrap_or("unknown");
    let target = val["target"]
        .as_str()
        .unwrap_or("none (dictation fallback)");
    let is_btw = val["is_btw"].as_bool().unwrap_or(false);
    let is_dictate = val["is_dictate"].as_bool().unwrap_or(false);
    let whisper_model = val["whisper_model"].as_str().unwrap_or("default");
    let tts_model = val["tts_model"].as_str().unwrap_or("phonon");
    let tts_enabled = val["tts_enabled"].as_bool().unwrap_or(false);
    let tts_speaking = val["tts_speaking"].as_bool().unwrap_or(false);
    let current_voice = val["voice"]
        .as_str()
        .or_else(|| val["default_voice"].as_str())
        .unwrap_or("Alba");

    let mode_str = if is_btw {
        "Agent Mode (/btw enabled)"
    } else if is_dictate {
        "Desktop Dictation"
    } else {
        "Standard Targeted"
    };

    println!("Voicy Status");
    println!("  State       : {}", state);
    println!("  Active Mode : {}", mode_str);
    println!("  STT Model   : {}", whisper_model);
    println!("  TTS Model   : {}", tts_model);
    println!(
        "  TTS Status  : {}",
        if tts_enabled { "active" } else { "disabled" }
    );
    println!("  TTS Speaking: {}", tts_speaking);
    println!("  Voice       : {}", current_voice);

    let mut slots_map: BTreeMap<u8, String> = BTreeMap::new();
    if let Some(slots_obj) = val.get("slots").and_then(|s| s.as_object()) {
        for (k, v) in slots_obj {
            if let Ok(slot_num) = k.parse::<u8>() {
                if let Some(dest) = v.as_str() {
                    slots_map.insert(slot_num, dest.to_string());
                }
            }
        }
    }

    println!();
    println!("Targets");
    println!("  {:<8}  {}", "Slot", "Destination");
    println!("  {:<8}  {}", "--------", "-------------------------");
    println!("  {:<8}  {}", "Primary", target);
    for (slot, dest) in &slots_map {
        println!("  {:<8}  {}", slot, dest);
    }
}
