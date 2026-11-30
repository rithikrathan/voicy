// INFO:
// -----------------------------------------------------------------------------
// Name: usage.rs
// Version: 1.0.0 (vulnerable, unoptimized, untested)
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: rithikrathan/voicy.git
// Project: voicy
// Created: 2026-11-25
// Description: gets memory information of the loaded models and the daemon itself
// -----------------------------------------------------------------------------

use serde::Serialize;
use std::fs;
use std::path::Path;

// NOTE: not that useful yk, maybe remove this later
pub const PROC_STATUS_PATH: &str = "/proc/self/status";
pub const PROC_SMAPS_PATH: &str = "/proc/self/smaps";

#[derive(Debug, Clone, Serialize, Default)]
pub struct MemoryUsage {
    pub process_rss_mb: f64,
    pub process_vmsize_mb: f64,
    pub stt_model_memory_mb: f64,
    pub tts_model_memory_mb: f64,
}

/// Reads memory usage of the current process from /proc/self/status
pub fn get_process_memory_mb() -> (f64, f64) {
    let mut rss_mb = 0.0;
    let mut vmsize_mb = 0.0;

    if let Ok(content) = fs::read_to_string(PROC_STATUS_PATH) {
        for line in content.lines() {
            if line.starts_with("VmRSS:") {
                if let Some(val) = parse_kb_line(line) {
                    rss_mb = val / 1024.0;
                }
            } else if line.starts_with("VmSize:") {
                if let Some(val) = parse_kb_line(line) {
                    vmsize_mb = val / 1024.0;
                }
            }
        }
    }

    (rss_mb, vmsize_mb)
}

fn parse_kb_line(line: &str) -> Option<f64> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() >= 2 {
        parts[1].parse::<f64>().ok()
    } else {
        None
    }
}

/// Computes the in-memory mapped RSS of specific model paths from /proc/self/smaps
pub fn get_models_memory_mb(stt_path: &Path, tts_path: &Path) -> (f64, f64) {
    let mut stt_rss_kb = 0u64;
    let mut tts_rss_kb = 0u64;

    let stt_str = stt_path.to_string_lossy().to_lowercase();
    let tts_str = tts_path.to_string_lossy().to_lowercase();

    if let Ok(content) = fs::read_to_string(PROC_SMAPS_PATH) {
        let mut cur_is_stt = false;
        let mut cur_is_tts = false;

        for line in content.lines() {
            if line.contains('/') && (line.contains("r-x") || line.contains("r--")) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if let Some(path) = parts.last() {
                    let p = path.to_lowercase();
                    cur_is_stt =
                        p.contains(&stt_str) || p.contains("sherpa") || p.contains("whisper");
                    cur_is_tts =
                        p.contains(&tts_str) || p.contains("phonon") || p.contains(".gguf");
                }
            } else if line.starts_with("Rss:") {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 {
                    if let Ok(kb) = parts[1].parse::<u64>() {
                        if cur_is_stt {
                            stt_rss_kb += kb;
                        } else if cur_is_tts {
                            tts_rss_kb += kb;
                        }
                    }
                }
            }
        }
    }

    (stt_rss_kb as f64 / 1024.0, tts_rss_kb as f64 / 1024.0)
}

/// Computes overall process memory and model in-memory usage summary
pub fn get_usage_summary(stt_model_path: &Path, tts_model_path: &Path) -> MemoryUsage {
    let (rss, vmsize) = get_process_memory_mb();
    let (stt_mem, tts_mem) = get_models_memory_mb(stt_model_path, tts_model_path);

    MemoryUsage {
        process_rss_mb: (rss * 10.0).round() / 10.0,
        process_vmsize_mb: (vmsize * 10.0).round() / 10.0,
        stt_model_memory_mb: (stt_mem * 10.0).round() / 10.0,
        tts_model_memory_mb: (tts_mem * 10.0).round() / 10.0,
    }
}
