use serde::Deserialize;
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use voicy_protocol::{
    recv_core_msg, send_adapter_msg, Adapter, AdapterMsg, AdapterStage, AdapterState, AudioFrame,
    CoreMsg, SampleFormat, FLAG_STREAM_END,
};

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AudioPostSettings {
    #[serde(default = "default_gain")]
    pub gain: f32,
    #[serde(default = "default_true")]
    pub soft_limit: bool,
    #[serde(default = "default_false")]
    pub dc_block: bool,
    #[serde(default)]
    pub fade_in_ms: usize,
}

fn default_gain() -> f32 {
    1.0
}
fn default_true() -> bool {
    true
}
fn default_false() -> bool {
    false
}

impl Default for AudioPostSettings {
    fn default() -> Self {
        Self {
            gain: 1.0,
            soft_limit: true,
            dc_block: false,
            fade_in_ms: 0,
        }
    }
}

pub fn decode_pcm(audio: &AudioFrame) -> Vec<f32> {
    match audio.format {
        SampleFormat::F32LE => {
            audio
                .samples
                .chunks_exact(4)
                .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                .collect()
        }
        SampleFormat::I16LE => {
            audio
                .samples
                .chunks_exact(2)
                .map(|chunk| {
                    let val = i16::from_le_bytes([chunk[0], chunk[1]]);
                    val as f32 / 32768.0
                })
                .collect()
        }
    }
}

pub fn encode_f32_pcm(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    bytes
}

pub fn process_pcm(samples: &mut [f32], sample_rate: u32, channels: u16, settings: &AudioPostSettings) {
    if samples.is_empty() {
        return;
    }

    // DC removal
    if settings.dc_block {
        if channels <= 1 {
            let mean: f32 = samples.iter().sum::<f32>() / samples.len() as f32;
            for s in samples.iter_mut() {
                *s -= mean;
            }
        } else {
            let ch = channels as usize;
            for c in 0..ch {
                let mut sum = 0.0;
                let mut count = 0;
                let mut i = c;
                while i < samples.len() {
                    sum += samples[i];
                    count += 1;
                    i += ch;
                }
                if count > 0 {
                    let mean = sum / count as f32;
                    let mut i = c;
                    while i < samples.len() {
                        samples[i] -= mean;
                        i += ch;
                    }
                }
            }
        }
    }

    // Gain
    if settings.gain != 1.0 {
        for s in samples.iter_mut() {
            *s *= settings.gain;
        }
    }

    // Fade-in
    if settings.fade_in_ms > 0 {
        let fade_frames = (sample_rate as usize * settings.fade_in_ms) / 1000;
        let total_frames = samples.len() / (channels as usize).max(1);
        let ramp_frames = fade_frames.min(total_frames);
        if ramp_frames > 0 {
            let ch = (channels as usize).max(1);
            for f in 0..ramp_frames {
                let factor = f as f32 / ramp_frames as f32;
                for c in 0..ch {
                    let idx = f * ch + c;
                    if idx < samples.len() {
                        samples[idx] *= factor;
                    }
                }
            }
        }
    }

    // Soft limit
    if settings.soft_limit {
        for s in samples.iter_mut() {
            if s.abs() > 1.0 {
                *s = s.tanh();
            }
        }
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
        .unwrap_or_else(|| "AudioPost".to_string());

    let mut adapter = Adapter::new(name.clone(), AdapterStage::AudioPostprocess, true);
    let mut write_stream = UnixStream::connect(get_runtime_dir().join("voicyAdapter.sock"))?;
    let mut reader = BufReader::new(write_stream.try_clone()?);

    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::Hello {
            id: adapter.id.clone(),
            stage: adapter.stage,
        },
    )?;
    adapter.transition(AdapterState::IDLE, &mut write_stream)?;

    let mut settings = AudioPostSettings::default();

    loop {
        let msg: Option<CoreMsg> = match recv_core_msg(&mut reader) {
            Ok(msg) => msg,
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
                if let Some(s_val) = config.get("settings") {
                    if let Ok(parsed) = serde_json::from_value::<AudioPostSettings>(s_val.clone()) {
                        settings = parsed;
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
            CoreMsg::Cancel { .. } => {}
            CoreMsg::RequestAudio { req_id, audio, .. } => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                let mut samples = decode_pcm(&audio);
                process_pcm(&mut samples, audio.sample_rate, audio.channels, &settings);
                let out_bytes = encode_f32_pcm(&samples);
                let out_audio = AudioFrame {
                    sample_rate: audio.sample_rate,
                    channels: audio.channels,
                    format: SampleFormat::F32LE,
                    samples: out_bytes,
                };
                send_adapter_msg(
                    &mut write_stream,
                    &AdapterMsg::ResponseAudio {
                        req_id,
                        audio: out_audio,
                        flags: FLAG_STREAM_END,
                        meta: None,
                    },
                )?;
                adapter.transition(AdapterState::IDLE, &mut write_stream)?;
            }
            CoreMsg::RequestText { req_id, .. } | CoreMsg::RequestJson { req_id, .. } => {
                adapter.transition(AdapterState::BUSY, &mut write_stream)?;
                send_adapter_msg(
                    &mut write_stream,
                    &AdapterMsg::Error {
                        req_id: Some(req_id),
                        code: 400,
                        message: "Expected RequestAudio for AudioPostprocess adapter".to_string(),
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
    fn test_gain() {
        let mut samples = vec![0.5, -0.5, 0.0];
        let settings = AudioPostSettings {
            gain: 2.0,
            soft_limit: false,
            dc_block: false,
            fade_in_ms: 0,
        };
        process_pcm(&mut samples, 44100, 1, &settings);
        assert_eq!(samples, vec![1.0, -1.0, 0.0]);
    }

    #[test]
    fn test_soft_limit() {
        let mut samples = vec![2.0, -2.0, 0.5];
        let settings = AudioPostSettings {
            gain: 1.0,
            soft_limit: true,
            dc_block: false,
            fade_in_ms: 0,
        };
        process_pcm(&mut samples, 44100, 1, &settings);
        assert!((samples[0] - 2.0f32.tanh()).abs() < 1e-6);
        assert!((samples[1] - (-2.0f32.tanh())).abs() < 1e-6);
        assert_eq!(samples[2], 0.5);
    }

    #[test]
    fn test_dc_block() {
        let mut samples = vec![10.0, 12.0, 11.0, 11.0];
        let settings = AudioPostSettings {
            gain: 1.0,
            soft_limit: false,
            dc_block: true,
            fade_in_ms: 0,
        };
        process_pcm(&mut samples, 44100, 1, &settings);
        let mean = samples.iter().sum::<f32>() / samples.len() as f32;
        assert!(mean.abs() < 1e-5);
    }

    #[test]
    fn test_fade_in_ms() {
        let mut samples = vec![1.0; 20];
        let settings = AudioPostSettings {
            gain: 1.0,
            soft_limit: false,
            dc_block: false,
            fade_in_ms: 10,
        };
        process_pcm(&mut samples, 1000, 1, &settings);
        assert_eq!(samples[0], 0.0);
        assert_eq!(samples[10], 1.0);
        assert_eq!(samples[19], 1.0);
    }

    #[test]
    fn test_i16le_decode() {
        let raw_i16: Vec<i16> = vec![0, 16384, -16384];
        let mut bytes = Vec::new();
        for &v in &raw_i16 {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        let audio = AudioFrame {
            sample_rate: 44100,
            channels: 1,
            format: SampleFormat::I16LE,
            samples: bytes,
        };
        let decoded = decode_pcm(&audio);
        assert_eq!(decoded.len(), 3);
        assert!((decoded[0] - 0.0).abs() < 1e-5);
        assert!((decoded[1] - 0.5).abs() < 1e-5);
        assert!((decoded[2] - (-0.5)).abs() < 1e-5);
    }

    #[test]
    fn test_empty_input() {
        let mut samples: Vec<f32> = vec![];
        let settings = AudioPostSettings::default();
        process_pcm(&mut samples, 44100, 1, &settings);
        assert!(samples.is_empty());
    }
}
