// INFO:
// -----------------------------------------------------------------------------
// Name: status.rs
// Version: 1.0.0 (vulnerable, unoptimized, untested)
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-11-25
// Description: Prints voicy status text
// -----------------------------------------------------------------------------

use serde_json::Value;
use std::collections::HashMap;
// TODO: fix the spacing issue with the status printing of the slot targets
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

    println!("Voicy Status:");
    println!("  State:         {}", state);
    println!("  Active Mode:   {}", mode_str);
    println!("  STT Model:     {}", whisper_model);
    println!("  TTS Model:     {}", tts_model);
    println!("  TTS Engine:");
    println!(
        "    Status:      {}",
        if tts_enabled { "active" } else { "disabled" }
    );
    println!("    Speaking:    {}", tts_speaking);
    println!("    Voice:       {}", current_voice);

    // Memory Usage Info (in-memory allocation)
    if let Some(mem) = val.get("memory") {
        let rss = mem["process_rss_mb"].as_f64().unwrap_or(0.0);
        let vmsize = mem["process_vmsize_mb"].as_f64().unwrap_or(0.0);
        let stt_mem = mem["stt_model_memory_mb"].as_f64().unwrap_or(0.0);
        let tts_mem = mem["tts_model_memory_mb"].as_f64().unwrap_or(0.0);

        println!();
        println!("Memory & Resource Usage:");
        println!("  Process RSS:   {:.1} MB (Virtual: {:.1} MB)", rss, vmsize);
        println!("  STT Model:     {:.1} MB in-memory", stt_mem);
        println!("  TTS Model:     {:.1} MB in-memory", tts_mem);
    }

    // Print target configurations with clean indentation
    let mut slots_map: HashMap<u8, String> = HashMap::new();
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
    println!("Target Configuration:");
    println!("  Primary:       {}", target);
    for slot in 1..=10 {
        if let Some(dest) = slots_map.get(&slot) {
            println!("  Slot {:2}:      {}", slot, dest);
        }
    }
}
