pub mod audio;
pub mod audio_preprocessor;
pub mod engine;
pub mod post_processor;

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
