use std::io::Write;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use crate::adapters::pipeline::PipelineRouter;
use crate::host::{sink, TargetState};
use crate::stt::audio;
use crate::tts;
use crate::utils::sound;

use super::worker::{SttWorkerTask, WorkerState};

// =============================================================================
// Recording Management
// =============================================================================

pub(super) struct RecordingState {
    pub(super) is_dictate: bool,
    pub(super) is_btw: bool,
    pub(super) target_override: Option<String>,
    // <c1:1>
    pub(super) chunk_forwarder_thread: Option<std::thread::JoinHandle<()>>,
}

// <question:c1> VAD? i thought vad was removed or defered for later?
// <c1:10>
impl RecordingState {
    pub(super) fn new() -> Self {
        Self {
            is_dictate: false,
            is_btw: false,
            target_override: None,
            chunk_forwarder_thread: None,
        }
    }
}

pub(super) fn start_recording(
    recorder: &mut audio::AudioRecorder,
    recording_state: &mut RecordingState,
    worker: &WorkerState,
    tts_manager: &Option<Arc<dyn tts::TtsEngine>>,
    stream: &mut std::os::unix::net::UnixStream,
) {
    if recorder.is_recording() {
        let _ = stream.write_all(b"already_recording\n");
        return;
    }

    crate::log_info!(
        "[voicy] Start live dictation recording (dictate={}, btw={}, target={:?})...",
        recording_state.is_dictate, recording_state.is_btw, recording_state.target_override
    );
    if let Some(ref tts) = tts_manager {
        tts.pause_playback();
    }
    sink::pause_media();

    let (chunk_tx, chunk_rx) = mpsc::channel::<Vec<f32>>();
    match recorder.start_streaming(chunk_tx) {
        Ok(_) => {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(500));
                sound::play_start_sound();
            });

            let tx_worker = worker.tx.clone();
            let tc = Arc::clone(&worker.task_counter);

            // <c1:9>
            recording_state.chunk_forwarder_thread = Some(std::thread::spawn(move || {
                while let Ok(chunk) = chunk_rx.recv() {
                    let tid = tc.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = tx_worker.send(SttWorkerTask::TranscribeChunk {
                        samples: chunk,
                        task_id: tid,
                    });
                }
            }));

            let _ = stream.write_all(b"recording\n");
        }
        Err(e) => {
            sink::resume_media();
            if let Some(ref tts) = tts_manager {
                tts.resume_playback();
            }
            crate::log_error!("[voicy] Failed to start recording: {}", e);
            let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
        }
    }
}

pub(super) fn stop_recording(
    recorder: &mut audio::AudioRecorder,
    recording_state: &mut RecordingState,
    worker: &WorkerState,
    tts_manager: &Option<Arc<dyn tts::TtsEngine>>,
    stream: &mut std::os::unix::net::UnixStream,
) {
    if recorder.is_recording() {
        crate::log_info!("[voicy] Stop live dictation. Draining speech pipeline...");
        let _samples = recorder.stop();
        sink::resume_media();
        if let Some(ref tts) = tts_manager {
            tts.resume_playback();
        }

        // <c1:3>
        if let Some(h) = recording_state.chunk_forwarder_thread.take() {
            let _ = h.join();
        }

        let tid = worker.task_counter.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = worker.tx.send(SttWorkerTask::CommitSession {
            is_dictate: recording_state.is_dictate,
            is_btw: recording_state.is_btw,
            target_override: recording_state.target_override.take(),
            task_id: tid,
        });

        let _ = stream.write_all(b"queued\n");
    } else {
        let _ = stream.write_all(b"idle\n");
    }
}

pub(super) fn cancel_recording(
    recorder: &mut audio::AudioRecorder,
    recording_state: &mut RecordingState,
    worker: &WorkerState,
    tts_manager: &Option<Arc<dyn tts::TtsEngine>>,
    pipeline: &PipelineRouter,
    stream: &mut std::os::unix::net::UnixStream,
) {
    if recorder.is_recording() {
        recorder.cancel();
        sink::resume_media();
        if let Some(ref tts) = tts_manager {
            tts.resume_playback();
        }
        // <c1:3>
        if let Some(h) = recording_state.chunk_forwarder_thread.take() {
            let _ = h.join();
        }
        let current_tid = worker.task_counter.load(Ordering::SeqCst);
        worker.canceled_task_id.store(current_tid, Ordering::SeqCst);
        pipeline.cancel_stt();
        crate::log_info!("[voicy] [cancel] Top of stack: Active recording canceled and discarded.");
        let _ = stream.write_all(b"canceled_recording\n");
    } else if worker.is_transcribing.load(Ordering::SeqCst) {
        let current_tid = worker.task_counter.load(Ordering::SeqCst);
        worker.canceled_task_id.store(current_tid, Ordering::SeqCst);
        pipeline.cancel_stt();
        crate::log_info!(
            "[voicy] [cancel] In-flight transcription task #{} marked canceled and output suppressed.",
            current_tid
        );
        let _ = stream.write_all(b"canceled_transcription\n");
    } else {
        let _ = stream.write_all(b"idle\n");
    }
}

// <question:19> could you explain this function
pub(super) fn resolve_recording_slot(
    slot_opt: Option<u8>,
    stream: &mut std::os::unix::net::UnixStream,
) -> Option<Option<String>> {
    if let Some(slot) = slot_opt {
        let state = TargetState::load();
        if state.get_slot(slot).is_none() {
            let msg = format!("There are no targets attached to target {}.", slot);
            crate::log_info!("[voicy] {}", msg);
            sound::play_rejected_sound();
            let _ = stream.write_all(format!("error: {}\n", msg).as_bytes());
            let _ = stream.flush();
            return None;
        }
        Some(state.get_slot(slot).cloned())
    } else {
        Some(None)
    }
}
