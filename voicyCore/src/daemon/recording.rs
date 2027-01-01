use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use voicy_protocol::AdapterMsg;

use crate::adapters::interface::ResponseEvent;
use crate::adapters::pipeline::{parse_stt_stream_event, PipelineRouter, SttStreamSender};
use crate::host::{sink, TargetState};
use crate::stt::audio;
use crate::tts::playback::PlaybackService;
use crate::utils::sound;

use super::worker::{SttWorkerTask, WorkerState};

// =============================================================================
// Recording Management
// =============================================================================

pub(super) struct StreamingRecording {
    pub(super) adapter_id: String,
    pub(super) req_id: u64,
    pub(super) sender: SttStreamSender,
    pub(super) writer_thread: Option<std::thread::JoinHandle<()>>,
    pub(super) reader_thread: Option<std::thread::JoinHandle<()>>,
    pub(super) canceled: Arc<AtomicBool>,
    pub(super) finish_deadline: Arc<Mutex<Option<Instant>>>,
    pub(super) is_dictate: bool,
    pub(super) is_btw: bool,
    pub(super) target_override: Option<String>,
}

pub(super) struct RecordingState {
    pub(super) is_dictate: bool,
    pub(super) is_btw: bool,
    pub(super) target_override: Option<String>,
    // <c1:1>
    pub(super) chunk_forwarder_thread: Option<std::thread::JoinHandle<()>>,
    pub(super) streaming: Option<StreamingRecording>,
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
            streaming: None,
        }
    }
}

fn forward_stream_payload(
    payload: &serde_json::Value,
    tx_worker: &mpsc::Sender<SttWorkerTask>,
    task_counter: &AtomicU64,
    is_dictate: bool,
    is_btw: bool,
    target_override: &Option<String>,
) {
    let event = match parse_stt_stream_event(payload) {
        Ok(event) => event,
        Err(err) => {
            crate::log_debug!("[voicy] [stream-stt] Ignoring non-event payload: {}", err);
            return;
        }
    };

    match event.kind.as_str() {
        "commit" => {
            if let Some(text) = event.commit_text() {
                let task_id = task_counter.fetch_add(1, Ordering::SeqCst) + 1;
                let _ = tx_worker.send(SttWorkerTask::StreamingCommit {
                    text,
                    is_dictate,
                    is_btw,
                    target_override: target_override.clone(),
                    task_id,
                });
            }
        }
        "partial" | "eou" | "replace" => {
            crate::log_debug!("[voicy] [stream-stt] {} event: {}", event.kind, payload);
        }
        other => {
            crate::log_debug!(
                "[voicy] [stream-stt] Ignoring event kind '{}': {}",
                other,
                payload
            );
        }
    }
}

pub(super) fn start_recording(
    recorder: &mut audio::AudioRecorder,
    recording_state: &mut RecordingState,
    worker: &WorkerState,
    playback: &PlaybackService,
    pipeline: &PipelineRouter,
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
    playback.pause_playback();
    sink::pause_media();

    if pipeline.stt_supports_streaming() {
        let (chunk_tx, chunk_rx) = mpsc::channel::<Vec<f32>>();
        if let Err(e) = recorder.start_raw_streaming(chunk_tx) {
            sink::resume_media();
            playback.resume_playback();
            crate::log_error!("[voicy] Failed to start raw streaming recording: {}", e);
            let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
            return;
        }

        let active_language = crate::stt::state::SttState::load().active_language;
        let meta = serde_json::json!({
            "stage": "STT",
            "language": active_language,
        });
        let handle = match pipeline.open_stt_stream(Some(meta)) {
            Ok(handle) => handle,
            Err(e) => {
                recorder.cancel();
                sink::resume_media();
                playback.resume_playback();
                crate::log_error!("[voicy] Failed to open streaming STT request: {}", e);
                let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
                return;
            }
        };

        let adapter_id = handle.adapter_id.clone();
        let req_id = handle.req_id;
        let sender = handle.sender();
        let is_dictate = recording_state.is_dictate;
        let is_btw = recording_state.is_btw;
        let target_override = recording_state.target_override.take();
        let canceled = Arc::new(AtomicBool::new(false));
        let finish_deadline: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let _ = worker.tx.send(SttWorkerTask::ResetSession);

        let sender_writer = sender.clone();
        let writer_cancel = Arc::clone(&canceled);
        let writer_thread = std::thread::spawn(move || {
            const TARGET_SAMPLES: usize = 1440; // 90 ms at 16 kHz
            let mut batch: Vec<f32> = Vec::with_capacity(TARGET_SAMPLES);
            while let Ok(frame) = chunk_rx.recv() {
                if writer_cancel.load(Ordering::SeqCst) {
                    break;
                }
                batch.extend_from_slice(&frame);
                if batch.len() >= TARGET_SAMPLES {
                    let _ = sender_writer.send_chunk(&batch);
                    batch.clear();
                }
            }
            if !batch.is_empty() && !writer_cancel.load(Ordering::SeqCst) {
                let _ = sender_writer.send_chunk(&batch);
            }
        });

        let reader_cancel = Arc::clone(&canceled);
        let reader_deadline = Arc::clone(&finish_deadline);
        let tx_worker = worker.tx.clone();
        let tc = Arc::clone(&worker.task_counter);
        let reader_target = target_override.clone();
        let reader_thread = std::thread::spawn(move || {
            let handle = handle;
            loop {
                if reader_cancel.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(deadline) = reader_deadline.lock() {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        crate::log_error!(
                            "[voicy] [stream-stt] Timed out waiting for stream completion"
                        );
                        break;
                    }
                }
                let event = match handle.rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(event) => event,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                match event {
                    ResponseEvent::Chunk(AdapterMsg::ResponseJson { payload, .. }) => {
                        forward_stream_payload(
                            &payload,
                            &tx_worker,
                            &tc,
                            is_dictate,
                            is_btw,
                            &reader_target,
                        );
                    }
                    ResponseEvent::Done(AdapterMsg::ResponseJson { payload, .. }) => {
                        forward_stream_payload(
                            &payload,
                            &tx_worker,
                            &tc,
                            is_dictate,
                            is_btw,
                            &reader_target,
                        );
                        break;
                    }
                    ResponseEvent::Err(e) => {
                        crate::log_error!("[voicy] [stream-stt] Stream error: {}", e);
                        break;
                    }
                    ResponseEvent::Done(other) => {
                        crate::log_debug!("[voicy] [stream-stt] Stream done: {:?}", other);
                        break;
                    }
                    ResponseEvent::Chunk(other) => {
                        crate::log_debug!("[voicy] [stream-stt] Ignoring chunk: {:?}", other);
                    }
                }
            }
        });

        recording_state.streaming = Some(StreamingRecording {
            adapter_id,
            req_id,
            sender,
            writer_thread: Some(writer_thread),
            reader_thread: Some(reader_thread),
            canceled,
            finish_deadline,
            is_dictate,
            is_btw,
            target_override,
        });

        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(500));
            sound::play_start_sound();
        });

        let _ = stream.write_all(b"recording\n");
        return;
    }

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
            playback.resume_playback();
            crate::log_error!("[voicy] Failed to start recording: {}", e);
            let _ = stream.write_all(format!("error: {}\n", e).as_bytes());
        }
    }
}

pub(super) fn stop_recording(
    recorder: &mut audio::AudioRecorder,
    recording_state: &mut RecordingState,
    worker: &WorkerState,
    playback: &PlaybackService,
    stream: &mut std::os::unix::net::UnixStream,
) {
    if recorder.is_recording() {
        crate::log_info!("[voicy] Stop live dictation. Draining speech pipeline...");
        let samples = recorder.stop();
        sink::resume_media();
        playback.resume_playback();

        if let Some(session) = recording_state.streaming.take() {
            if let Some(h) = session.writer_thread {
                let _ = h.join();
            }
            if let Ok(mut deadline) = session.finish_deadline.lock() {
                *deadline = Some(Instant::now() + Duration::from_secs(10));
            }
            if let Err(e) = session.sender.finish() {
                crate::log_error!("[voicy] [stream-stt] Failed to send stream end: {}", e);
            }
            if let Some(h) = session.reader_thread {
                let _ = h.join();
            }
            if !session.canceled.load(Ordering::SeqCst) {
                let tid = worker.task_counter.fetch_add(1, Ordering::SeqCst) + 1;
                let _ = worker.tx.send(SttWorkerTask::StreamingFinalize {
                    is_dictate: session.is_dictate,
                    is_btw: session.is_btw,
                    target_override: session.target_override,
                    samples,
                    task_id: tid,
                });
            }
            let _ = stream.write_all(b"queued\n");
            return;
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
    playback: &PlaybackService,
    pipeline: &PipelineRouter,
    stream: &mut std::os::unix::net::UnixStream,
) {
    if recorder.is_recording() {
        recorder.cancel();
        sink::resume_media();
        playback.resume_playback();
        if let Some(session) = recording_state.streaming.take() {
            session.canceled.store(true, Ordering::SeqCst);
            let current_tid = worker.task_counter.load(Ordering::SeqCst);
            worker.canceled_task_id.store(current_tid, Ordering::SeqCst);
            recording_state.target_override = None;
            let _ = session.sender.cancel();
            if let Some(h) = session.writer_thread {
                let _ = h.join();
            }
            if let Some(h) = session.reader_thread {
                let _ = h.join();
            }
            crate::log_info!(
                "[voicy] [cancel] Active streaming recording canceled and discarded (req {} on '{}').",
                session.req_id,
                session.adapter_id
            );
            let _ = stream.write_all(b"canceled_recording\n");
            return;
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
