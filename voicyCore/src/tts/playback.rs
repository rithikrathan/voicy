//! Shared rodio-based playback service for queued and streaming TTS audio.

use crate::host::sink::{pause_media, resume_media};
use rodio::{OutputStream, Sink};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PLAYBACK_POLL_INTERVAL: Duration = Duration::from_millis(40);
const STREAM_CHUNK_TIMEOUT: Duration = Duration::from_millis(40);

enum AudioChunk {
    Samples { samples: Vec<f32>, sample_rate: u32 },
    End,
}

enum PlaybackJob {
    Buffer {
        id: u64,
        samples: Vec<f32>,
        sample_rate: u32,
        volume: Option<f32>,
    },
    Stream {
        id: u64,
        volume: Option<f32>,
        chunk_rx: Receiver<AudioChunk>,
        completion_tx: Option<Sender<()>>,
    },
}

impl PlaybackJob {
    fn id(&self) -> u64 {
        match self {
            PlaybackJob::Buffer { id, .. } | PlaybackJob::Stream { id, .. } => *id,
        }
    }

    fn stream_completion_tx(&self) -> Option<Sender<()>> {
        match self {
            PlaybackJob::Stream { completion_tx, .. } => completion_tx.clone(),
            PlaybackJob::Buffer { .. } => None,
        }
    }
}

/// Guarantees a stream playback completion signal is sent exactly once on every exit path.
struct CompletionNotifier {
    tx: Option<Sender<()>>,
}

impl CompletionNotifier {
    fn new(tx: Option<Sender<()>>) -> Self {
        Self { tx }
    }

    fn notify(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for CompletionNotifier {
    fn drop(&mut self) {
        self.notify();
    }
}

/// Producer handle for a streaming playback job.
pub struct StreamPlaybackHandle {
    tx: Sender<AudioChunk>,
    finished: AtomicBool,
}

impl StreamPlaybackHandle {
    pub fn push_chunk(&self, samples: Vec<f32>, sample_rate: u32) {
        if self.finished.load(Ordering::SeqCst) || samples.is_empty() {
            return;
        }
        let _ = self.tx.send(AudioChunk::Samples {
            samples,
            sample_rate,
        });
    }

    pub fn finish(&self) {
        if !self.finished.swap(true, Ordering::SeqCst) {
            let _ = self.tx.send(AudioChunk::End);
        }
    }
}

impl Drop for StreamPlaybackHandle {
    fn drop(&mut self) {
        self.finish();
    }
}

struct PlaybackInner {
    current_sink: Arc<Mutex<Option<Arc<Sink>>>>,
    is_speaking: Arc<AtomicBool>,
    is_paused: Arc<AtomicBool>,
    job_counter: Arc<AtomicU64>,
    cancelled_before_id: Arc<AtomicU64>,
    active_job_id: Arc<AtomicU64>,
    stopped_job_id: Arc<AtomicU64>,
    playback_tx: Sender<PlaybackJob>,
}

/// Cloneable playback service owning the audio output thread.
#[derive(Clone)]
pub struct PlaybackService {
    inner: Arc<PlaybackInner>,
}

impl PlaybackService {
    pub fn new() -> Self {
        let current_sink = Arc::new(Mutex::new(None));
        let is_speaking = Arc::new(AtomicBool::new(false));
        let is_paused = Arc::new(AtomicBool::new(false));
        let job_counter = Arc::new(AtomicU64::new(0));
        let cancelled_before_id = Arc::new(AtomicU64::new(0));
        let active_job_id = Arc::new(AtomicU64::new(0));
        let stopped_job_id = Arc::new(AtomicU64::new(0));

        let (playback_tx, playback_rx): (Sender<PlaybackJob>, Receiver<PlaybackJob>) =
            mpsc::channel();

        let cs_clone = Arc::clone(&current_sink);
        let isp_clone = Arc::clone(&is_speaking);
        let is_paused_clone = Arc::clone(&is_paused);
        let cancel_play_clone = Arc::clone(&cancelled_before_id);
        let active_clone = Arc::clone(&active_job_id);
        let stopped_clone = Arc::clone(&stopped_job_id);

        let _ = std::thread::Builder::new()
            .name("tts-playback".to_string())
            .spawn(move || {
                let (_stream, stream_handle) = match OutputStream::try_default() {
                    Ok(res) => res,
                    Err(e) => {
                        crate::log_error!(
                            "[voicy] [tts] Fatal: Could not open default audio output stream: {}",
                            e
                        );
                        while let Ok(job) = playback_rx.recv() {
                            if let Some(tx) = job.stream_completion_tx() {
                                let _ = tx.send(());
                            }
                        }
                        return;
                    }
                };

                let mut media_is_paused = false;

                loop {
                    if is_paused_clone.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }

                    let job = match playback_rx.recv_timeout(Duration::from_millis(300)) {
                        Ok(j) => j,
                        Err(RecvTimeoutError::Timeout) => {
                            if media_is_paused && !is_paused_clone.load(Ordering::SeqCst) {
                                resume_media();
                                media_is_paused = false;
                            }
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    };

                    let id = job.id();
                    if is_job_cancelled(
                        id,
                        cancel_play_clone.load(Ordering::SeqCst),
                        stopped_clone.load(Ordering::SeqCst),
                    ) {
                        crate::log_info!(
                            "[voicy] [tts] Discarding queued playback for job #{}.",
                            id
                        );
                        if let Some(tx) = job.stream_completion_tx() {
                            let _ = tx.send(());
                        }
                        continue;
                    }

                    // Wait for pause to clear, but still complete cancelled/stopped streams.
                    let mut cancelled_while_paused = false;
                    while is_paused_clone.load(Ordering::SeqCst) {
                        if is_job_cancelled(
                            id,
                            cancel_play_clone.load(Ordering::SeqCst),
                            stopped_clone.load(Ordering::SeqCst),
                        ) {
                            cancelled_while_paused = true;
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    if cancelled_while_paused {
                        crate::log_info!(
                            "[voicy] [tts] Discarding paused playback for job #{}.",
                            id
                        );
                        if let Some(tx) = job.stream_completion_tx() {
                            let _ = tx.send(());
                        }
                        continue;
                    }

                    isp_clone.store(true, Ordering::SeqCst);
                    active_clone.store(id, Ordering::SeqCst);

                    match job {
                        PlaybackJob::Buffer {
                            id,
                            samples,
                            sample_rate,
                            volume,
                        } => {
                            crate::log_info!(
                                "[voicy] [tts] Playing job #{} ({} samples, {}Hz)...",
                                id,
                                samples.len(),
                                sample_rate
                            );

                            let sink = match Sink::try_new(&stream_handle) {
                                Ok(s) => Arc::new(s),
                                Err(e) => {
                                    crate::log_error!(
                                        "[voicy] [tts] Could not create rodio Sink: {}",
                                        e
                                    );
                                    active_clone.store(0, Ordering::SeqCst);
                                    isp_clone.store(false, Ordering::SeqCst);
                                    continue;
                                }
                            };

                            if let Some(vol) = volume {
                                sink.set_volume(vol);
                            }

                            {
                                let mut guard =
                                    cs_clone.lock().unwrap_or_else(|e| e.into_inner());
                                *guard = Some(Arc::clone(&sink));
                            }

                            if !samples.is_empty() {
                                if !media_is_paused {
                                    pause_media();
                                    media_is_paused = true;
                                    crate::utils::sound::play_tts_start_sound();
                                }
                                let padded = prepend_silence(samples, sample_rate);
                                let source =
                                    rodio::buffer::SamplesBuffer::new(1, sample_rate, padded);
                                sink.append(source);
                            }

                            while !sink.empty() {
                                if is_job_cancelled(
                                    id,
                                    cancel_play_clone.load(Ordering::SeqCst),
                                    stopped_clone.load(Ordering::SeqCst),
                                ) {
                                    sink.stop();
                                    break;
                                }
                                if is_paused_clone.load(Ordering::SeqCst) {
                                    if !sink.is_paused() {
                                        sink.pause();
                                    }
                                } else if sink.is_paused() {
                                    sink.play();
                                }
                                std::thread::sleep(PLAYBACK_POLL_INTERVAL);
                            }
                        }
                        PlaybackJob::Stream {
                            id,
                            volume,
                            chunk_rx,
                            completion_tx,
                        } => {
                            let mut notifier = CompletionNotifier::new(completion_tx);

                            let sink = match Sink::try_new(&stream_handle) {
                                Ok(s) => Arc::new(s),
                                Err(e) => {
                                    crate::log_error!(
                                        "[voicy] [tts] Could not create rodio Sink for stream #{}: {}",
                                        id,
                                        e
                                    );
                                    active_clone.store(0, Ordering::SeqCst);
                                    isp_clone.store(false, Ordering::SeqCst);
                                    notifier.notify();
                                    continue;
                                }
                            };

                            if let Some(vol) = volume {
                                sink.set_volume(vol);
                            }

                            {
                                let mut guard =
                                    cs_clone.lock().unwrap_or_else(|e| e.into_inner());
                                *guard = Some(Arc::clone(&sink));
                            }

                            crate::log_info!(
                                "[voicy] [tts] Streaming job #{}...",
                                id
                            );

                            let mut padded = false;
                            let mut ended = false;
                            loop {
                                if is_job_cancelled(
                                    id,
                                    cancel_play_clone.load(Ordering::SeqCst),
                                    stopped_clone.load(Ordering::SeqCst),
                                ) {
                                    crate::log_info!(
                                        "[voicy] [tts] Stopped/cancelled stream #{}.",
                                        id
                                    );
                                    sink.stop();
                                    break;
                                }
                                if is_paused_clone.load(Ordering::SeqCst) {
                                    if !sink.is_paused() {
                                        sink.pause();
                                    }
                                } else if sink.is_paused() {
                                    sink.play();
                                }

                                match chunk_rx.recv_timeout(STREAM_CHUNK_TIMEOUT) {
                                    Ok(AudioChunk::Samples {
                                        samples,
                                        sample_rate,
                                    }) => {
                                        if samples.is_empty() {
                                            continue;
                                        }
                                        if !media_is_paused {
                                            pause_media();
                                            media_is_paused = true;
                                            crate::utils::sound::play_tts_start_sound();
                                        }
                                        let samples = if padded {
                                            samples
                                        } else {
                                            padded = true;
                                            prepend_silence(samples, sample_rate)
                                        };
                                        let source =
                                            rodio::buffer::SamplesBuffer::new(1, sample_rate, samples);
                                        sink.append(source);
                                    }
                                    Ok(AudioChunk::End) | Err(RecvTimeoutError::Disconnected) => {
                                        ended = true;
                                        break;
                                    }
                                    Err(RecvTimeoutError::Timeout) => {}
                                }
                            }

                            if ended {
                                while !sink.empty() {
                                    if is_job_cancelled(
                                        id,
                                        cancel_play_clone.load(Ordering::SeqCst),
                                        stopped_clone.load(Ordering::SeqCst),
                                    ) {
                                        sink.stop();
                                        break;
                                    }
                                    if is_paused_clone.load(Ordering::SeqCst) {
                                        if !sink.is_paused() {
                                            sink.pause();
                                        }
                                    } else if sink.is_paused() {
                                        sink.play();
                                    }
                                    std::thread::sleep(PLAYBACK_POLL_INTERVAL);
                                }
                            }

                            notifier.notify();
                        }
                    }

                    {
                        let mut guard = cs_clone.lock().unwrap_or_else(|e| e.into_inner());
                        *guard = None;
                    }
                    active_clone.store(0, Ordering::SeqCst);
                    isp_clone.store(false, Ordering::SeqCst);
                    crate::log_info!("[voicy] [tts] Finished playback for job #{}.", id);
                }

                if media_is_paused {
                    resume_media();
                }
            });

        Self {
            inner: Arc::new(PlaybackInner {
                current_sink,
                is_speaking,
                is_paused,
                job_counter,
                cancelled_before_id,
                active_job_id,
                stopped_job_id,
                playback_tx,
            }),
        }
    }

    pub fn next_job_id(&self) -> u64 {
        self.inner.job_counter.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn active_job_id(&self) -> u64 {
        self.inner.active_job_id.load(Ordering::SeqCst)
    }

    pub fn enqueue_pcm(&self, id: u64, samples: Vec<f32>, sample_rate: u32, volume: Option<f32>) {
        let _ = self.inner.playback_tx.send(PlaybackJob::Buffer {
            id,
            samples,
            sample_rate,
            volume,
        });
    }

    pub fn begin_stream(
        &self,
        id: u64,
        volume: Option<f32>,
        completion_tx: Option<Sender<()>>,
    ) -> StreamPlaybackHandle {
        let (tx, chunk_rx) = mpsc::channel();
        let failure_tx = completion_tx.clone();
        let job = PlaybackJob::Stream {
            id,
            volume,
            chunk_rx,
            completion_tx,
        };
        if self.inner.playback_tx.send(job).is_err() {
            if let Some(completion_tx) = failure_tx {
                let _ = completion_tx.send(());
            }
        }
        StreamPlaybackHandle {
            tx,
            finished: AtomicBool::new(false),
        }
    }

    pub fn pause_playback(&self) {
        self.inner.is_paused.store(true, Ordering::SeqCst);
        let guard = self
            .inner
            .current_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref sink) = *guard {
            sink.pause();
        }
    }

    pub fn resume_playback(&self) {
        self.inner.is_paused.store(false, Ordering::SeqCst);
        let guard = self
            .inner
            .current_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref sink) = *guard {
            sink.play();
        }
    }

    pub fn stop_current(&self) {
        let active = self.inner.active_job_id.load(Ordering::SeqCst);
        self.inner.stopped_job_id.store(active, Ordering::SeqCst);
        let mut guard = self
            .inner
            .current_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(sink) = guard.take() {
            sink.stop();
        }
        self.inner.is_speaking.store(false, Ordering::SeqCst);
    }

    pub fn queue_free(&self) {
        let latest_id = self.inner.job_counter.load(Ordering::SeqCst);
        self.inner
            .cancelled_before_id
            .store(latest_id, Ordering::SeqCst);
        let active = self.inner.active_job_id.load(Ordering::SeqCst);
        if active != 0 {
            self.inner.stopped_job_id.store(active, Ordering::SeqCst);
        }

        let mut guard = self
            .inner
            .current_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(sink) = guard.take() {
            sink.stop();
        }
        self.inner.is_speaking.store(false, Ordering::SeqCst);
        crate::log_info!(
            "[voicy] [tts] Cancelled and cleared all TTS jobs up to #{}.",
            latest_id
        );
    }

    /// Cancels jobs up to and including `id`, stopping it immediately if active.
    pub fn cancel_job(&self, id: u64) {
        self.inner
            .cancelled_before_id
            .fetch_max(id, Ordering::SeqCst);
        if self.inner.active_job_id.load(Ordering::SeqCst) == id {
            self.stop_current();
        }
    }

    pub fn is_speaking(&self) -> bool {
        self.inner.is_speaking.load(Ordering::SeqCst)
    }

    pub fn is_cancelled(&self, id: u64) -> bool {
        is_job_cancelled(
            id,
            self.inner.cancelled_before_id.load(Ordering::SeqCst),
            self.inner.stopped_job_id.load(Ordering::SeqCst),
        )
    }

    pub fn cancelled_before_id(&self) -> u64 {
        self.inner.cancelled_before_id.load(Ordering::SeqCst)
    }
}

impl Default for PlaybackService {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn prepend_silence(samples: Vec<f32>, sample_rate: u32) -> Vec<f32> {
    let silence_samples = (sample_rate as f32 * 0.35) as usize;
    let mut padded = Vec::with_capacity(silence_samples + samples.len());
    padded.resize(silence_samples, 0.0f32);
    padded.extend(samples);
    padded
}

fn is_job_cancelled(id: u64, cancelled_before_id: u64, stopped_job_id: u64) -> bool {
    id <= cancelled_before_id || (stopped_job_id != 0 && stopped_job_id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn prepend_silence_pads_350ms() {
        let samples = vec![0.25f32, -0.5, 0.75];
        let padded = prepend_silence(samples.clone(), 16_000);
        let expected_silence = (16_000.0f32 * 0.35) as usize;
        assert_eq!(padded.len(), expected_silence + samples.len());
        assert!(padded[..expected_silence].iter().all(|&s| s == 0.0));
        assert_eq!(&padded[expected_silence..], samples.as_slice());
    }

    #[test]
    fn stream_cancel_and_stop_state() {
        assert!(is_job_cancelled(3, 5, 0));
        assert!(is_job_cancelled(5, 5, 0));
        assert!(!is_job_cancelled(6, 5, 0));
        assert!(is_job_cancelled(7, 0, 7));
        assert!(!is_job_cancelled(8, 0, 7));
        assert!(!is_job_cancelled(1, 0, 0));
    }

    #[test]
    fn stream_handle_sends_chunks_then_end_and_drop_disconnects() {
        let (tx, rx) = channel();
        let handle = StreamPlaybackHandle {
            tx,
            finished: AtomicBool::new(false),
        };
        handle.push_chunk(Vec::new(), 16_000);
        handle.push_chunk(vec![0.5], 16_000);
        match rx.recv_timeout(Duration::from_millis(100)).unwrap() {
            AudioChunk::Samples {
                samples,
                sample_rate,
            } => {
                assert_eq!(samples, vec![0.5]);
                assert_eq!(sample_rate, 16_000);
            }
            AudioChunk::End => panic!("expected samples chunk"),
        }
        drop(handle);
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(100)).unwrap(),
            AudioChunk::End
        ));
    }
}
