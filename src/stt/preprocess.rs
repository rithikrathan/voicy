// INFO:
// -----------------------------------------------------------------------------
// Name: preprocess.rs
// Version: 1.0.0
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-12-10
// Description: Modular 16 kHz audio pre-processing pipeline (high-pass filter,
//              RMS silence trimming, pause compression, normalization).
// -----------------------------------------------------------------------------

pub const ENABLE_PREPROCESSING: bool = true; // Master switch to enable or disable audio pre-processing.
pub const ENABLE_HIGH_PASS: bool = true;
pub const ENABLE_SILENCE_TRIM: bool = true;
pub const ENABLE_PEAK_NORM: bool = true;
pub const ENABLE_PRE_EMPHASIS: bool = true; // Off by default as Whisper models have native acoustic filters

/// Configuration parameters for RMS-based silence trimming.
pub struct SilenceTrimConfig {
    pub threshold: f32,
    pub frame_ms: usize,
    pub pad_ms: usize,
    pub compress_internal: bool,
    pub max_pause_ms: usize,
}

impl Default for SilenceTrimConfig {
    fn default() -> Self {
        Self {
            threshold: 0.015,
            frame_ms: 30,
            pad_ms: 100,
            compress_internal: true,
            max_pause_ms: 340,
        }
    }
}

/// Runs the modular pre-processing pipeline on 16kHz mono audio samples.
/// Returns the processed samples.
pub fn process_audio(samples: &[f32], trim_cfg: &SilenceTrimConfig) -> Vec<f32> {
    if !ENABLE_PREPROCESSING || samples.is_empty() {
        return samples.to_vec();
    }

    let mut audio = samples.to_vec();

    // 1. High-Pass Filter (80 Hz cutoff at 16kHz) to eliminate DC offset & sub-bass rumble
    if ENABLE_HIGH_PASS {
        high_pass_80hz(&mut audio, 16000.0);
    }

    // 2. Peak Normalization (Gain staging to -1.0 dBFS / 0.90 amplitude)
    if ENABLE_PEAK_NORM {
        normalize_peak(&mut audio, 0.90);
    }

    // 3. Pre-Emphasis Filter (optional high-frequency boost for fricatives)
    if ENABLE_PRE_EMPHASIS {
        pre_emphasis(&mut audio, 0.97);
    }

    // 4. Leading, Trailing & Internal Silence Trimming with Pause Compression
    // Runs last so RMS is measured on the clean, pre-emphasized signal instead
    // of low-frequency room hum that would otherwise mask real silence.
    if ENABLE_SILENCE_TRIM {
        audio = trim_silence(&audio, 16000, trim_cfg);
    }

    audio
}

/// Single-pole high-pass filter with cutoff frequency (e.g. 80 Hz at 16kHz sample rate).
/// y[n] = alpha * (y[n-1] + x[n] - x[n-1])
fn high_pass_80hz(samples: &mut [f32], sample_rate: f32) {
    if samples.is_empty() {
        return;
    }

    let cutoff = 80.0;
    let dt = 1.0 / sample_rate;
    let rc = 1.0 / (2.0 * std::f32::consts::PI * cutoff);
    let alpha = rc / (rc + dt);

    let mut prev_x = samples[0];
    let mut prev_y = samples[0];

    for s in samples.iter_mut() {
        let x = *s;
        let y = alpha * (prev_y + x - prev_x);
        prev_x = x;
        prev_y = y;
        *s = y;
    }
}

fn detect_speech_frames(samples: &[f32], frame_size: usize, threshold: f32) -> Vec<bool> {
    samples
        .chunks_exact(frame_size)
        .map(|frame| {
            let sum_sq: f32 = frame.iter().map(|&x| x * x).sum();
            let rms = (sum_sq / frame_size as f32).sqrt();
            rms >= threshold
        })
        .collect()
}

/// Trims leading/trailing silence and optionally compresses long internal pauses.
pub fn trim_silence(samples: &[f32], sample_rate: usize, config: &SilenceTrimConfig) -> Vec<f32> {
    let frame_size = (sample_rate * config.frame_ms) / 1000;
    if samples.len() <= frame_size || frame_size == 0 {
        return samples.to_vec();
    }

    let pad_samples = (sample_rate * config.pad_ms) / 1000;
    let is_speech = detect_speech_frames(samples, frame_size, config.threshold);

    let first_speech = is_speech.iter().position(|&s| s);
    let last_speech = is_speech.iter().rposition(|&s| s);

    let (first_idx, last_idx) = match (first_speech, last_speech) {
        (Some(f), Some(l)) => (f, l),
        _ => return Vec::new(),
    };

    let lead_sample = (first_idx * frame_size).saturating_sub(pad_samples);
    let trail_sample = ((last_idx + 1) * frame_size + pad_samples).min(samples.len());

    let trimmed_outer = &samples[lead_sample..trail_sample];

    if !config.compress_internal {
        return trimmed_outer.to_vec();
    }

    // Internal pause compression
    let max_pause_frames = (config.max_pause_ms / config.frame_ms).max(1);
    let outer_speech = detect_speech_frames(trimmed_outer, frame_size, config.threshold);
    let outer_num_frames = outer_speech.len();

    let mut keep_mask = vec![false; trimmed_outer.len()];
    let mut silence_run = 0;

    for (i, &speech) in outer_speech.iter().enumerate() {
        let start = i * frame_size;
        let end = start + frame_size;
        if speech {
            silence_run = 0;
            keep_mask[start..end].fill(true);
        } else {
            silence_run += 1;
            if silence_run <= max_pause_frames {
                keep_mask[start..end].fill(true);
            }
        }
    }

    let remainder_start = outer_num_frames * frame_size;
    if remainder_start < trimmed_outer.len() {
        keep_mask[remainder_start..].fill(true);
    }

    let mut compressed = Vec::with_capacity(trimmed_outer.len());
    for (i, &keep) in keep_mask.iter().enumerate() {
        if keep {
            compressed.push(trimmed_outer[i]);
        }
    }

    compressed
}

/// Normalizes audio buffer so the highest peak matches the target amplitude (e.g. 0.90 = -1 dBFS).
fn normalize_peak(samples: &mut [f32], target_peak: f32) {
    let max_peak = samples.iter().map(|s| s.abs()).fold(0.0f32, f32::max);

    // Only boost if there is actual signal above minimum noise floor
    if max_peak > 0.005 && max_peak < target_peak {
        for s in samples.iter_mut() {
            let gain = (target_peak / max_peak).min(10.0); // Maximum 10x (+20dB) gain safety limit
            *s *= gain;
        }
    } else if max_peak > 1.0 {
        // Prevent clipping if signal exceeds 1.0
        let gain = target_peak / max_peak;
        for s in samples.iter_mut() {
            *s *= gain;
        }
    }
}

/// Pre-emphasis filter to boost high frequency consonants: y[n] = x[n] - alpha * x[n-1]
fn pre_emphasis(samples: &mut [f32], alpha: f32) {
    if samples.len() < 2 {
        return;
    }

    let mut prev = samples[0];
    for s in samples.iter_mut().skip(1) {
        let current = *s;
        *s = current - alpha * prev;
        prev = current;
    }
}
