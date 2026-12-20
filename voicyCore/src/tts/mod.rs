//! Text-to-Speech (TTS) engine traits and factory.

pub mod engine;
pub mod playback;
pub mod preprocess;

use std::path::Path;
use std::sync::Arc;

/// Abstraction for Text-to-Speech engines.
/// <question> explain this syntax this is the first time im seeing this
pub trait TtsEngine: Send + Sync {
    fn pause_playback(&self);
    fn resume_playback(&self);
    fn set_default_voice(&self, voice: &str);
    fn get_current_voice(&self) -> String;
    fn enqueue_speech(&self, text: String, voice: Option<String>, volume: Option<f32>) -> u64;
    fn stop_current(&self);
    fn queue_free(&self); //<question> is this for the queuefree command?
    fn is_speaking(&self) -> bool;
}

/// Creates a TTS engine instance based on the engine name and model directory.
pub fn create_engine(
    engine_name: &str,
    model_dir: &Path,
) -> Result<Arc<dyn TtsEngine>, Box<dyn std::error::Error>> {
    create_engine_with_playback(engine_name, model_dir, playback::PlaybackService::new())
}

/// Creates a TTS engine instance using an existing shared playback service.
pub fn create_engine_with_playback(
    engine_name: &str,
    model_dir: &Path,
    playback: playback::PlaybackService,
) -> Result<Arc<dyn TtsEngine>, Box<dyn std::error::Error>> {
    match engine_name.to_lowercase().as_str() {
        "phonon" => {
            let mgr = engine::phonon::TtsManager::with_playback(model_dir, playback)?;
            Ok(Arc::new(mgr))
        }
        unknown => Err(format!(
            "Unsupported TTS engine '{}'. Supported engines: 'phonon'",
            unknown
        )
        .into()),
    }
}
