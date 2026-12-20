use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use crate::adapters::pipeline::PipelineRouter;
use crate::config;
use crate::host::output;
use crate::stt::{self, preprocess};
use crate::utils::sound;
use voicy_protocol::AdapterStage;

// =============================================================================
// STT Worker Internals
// =============================================================================

pub(super) enum SttWorkerTask {
    TranscribeChunk {
        samples: Vec<f32>,
        task_id: u64,
    },
    CommitSession {
        is_dictate: bool,
        is_btw: bool,
        target_override: Option<String>,
        task_id: u64,
    },
    ReloadModel {
        model_name: String,
        #[allow(dead_code)]
        model_profile: config::ModelProfile,
        resp_tx: Sender<Result<String, String>>,
    },
}

pub(super) struct WorkerState {
    pub(super) tx: Sender<SttWorkerTask>,
    pub(super) task_counter: Arc<AtomicU64>,
    pub(super) canceled_task_id: Arc<AtomicU64>,
    pub(super) is_transcribing: Arc<AtomicBool>,
    pub(super) is_typing: Arc<AtomicBool>,
}

fn transcribe_chunk(
    raw_samples: &[f32],
    audio_settings: &config::AudioSettings,
    task_id: u64,
    stt_engine: &mut Box<dyn stt::SttEngine>,
    pipeline: &Arc<PipelineRouter>,
    is_transcribing: &Arc<AtomicBool>,
    canceled_task_id: &Arc<AtomicU64>,
    session_audio_samples: &mut Vec<f32>,
    session_transcript: &mut Vec<String>,
) {
    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
        crate::log_info!(
            "[voicy] [worker] Chunk #{} canceled prior to transcription, skipping.",
            task_id
        );
        session_transcript.clear();
        session_audio_samples.clear();
        return;
    }

    let trim_cfg = preprocess::SilenceTrimConfig {
        threshold: audio_settings.silence_threshold,
        frame_ms: audio_settings.frame_ms,
        pad_ms: audio_settings.pad_ms,
        compress_internal: audio_settings.compress_internal,
        max_pause_ms: audio_settings.max_pause_ms,
    };
    let skip_stages = pipeline.skip_stages_for_stage(AdapterStage::STT);
    let samples = pipeline.preprocess_audio(raw_samples, &trim_cfg, &skip_stages);
    if samples.len() < 3200 {
        return;
    }

    session_audio_samples.extend_from_slice(&samples);

    is_transcribing.store(true, Ordering::SeqCst);
    crate::log_info!(
        "[voicy] [worker] Transcribing chunk #{} ({} samples, {:.2}s)...",
        task_id,
        samples.len(),
        samples.len() as f32 / 16000.0
    );

    let transcribe_result: Result<String, String> =
        match pipeline.transcribe(&samples, task_id, canceled_task_id) {
            Some(res) => res,
            None => stt_engine.transcribe(&samples).map_err(|e| e.to_string()),
        };
    is_transcribing.store(false, Ordering::SeqCst);

    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
        crate::log_info!(
            "[voicy] [worker] Chunk #{} canceled during transcription, output discarded.",
            task_id
        );
        session_transcript.clear();
        session_audio_samples.clear();
        return;
    }

    match transcribe_result {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                crate::log_info!(
                    "[voicy] [worker] Discarded hallucination token: \"{}\"",
                    trimmed
                );
            } else {
                session_transcript.push(trimmed.to_string());
                crate::log_info!("[voicy] [worker] Chunk Result: \"{}\"", trimmed);
            }
        }
        Err(e) => {
            crate::log_error!("[voicy] [worker] Transcription error: {}", e);
        }
    }
}

fn commit_session(
    is_dictate: bool,
    is_btw: bool,
    target_override: Option<String>,
    task_id: u64,
    canceled_task_id: &Arc<AtomicU64>,
    session_transcript: &mut Vec<String>,
    session_audio_samples: &mut Vec<f32>,
    dataset_settings: &Arc<Mutex<config::DatasetSettings>>,
    log_file: Option<PathBuf>,
    active_target: &Arc<Mutex<Option<String>>>,
    is_typing: &Arc<AtomicBool>,
    pipeline: &Arc<PipelineRouter>,
) {
    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
        crate::log_info!(
            "[voicy] [worker] Commit task #{} canceled, skipping Enter submission.",
            task_id
        );
        session_transcript.clear();
        session_audio_samples.clear();
        return;
    }

    let full_session_text = session_transcript.join(" ");
    let session_samples = std::mem::take(session_audio_samples);
    session_transcript.clear();

    let (audio_enabled, audio_dir, embed_transcript, text_enabled, text_log) = {
        let d = dataset_settings.lock().unwrap();
        (
            d.audio_enabled,
            d.audio_dir.clone(),
            d.embed_transcript,
            d.text_enabled,
            d.log_file.clone(),
        )
    };

    let effective_log: Option<PathBuf> = if text_enabled {
        text_log.or_else(|| log_file.clone())
    } else {
        None
    };

    let effective_target = match target_override.as_deref() {
        Some(t) => Some(t.to_string()),
        None => active_target.lock().ok().and_then(|t| t.clone()),
    };
    let target_str = effective_target.as_deref();

    if !full_session_text.trim().is_empty() {
        let trimmed_session = full_session_text.trim();
        crate::log_info!(
            "[voicy] [worker] Session finished. Broadcasting full transcript ({} chars): \"{}\"",
            trimmed_session.len(),
            trimmed_session
        );

        if audio_enabled && !audio_dir.as_os_str().is_empty() && !session_samples.is_empty() {
            match output::save_audio_sample_with_metadata(
                &session_samples,
                16000,
                trimmed_session,
                &audio_dir,
                embed_transcript,
            ) {
                Ok(saved_path) => {
                    crate::log_info!(
                        "[voicy] [worker] Saved audio dataset sample to: {}",
                        saved_path.display()
                    );
                }
                Err(e) => {
                    crate::log_error!(
                        "[voicy] [worker] Failed to save dataset audio sample: {}",
                        e
                    );
                }
            }
        }

        output::copy_to_clipboard(trimmed_session);

        let skip_stages = pipeline.skip_stages_for_stage(AdapterStage::STT);
        let postprocessed =
            pipeline.postprocess_text(trimmed_session, is_btw, true, &skip_stages);

        is_typing.store(true, Ordering::SeqCst);
        match postprocessed.as_deref() {
            Some(processed) => output::deliver_text_with_options(
                processed,
                is_dictate,
                is_btw,
                true,
                target_str,
                effective_log.as_deref(),
                false,
                true,
            ),
            None => output::deliver_text_with_mode(
                trimmed_session,
                is_dictate,
                is_btw,
                true,
                target_str,
                effective_log.as_deref(),
                false,
            ),
        }
        is_typing.store(false, Ordering::SeqCst);

        let dispatch_text = postprocessed.as_deref().unwrap_or(trimmed_session);
        pipeline.dispatch_text(dispatch_text, is_dictate, is_btw, target_str);
    }

    is_typing.store(true, Ordering::SeqCst);
    output::press_enter_key(is_dictate, target_str);
    is_typing.store(false, Ordering::SeqCst);

    sound::play_delivered_sound();
}

pub(super) fn start_stt_worker(
    #[allow(dead_code)] model_profile: config::ModelProfile,
    audio_settings: config::AudioSettings,
    rx: Receiver<SttWorkerTask>,
    is_transcribing: Arc<AtomicBool>,
    is_typing: Arc<AtomicBool>,
    canceled_task_id: Arc<AtomicU64>,
    active_target: Arc<Mutex<Option<String>>>,
    log_file: Option<PathBuf>,
    dataset_settings: Arc<Mutex<config::DatasetSettings>>,
    pipeline: Arc<PipelineRouter>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        crate::log_info!(
            "[voicy] [worker] Loading Whisper model from {}...",
            model_profile.path.display()
        );
        let mut stt_engine = match stt::create_engine(&model_profile) {
            Ok(engine) => {
                crate::log_info!("[voicy] [worker] STT model loaded successfully!");
                engine
            }
            Err(e) => {
                crate::log_error!("[voicy] [worker] Failed to initialize STT model: {}", e);
                return;
            }
        };

        let mut session_transcript: Vec<String> = Vec::new();
        let mut session_audio_samples: Vec<f32> = Vec::new();

        while let Ok(task) = rx.recv() {
            match task {
                SttWorkerTask::ReloadModel {
                    model_name,
                    model_profile,
                    resp_tx,
                } => {
                    crate::log_info!(
                        "[voicy] [worker] Reloading Whisper model to '{}' from {}...",
                        model_name,
                        model_profile.path.display()
                    );
                    match stt::create_engine(&model_profile) {
                        Ok(engine) => {
                            stt_engine = engine;
                            crate::log_info!(
                                "[voicy] [worker] Whisper model '{}' reloaded successfully!",
                                model_name
                            );
                            let _ = resp_tx.send(Ok(model_name));
                        }
                        Err(e) => {
                            crate::log_error!(
                                "[voicy] [worker] Failed to reload Whisper model '{}': {}",
                                model_name, e
                            );
                            let _ = resp_tx.send(Err(e.to_string()));
                        }
                    }
                }

                SttWorkerTask::TranscribeChunk {
                    samples: raw_samples,
                    task_id,
                } => {
                    transcribe_chunk(
                        &raw_samples,
                        &audio_settings,
                        task_id,
                        &mut stt_engine,
                        &pipeline,
                        &is_transcribing,
                        &canceled_task_id,
                        &mut session_audio_samples,
                        &mut session_transcript,
                    );
                }

                SttWorkerTask::CommitSession {
                    is_dictate,
                    is_btw,
                    target_override,
                    task_id,
                } => {
                    commit_session(
                        is_dictate,
                        is_btw,
                        target_override,
                        task_id,
                        &canceled_task_id,
                        &mut session_transcript,
                        &mut session_audio_samples,
                        &dataset_settings,
                        log_file.clone(),
                        &active_target,
                        &is_typing,
                        &pipeline,
                    );
                }
            }
        }
    })
}
