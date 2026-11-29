// INFO:
// -----------------------------------------------------------------------------
// Name: mod.rs
// Version: 1.0.0 (insecure, unoptimized, untested)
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

/// Creates an STT engine instance based on the profile engine type.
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
