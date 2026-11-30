// INFO:
// -----------------------------------------------------------------------------
// Name: mod.rs
// Version: 1.0.0 (vulnerable, unoptimized, untested)
// Author: RITHIK RATHAN C. <github.com/rithikrathan>
// License: GPL-3.0-only
// Repository: git@github.com:rithikrathan/voicy.git
// Project: voicy
// Created: 2026-11-25
// Description: Speech-to-text module declarations and engine factory interface
// -----------------------------------------------------------------------------

pub mod audio;
pub mod engine;
pub mod postprocess;
pub mod preprocess;

use crate::config::ModelProfile;

/// Abstraction for Speech-to-Text engines.
pub trait SttEngine: Send {
    fn transcribe(&mut self, samples: &[f32]) -> Result<String, Box<dyn std::error::Error>>;
}

/// Validates whether the required model directory and weight files exist for the given profile.
pub fn validate_model_files(profile: &ModelProfile) -> Result<(), Vec<String>> {
    let mut missing = Vec::new();
    let dir = &profile.path;

    if !dir.exists() {
        missing.push(format!("Model directory does not exist: {}", dir.display()));
        return Err(missing);
    }

    match profile.engine.to_lowercase().as_str() {
        "whisper" => {
            if let Some(ref enc) = profile.encoder {
                let p = dir.join(enc);
                if !p.exists() {
                    missing.push(format!("Encoder ONNX not found at {}", p.display()));
                }
            } else if engine::whisper::find_model_file(dir, "encoder").is_none() {
                missing.push(format!("No encoder ONNX found in {}", dir.display()));
            }

            if let Some(ref dec) = profile.decoder {
                let p = dir.join(dec);
                if !p.exists() {
                    missing.push(format!("Decoder ONNX not found at {}", p.display()));
                }
            } else if engine::whisper::find_model_file(dir, "decoder").is_none() {
                missing.push(format!("No decoder ONNX found in {}", dir.display()));
            }

            if let Some(ref tok) = profile.tokens {
                let p = dir.join(tok);
                if !p.exists() {
                    missing.push(format!("Tokens file not found at {}", p.display()));
                }
            } else if engine::whisper::find_tokens_file(dir).is_none() {
                missing.push(format!("No tokens file found in {}", dir.display()));
            }
        }
        unknown => {
            missing.push(format!("Unsupported STT engine '{}'", unknown));
        }
    }

    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing)
    }
}
pub fn create_engine(
    profile: &ModelProfile,
) -> Result<Box<dyn SttEngine>, Box<dyn std::error::Error>> {
    match profile.engine.to_lowercase().as_str() {
        "whisper" => {
            let engine = engine::whisper::WhisperEngine::from_profile(profile)?;
            Ok(Box::new(engine))
        }
        unknown => Err(format!(
            "Unsupported STT engine '{}'. Supported engines: 'whisper'",
            unknown
        )
        .into()),
    }
}
