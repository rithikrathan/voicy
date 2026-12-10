//<instruction>  add banner
pub mod engine;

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
    fn clear_and_stop(&self); //<question> is this for the queuefree command?
                              //<instruction> if it is then you should call it queue_free
    fn is_speaking(&self) -> bool;
}

/// Creates a TTS engine instance based on the engine name and model directory.
pub fn create_engine(
    engine_name: &str,
    model_dir: &Path,
) -> Result<Arc<dyn TtsEngine>, Box<dyn std::error::Error>> {
    match engine_name.to_lowercase().as_str() {
        "phonon" => {
            let mgr = engine::phonon::TtsManager::new(model_dir)?;
            Ok(Arc::new(mgr))
        }
        unknown => Err(format!(
            "Unsupported TTS engine '{}'. Supported engines: 'phonon'",
            unknown
        )
        .into()),
    }
}
