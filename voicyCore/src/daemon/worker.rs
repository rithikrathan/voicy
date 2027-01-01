use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use crate::adapters::pipeline::PipelineRouter;
use crate::config;
use crate::host::output;
use crate::stt::preprocess;
use crate::utils::mutex::MutexExt;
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
    ResetSession,
    StreamingCommit {
        text: String,
        is_dictate: bool,
        is_btw: bool,
        target_override: Option<String>,
        task_id: u64,
    },
    StreamingFinalize {
        is_dictate: bool,
        is_btw: bool,
        target_override: Option<String>,
        samples: Vec<f32>,
        task_id: u64,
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
            None => Err("No active primary STT adapter available".to_string()),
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
        let d = dataset_settings.lock_recover();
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
        None => active_target.lock_recover().clone(),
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

fn effective_log_file(
    dataset_settings: &Arc<Mutex<config::DatasetSettings>>,
    log_file: &Option<PathBuf>,
) -> Option<PathBuf> {
    let (text_enabled, text_log) = {
        let d = dataset_settings.lock_recover();
        (d.text_enabled, d.log_file.clone())
    };
    if text_enabled {
        text_log.or_else(|| log_file.clone())
    } else {
        None
    }
}

fn resolve_delivery_target(
    target_override: &Option<String>,
    active_target: &Arc<Mutex<Option<String>>>,
) -> Option<String> {
    match target_override.as_deref() {
        Some(t) => Some(t.to_string()),
        None => active_target.lock_recover().clone(),
    }
}

fn streaming_commit(
    text: String,
    is_dictate: bool,
    is_btw: bool,
    target_override: Option<String>,
    task_id: u64,
    canceled_task_id: &Arc<AtomicU64>,
    session_transcript: &mut Vec<String>,
    stream_delivered_any: &mut bool,
    dataset_settings: &Arc<Mutex<config::DatasetSettings>>,
    log_file: Option<PathBuf>,
    active_target: &Arc<Mutex<Option<String>>>,
    is_typing: &Arc<AtomicBool>,
    pipeline: &Arc<PipelineRouter>,
) {
    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
        crate::log_info!(
            "[voicy] [worker] Streaming commit task #{} canceled, skipping delivery.",
            task_id
        );
        return;
    }

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    session_transcript.push(trimmed.to_string());

    let is_first = !*stream_delivered_any;
    let skip_stages = pipeline.skip_stages_for_stage(AdapterStage::STT);
    let postprocessed = pipeline.postprocess_text(trimmed, is_btw, is_first, &skip_stages);
    let base_text = if is_btw {
        if is_first {
            format!("/btw {}", trimmed)
        } else {
            trimmed.to_string()
        }
    } else {
        postprocessed
            .as_deref()
            .unwrap_or(trimmed)
            .to_string()
    };
    let deliver_text = if is_first {
        base_text
    } else {
        format!(" {}", base_text)
    };

    let effective_log = effective_log_file(dataset_settings, &log_file);
    let effective_target = resolve_delivery_target(&target_override, active_target);
    let target_str = effective_target.as_deref();

    is_typing.store(true, Ordering::SeqCst);
    output::deliver_text_with_options(
        &deliver_text,
        is_dictate,
        false,
        true,
        target_str,
        effective_log.as_deref(),
        false,
        true,
    );
    is_typing.store(false, Ordering::SeqCst);
    *stream_delivered_any = true;

    crate::log_info!("[voicy] [worker] Streaming commit delivered: \"{}\"", trimmed);
}

fn streaming_finalize(
    is_dictate: bool,
    is_btw: bool,
    target_override: Option<String>,
    samples: Vec<f32>,
    task_id: u64,
    canceled_task_id: &Arc<AtomicU64>,
    session_transcript: &mut Vec<String>,
    stream_delivered_any: &mut bool,
    dataset_settings: &Arc<Mutex<config::DatasetSettings>>,
    active_target: &Arc<Mutex<Option<String>>>,
    is_typing: &Arc<AtomicBool>,
    pipeline: &Arc<PipelineRouter>,
) {
    if task_id <= canceled_task_id.load(Ordering::SeqCst) {
        crate::log_info!(
            "[voicy] [worker] Streaming finalize task #{} canceled, skipping submit.",
            task_id
        );
        session_transcript.clear();
        *stream_delivered_any = false;
        return;
    }

    let full_session_text = session_transcript.join(" ");
    session_transcript.clear();
    *stream_delivered_any = false;
    let trimmed_session = full_session_text.trim().to_string();
    let (audio_enabled, audio_dir, embed_transcript) = {
        let d = dataset_settings.lock_recover();
        (
            d.audio_enabled,
            d.audio_dir.clone(),
            d.embed_transcript,
        )
    };
    let effective_target = resolve_delivery_target(&target_override, active_target);
    let target_str = effective_target.as_deref();

    if !trimmed_session.is_empty() {
        crate::log_info!(
            "[voicy] [worker] Streaming session finished ({} chars): \"{}\"",
            trimmed_session.len(),
            trimmed_session
        );

        if audio_enabled && !audio_dir.as_os_str().is_empty() && !samples.is_empty() {
            match output::save_audio_sample_with_metadata(
                &samples,
                16000,
                &trimmed_session,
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

        output::copy_to_clipboard(&trimmed_session);
        pipeline.dispatch_text(&trimmed_session, is_dictate, is_btw, target_str);
    }

    is_typing.store(true, Ordering::SeqCst);
    output::press_enter_key(is_dictate, target_str);
    is_typing.store(false, Ordering::SeqCst);

    sound::play_delivered_sound();
}

pub(super) fn start_stt_worker(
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
        let mut session_transcript: Vec<String> = Vec::new();
        let mut session_audio_samples: Vec<f32> = Vec::new();
        let mut stream_delivered_any = false;

        while let Ok(task) = rx.recv() {
            match task {
                SttWorkerTask::TranscribeChunk {
                    samples: raw_samples,
                    task_id,
                } => {
                    transcribe_chunk(
                        &raw_samples,
                        &audio_settings,
                        task_id,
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

                SttWorkerTask::ResetSession => {
                    session_transcript.clear();
                    session_audio_samples.clear();
                    stream_delivered_any = false;
                }

                SttWorkerTask::StreamingCommit {
                    text,
                    is_dictate,
                    is_btw,
                    target_override,
                    task_id,
                } => {
                    streaming_commit(
                        text,
                        is_dictate,
                        is_btw,
                        target_override,
                        task_id,
                        &canceled_task_id,
                        &mut session_transcript,
                        &mut stream_delivered_any,
                        &dataset_settings,
                        log_file.clone(),
                        &active_target,
                        &is_typing,
                        &pipeline,
                    );
                }

                SttWorkerTask::StreamingFinalize {
                    is_dictate,
                    is_btw,
                    target_override,
                    samples,
                    task_id,
                } => {
                    streaming_finalize(
                        is_dictate,
                        is_btw,
                        target_override,
                        samples,
                        task_id,
                        &canceled_task_id,
                        &mut session_transcript,
                        &mut stream_delivered_any,
                        &dataset_settings,
                        &active_target,
                        &is_typing,
                        &pipeline,
                    );
                }
            }
        }
    })
}
