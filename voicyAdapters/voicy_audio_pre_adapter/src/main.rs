use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, AudioFrame,
    CoreMsg, SampleFormat, FLAG_STREAM_END,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioPreSettings {
    #[serde(default = "default_true")]
    pub enable_preprocessing: bool,
    #[serde(default = "default_true")]
    pub enable_high_pass: bool,
    #[serde(default = "default_high_pass_hz")]
    pub high_pass_hz: f32,
    #[serde(default = "default_true")]
    pub enable_peak_norm: bool,
    #[serde(default = "default_target_peak")]
    pub target_peak: f32,
    #[serde(default = "default_true")]
    pub enable_pre_emphasis: bool,
    #[serde(default = "default_pre_emphasis_alpha")]
    pub pre_emphasis_alpha: f32,
    #[serde(default = "default_true")]
    pub enable_silence_trim: bool,
    #[serde(default = "default_threshold")]
    pub threshold: f32,
    #[serde(default = "default_frame_ms")]
    pub frame_ms: usize,
    #[serde(default = "default_pad_ms")]
    pub pad_ms: usize,
    #[serde(default = "default_true")]
    pub compress_internal: bool,
    #[serde(default = "default_max_pause_ms")]
    pub max_pause_ms: usize,
}

fn default_true() -> bool {
    true
}
fn default_high_pass_hz() -> f32 {
    80.0
}
fn default_target_peak() -> f32 {
    0.90
}
fn default_pre_emphasis_alpha() -> f32 {
    0.97
}
fn default_threshold() -> f32 {
    0.015
}
fn default_frame_ms() -> usize {
    30
}
fn default_pad_ms() -> usize {
    100
}
fn default_max_pause_ms() -> usize {
    340
}

impl Default for AudioPreSettings {
    fn default() -> Self {
        Self {
            enable_preprocessing: true,
            enable_high_pass: true,
            high_pass_hz: 80.0,
            enable_peak_norm: true,
            target_peak: 0.90,
            enable_pre_emphasis: true,
            pre_emphasis_alpha: 0.97,
            enable_silence_trim: true,
            threshold: 0.015,
            frame_ms: 30,
            pad_ms: 100,
            compress_internal: true,
            max_pause_ms: 340,
        }
    }
}

pub fn high_pass_filter(samples: &mut [f32], sample_rate: f32, cutoff: f32) {
    if samples.is_empty() || cutoff <= 0.0 || sample_rate <= 0.0 {
        return;
    }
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

pub fn normalize_peak(samples: &mut [f32], target_peak: f32) {
    let max_peak = samples.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
    if max_peak > 0.005 && max_peak < target_peak {
        let gain = (target_peak / max_peak).min(10.0);
        for s in samples.iter_mut() {
            *s *= gain;
        }
    } else if max_peak > 1.0 {
        let gain = target_peak / max_peak;
        for s in samples.iter_mut() {
            *s *= gain;
        }
    }
}

pub fn pre_emphasis(samples: &mut [f32], alpha: f32) {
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

pub fn trim_silence(samples: &[f32], sample_rate: usize, settings: &AudioPreSettings) -> Vec<f32> {
    let frame_size = (sample_rate * settings.frame_ms) / 1000;
    if samples.len() <= frame_size || frame_size == 0 {
        return samples.to_vec();
    }

    let pad_samples = (sample_rate * settings.pad_ms) / 1000;
    let is_speech = detect_speech_frames(samples, frame_size, settings.threshold);

    let first_speech = is_speech.iter().position(|&s| s);
    let last_speech = is_speech.iter().rposition(|&s| s);

    let (first_idx, last_idx) = match (first_speech, last_speech) {
        (Some(f), Some(l)) => (f, l),
        _ => return Vec::new(),
    };

    let lead_sample = (first_idx * frame_size).saturating_sub(pad_samples);
    let trail_sample = ((last_idx + 1) * frame_size + pad_samples).min(samples.len());

    let trimmed_outer = &samples[lead_sample..trail_sample];

    if !settings.compress_internal {
        return trimmed_outer.to_vec();
    }

    let max_pause_frames = (settings.max_pause_ms / settings.frame_ms).max(1);
    let outer_speech = detect_speech_frames(trimmed_outer, frame_size, settings.threshold);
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

pub fn process_audio(samples: &[f32], sample_rate: u32, settings: &AudioPreSettings) -> Vec<f32> {
    if !settings.enable_preprocessing || samples.is_empty() {
        return samples.to_vec();
    }

    let mut audio = samples.to_vec();

    if settings.enable_high_pass {
        high_pass_filter(&mut audio, sample_rate as f32, settings.high_pass_hz);
    }

    if settings.enable_peak_norm {
        normalize_peak(&mut audio, settings.target_peak);
    }

    if settings.enable_pre_emphasis {
        pre_emphasis(&mut audio, settings.pre_emphasis_alpha);
    }

    if settings.enable_silence_trim {
        audio = trim_silence(&audio, sample_rate as usize, settings);
    }

    audio
}

pub fn decode_pcm(audio: &AudioFrame) -> Vec<f32> {
    let channels = audio.channels.max(1) as usize;
    let mut samples = match audio.format {
        SampleFormat::F32LE => {
            let mut s = Vec::with_capacity(audio.samples.len() / 4);
            for chunk in audio.samples.chunks_exact(4) {
                let val = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                s.push(val);
            }
            s
        }
        SampleFormat::I16LE => {
            let mut s = Vec::with_capacity(audio.samples.len() / 2);
            for chunk in audio.samples.chunks_exact(2) {
                let val = i16::from_le_bytes([chunk[0], chunk[1]]);
                s.push(val as f32 / 32768.0);
            }
            s
        }
    };
    if channels > 1 {
        samples = downmix_channels(&samples, channels);
    }
    samples
}

fn downmix_channels(samples: &[f32], channels: usize) -> Vec<f32> {
    samples
        .chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

pub fn encode_pcm(samples: &[f32], sample_rate: u32) -> AudioFrame {
    let mut samples_bytes = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        samples_bytes.extend_from_slice(&s.to_le_bytes());
    }
    AudioFrame {
        sample_rate,
        channels: 1,
        format: SampleFormat::F32LE,
        samples: samples_bytes,
    }
}

fn get_runtime_dir() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !runtime_dir.trim().is_empty() {
            return PathBuf::from(runtime_dir);
        }
    }
    PathBuf::from("/tmp")
}

fn main() -> io::Result<()> {
    let name = std::env::var("VOICY_ADAPTER_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "AudioPreprocess".to_string());

    let mut adapter = Adapter::new(name.clone(), AdapterStage::AudioPreprocess, true);
    let sock_path = get_runtime_dir().join("voicyAdapter.sock");
    let mut write_stream = UnixStream::connect(sock_path)?;
    let mut reader = BufReader::new(write_stream.try_clone()?);

    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::Hello {
            id: adapter.id.clone(),
            stage: adapter.stage,
        },
    )?;
    adapter.transition(AdapterState::IDLE, &mut write_stream)?;

    let mut settings = AudioPreSettings::default();
    let mut cancelled_reqs = HashSet::new();

    loop {
        let msg = match recv_core_msg(&mut reader) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("Invalid message: {}", e);
                continue;
            }
        };

        let Some(msg) = msg else {
            break;
        };

        match msg {
            CoreMsg::Init { config } => {
                if let Some(settings_val) = config.get("settings") {
                    match serde_json::from_value::<AudioPreSettings>(settings_val.clone()) {
                        Ok(parsed) => {
                            settings = parsed;
                        }
                        Err(e) => {
                            eprintln!("Warning: failed to parse settings from Init: {}", e);
                        }
                    }
                }
            }
            CoreMsg::Ping => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                send_adapter_msg(&mut write_stream, &AdapterMsg::Pong { name: name.clone() })?;
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::Suspend => {
                adapter.transition(AdapterState::SUSPEND, &mut write_stream)?;
            }
            CoreMsg::Resume => {
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::Halt => {
                adapter.transition(AdapterState::HALT, &mut write_stream)?;
                break;
            }
            CoreMsg::Cancel { req_id } => {
                cancelled_reqs.insert(req_id);
            }
            CoreMsg::RequestAudio { req_id, audio, meta: _ } => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                if cancelled_reqs.remove(&req_id) {
                    send_adapter_msg(
                        &mut write_stream,
                        &AdapterMsg::Error {
                            req_id: Some(req_id),
                            code: 499,
                            message: "cancelled".to_string(),
                        },
                    )?;
                } else {
                    let decoded = decode_pcm(&audio);
                    let input_samples = decoded.len();
                    let processed = process_audio(&decoded, audio.sample_rate, &settings);
                    let output_samples = processed.len();
                    let out_audio = encode_pcm(&processed, audio.sample_rate);

                    let response_meta = serde_json::json!({
                        "input_samples": input_samples,
                        "output_samples": output_samples,
                        "sample_rate": audio.sample_rate
                    });

                    send_adapter_msg(
                        &mut write_stream,
                        &AdapterMsg::ResponseAudio {
                            req_id,
                            audio: out_audio,
                            meta: Some(response_meta),
                            flags: FLAG_STREAM_END,
                        },
                    )?;
                }
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::RequestText { req_id, .. } | CoreMsg::RequestJson { req_id, .. } => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                send_adapter_msg(
                    &mut write_stream,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Expected RequestAudio for AudioPreprocess adapter".to_string(),
                    },
                )?;
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_process_audio_empty() {
        let settings = AudioPreSettings::default();
        let res = process_audio(&[], 16000, &settings);
        assert!(res.is_empty());
    }

    #[test]
    fn test_process_audio_disabled() {
        let mut settings = AudioPreSettings::default();
        settings.enable_preprocessing = false;
        let input = vec![0.1, 0.2, 0.3];
        let res = process_audio(&input, 16000, &settings);
        assert_eq!(res, input);
    }

    #[test]
    fn test_normalize_peak() {
        let mut samples = vec![0.1, 0.2, 0.3];
        normalize_peak(&mut samples, 0.90);
        let expected = 0.3 * (0.90 / 0.3);
        assert!((samples[2] - expected).abs() < 1e-5);
    }

    #[test]
    fn test_trim_silence_pure_silence() {
        let settings = AudioPreSettings::default();
        let samples = vec![0.0f32; 16000];
        let res = trim_silence(&samples, 16000, &settings);
        assert!(res.is_empty());
    }

    #[test]
    fn test_decode_pcm_f32() {
        let mut samples_bytes = Vec::new();
        samples_bytes.extend_from_slice(&0.5f32.to_le_bytes());
        samples_bytes.extend_from_slice(&(-0.5f32).to_le_bytes());
        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 2,
            format: SampleFormat::F32LE,
            samples: samples_bytes,
        };
        let decoded = decode_pcm(&frame);
        assert_eq!(decoded.len(), 1);
        assert!((decoded[0] - 0.0).abs() < 1e-5);
    }

    #[test]
    fn test_decode_pcm_i16() {
        let mut samples_bytes = Vec::new();
        samples_bytes.extend_from_slice(&16384i16.to_le_bytes());
        let frame = AudioFrame {
            sample_rate: 16000,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: samples_bytes,
        };
        let decoded = decode_pcm(&frame);
        assert_eq!(decoded.len(), 1);
        assert!((decoded[0] - (16384.0 / 32768.0)).abs() < 1e-4);
    }

    #[test]
    fn test_settings_partial_json() {
        let json_str = r#"{"high_pass_hz": 100.0}"#;
        let settings: AudioPreSettings = serde_json::from_str(json_str).unwrap();
        assert_eq!(settings.high_pass_hz, 100.0);
        assert_eq!(settings.target_peak, 0.90);
        assert!(settings.enable_preprocessing);
    }
}
