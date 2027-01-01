// NOTE: the pipeline is this for the future, arithmetic chunking output > VAD for realtime asr
// #  3 ways, only arithmetic, only vad or both
//      - only arithmetic : current way where it just chunks based on rms energy shii
//      - just vad: so the words type as we speak
//      - both: 30 and rms energy trimmed chunk and the chunk is passed to vad so its not reatime
//      - note the vad configurations needs to be tuned so that model has enough context to make
//      words that mean as a whole sentence

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::Stream;
use rubato::{FastFixedIn, PolynomialDegree, Resampler};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct AudioRecorder {
    is_recording: Arc<AtomicBool>,
    is_canceled: Arc<AtomicBool>,
    stream: Option<Stream>,
    sample_rate: u32,
    silence_threshold: Arc<AtomicU32>,
    pcm_sender: Option<Sender<Vec<f32>>>,
    chunker_handle: Option<std::thread::JoinHandle<()>>,
    raw_session_buffer: Arc<Mutex<Vec<f32>>>,
}

impl AudioRecorder {
    pub fn new(silence_threshold: f32) -> Result<Self, Box<dyn std::error::Error>> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or("No audio input device found")?;

        let config = device.default_input_config()?;
        let sample_rate = config.sample_rate().0;

        Ok(Self {
            is_recording: Arc::new(AtomicBool::new(false)),
            is_canceled: Arc::new(AtomicBool::new(false)),
            stream: None,
            sample_rate,
            silence_threshold: Arc::new(AtomicU32::new(silence_threshold.to_bits())),
            pcm_sender: None,
            chunker_handle: None,
            raw_session_buffer: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub fn start_streaming(
        &mut self,
        chunk_sender: Sender<Vec<f32>>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if self.is_recording.load(Ordering::SeqCst) {
            return Ok(());
        }

        if let Ok(mut buf) = self.raw_session_buffer.lock() {
            buf.clear();
        }

        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or("No audio input device found")?;
        let config = device.default_input_config()?;
        let source_rate = self.sample_rate;
        let silence_threshold = Arc::clone(&self.silence_threshold);

        let (pcm_tx, pcm_rx) = std::sync::mpsc::channel::<Vec<f32>>();
        self.pcm_sender = Some(pcm_tx.clone());

        self.is_recording.store(true, Ordering::SeqCst);
        self.is_canceled.store(false, Ordering::SeqCst);
        let is_canceled_chunker = Arc::clone(&self.is_canceled);

        let raw_session_clone = Arc::clone(&self.raw_session_buffer);

        // Arithmetic Deterministic Chunker thread
        let handle = std::thread::spawn(move || {
            let mut resampler = StreamResampler::new(source_rate);
            let mut active_chunk: Vec<f32> = Vec::with_capacity(16000 * 25);
            let mut trailing_silence_count: usize = 0;

            // Frame size for RMS calculation: 30ms @ 16kHz = 480 samples
            const FRAME_SIZE: usize = 480;
            // Pad silence allowance around words: 200ms = ~6-7 frames
            const SILENCE_PAD_FRAMES: usize = 7;
            // Dispatch target: between 15s (240k samples) and max 24s (384k samples)
            const MIN_CHUNK_DISPATCH_SAMPLES: usize = 16000 * 12; // 12 seconds
            const MAX_CHUNK_SAMPLES: usize = 16000 * 24; // 24 seconds cap

            let mut frame_acc: Vec<f32> = Vec::with_capacity(FRAME_SIZE);

            // Filtered copy of the current frame used only for RMS detection.
            // Raw audio still flows into `frame_acc` / `active_chunk` unchanged.
            let mut filtered_frame: Vec<f32> = Vec::with_capacity(FRAME_SIZE);
            // 80 Hz single-pole high-pass state, carried across frames and blocks.
            let dt = 1.0f32 / 16000.0;
            let rc = 1.0f32 / (2.0 * std::f32::consts::PI * 80.0);
            let high_pass_alpha = rc / (rc + dt);
            let mut hp_prev_x = 0.0f32;
            let mut hp_prev_y = 0.0f32;
            // Pre-emphasis state, carried across frames and blocks.
            const PRE_EMPHASIS_ALPHA: f32 = 0.97;
            let mut pre_prev_x = 0.0f32;

            while let Ok(raw_block) = pcm_rx.recv() {
                // Resample block to 16kHz
                let samples_16k = resampler.process_block(raw_block);

                if samples_16k.is_empty() {
                    continue;
                }

                // Append to raw session recorder
                if let Ok(mut buf) = raw_session_clone.lock() {
                    buf.extend_from_slice(&samples_16k);
                }

                // Process in 30ms frames for silence detection
                for &s in &samples_16k {
                    frame_acc.push(s);

                    // High-pass + pre-emphasis a copy so DC offset and low-frequency
                    // room hum do not count as speech energy. Filter state carries
                    // across frames so there are no per-frame edge transients.
                    let hp = high_pass_alpha * (hp_prev_y + s - hp_prev_x);
                    hp_prev_x = s;
                    hp_prev_y = hp;
                    let emphasized = hp - PRE_EMPHASIS_ALPHA * pre_prev_x;
                    pre_prev_x = hp;
                    filtered_frame.push(emphasized);

                    if frame_acc.len() == FRAME_SIZE {
                        // Calculate RMS energy of this 30ms frame on the filtered copy
                        let sum_sq: f32 = filtered_frame.iter().map(|&x| x * x).sum();
                        let rms = (sum_sq / FRAME_SIZE as f32).sqrt();

                        let threshold = f32::from_bits(silence_threshold.load(Ordering::SeqCst));
                        let is_speech = rms >= threshold;

                        if is_speech {
                            trailing_silence_count = 0;
                            active_chunk.extend_from_slice(&frame_acc);
                        } else {
                            // Silence frame
                            if !active_chunk.is_empty() {
                                trailing_silence_count += 1;
                                // Keep up to 200ms trailing padding to avoid clipping word decay
                                if trailing_silence_count <= SILENCE_PAD_FRAMES {
                                    active_chunk.extend_from_slice(&frame_acc);
                                }
                            }
                        }

                        // Check if we should dispatch the chunk
                        // 1. Natural pause slice: chunk has >= 12s of speech AND silence lasting >= 600ms (20 frames)
                        let natural_pause = active_chunk.len() >= MIN_CHUNK_DISPATCH_SAMPLES
                            && trailing_silence_count >= 20;

                        // 2. Hard safety ceiling: reached 24 seconds of accumulated speech
                        let hard_ceiling = active_chunk.len() >= MAX_CHUNK_SAMPLES;

                        if natural_pause || hard_ceiling {
                            let chunk_to_send = std::mem::replace(
                                &mut active_chunk,
                                Vec::with_capacity(16000 * 25),
                            );
                            if chunk_to_send.len() >= 16000 {
                                // >= 1.0 second of audio
                                let _ = chunk_sender.send(chunk_to_send);
                            }
                            trailing_silence_count = 0;
                        }

                        frame_acc.clear();
                        filtered_frame.clear();
                    }
                }
            }

            // Flush remaining frame
            if !frame_acc.is_empty() && !active_chunk.is_empty() {
                active_chunk.extend_from_slice(&frame_acc);
            }

            // Flush final accumulated chunk only when stopped normally
            if !is_canceled_chunker.load(Ordering::SeqCst) && active_chunk.len() >= 4000 {
                let _ = chunk_sender.send(active_chunk);
            }
        });

        self.chunker_handle = Some(handle);

        let stream = build_input_capture_stream(
            &device,
            &config,
            Arc::clone(&self.is_recording),
            pcm_tx,
        )?;
        stream.play()?;
        self.stream = Some(stream);
        Ok(())
    }

    /// Starts raw 16 kHz mono capture with no VAD/RMS slicing, emitting fixed 30 ms frames.
    pub fn start_raw_streaming(
        &mut self,
        chunk_sender: Sender<Vec<f32>>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if self.is_recording.load(Ordering::SeqCst) {
            return Ok(());
        }

        if let Ok(mut buf) = self.raw_session_buffer.lock() {
            buf.clear();
        }

        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or("No audio input device found")?;
        let config = device.default_input_config()?;
        let source_rate = self.sample_rate;

        let (pcm_tx, pcm_rx) = std::sync::mpsc::channel::<Vec<f32>>();
        self.pcm_sender = Some(pcm_tx.clone());
        self.is_recording.store(true, Ordering::SeqCst);
        self.is_canceled.store(false, Ordering::SeqCst);

        let is_recording_capture = Arc::clone(&self.is_recording);
        let stream = match build_input_capture_stream(
            &device,
            &config,
            is_recording_capture,
            pcm_tx,
        ) {
            Ok(stream) => stream,
            Err(e) => {
                self.is_recording.store(false, Ordering::SeqCst);
                self.pcm_sender = None;
                return Err(e);
            }
        };

        let is_canceled_worker = Arc::clone(&self.is_canceled);
        let raw_session_clone = Arc::clone(&self.raw_session_buffer);
        let handle = std::thread::spawn(move || {
            let mut resampler = StreamResampler::new(source_rate);
            let mut frame_buf: Vec<f32> = Vec::with_capacity(480);
            while let Ok(raw_block) = pcm_rx.recv() {
                let samples_16k = resampler.process_block(raw_block);
                if samples_16k.is_empty() {
                    continue;
                }
                if let Ok(mut buf) = raw_session_clone.lock() {
                    buf.extend_from_slice(&samples_16k);
                }
                for &sample in &samples_16k {
                    frame_buf.push(sample);
                    if frame_buf.len() == 480 {
                        let frame = std::mem::replace(&mut frame_buf, Vec::with_capacity(480));
                        let _ = chunk_sender.send(frame);
                    }
                }
            }
            if !is_canceled_worker.load(Ordering::SeqCst) && !frame_buf.is_empty() {
                let _ = chunk_sender.send(frame_buf);
            }
        });
        self.chunker_handle = Some(handle);

        if let Err(e) = stream.play() {
            self.is_recording.store(false, Ordering::SeqCst);
            self.stream = None;
            self.pcm_sender = None;
            if let Some(handle) = self.chunker_handle.take() {
                let _ = handle.join();
            }
            return Err(e.into());
        }
        self.stream = Some(stream);
        Ok(())
    }

    pub fn stop(&mut self) -> Vec<f32> {
        self.is_recording.store(false, Ordering::SeqCst);
        self.stream = None;
        self.pcm_sender = None;

        if let Some(handle) = self.chunker_handle.take() {
            let _ = handle.join();
        }

        self.raw_session_buffer
            .lock()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default()
    }

    pub fn cancel(&mut self) {
        self.is_canceled.store(true, Ordering::SeqCst);
        self.is_recording.store(false, Ordering::SeqCst);
        self.stream = None;
        self.pcm_sender = None;
        if let Some(handle) = self.chunker_handle.take() {
            let _ = handle.join();
        }
        if let Ok(mut buf) = self.raw_session_buffer.lock() {
            buf.clear();
        }
    }

    pub fn is_recording(&self) -> bool {
        self.is_recording.load(Ordering::SeqCst)
    }

    /// Updates the speech threshold; the running capture loop picks it up immediately.
    pub fn set_silence_threshold(&self, val: f32) {
        self.silence_threshold.store(val.to_bits(), Ordering::SeqCst);
    }

    /// Returns the current speech threshold.
    pub fn get_silence_threshold(&self) -> f32 {
        f32::from_bits(self.silence_threshold.load(Ordering::SeqCst))
    }
}

struct StreamResampler {
    resampler: Option<FastFixedIn<f32>>,
    input_buf: Vec<f32>,
}

impl StreamResampler {
    fn new(source_rate: u32) -> Self {
        let resampler = if source_rate != 16_000 {
            FastFixedIn::<f32>::new(
                16_000_f64 / source_rate as f64,
                2.0,
                PolynomialDegree::Linear,
                1024,
                1,
            )
            .ok()
        } else {
            None
        };
        Self {
            resampler,
            input_buf: Vec::with_capacity(2048),
        }
    }

    fn process_block(&mut self, raw_block: Vec<f32>) -> Vec<f32> {
        let Some(ref mut resampler) = self.resampler else {
            return raw_block;
        };
        self.input_buf.extend_from_slice(&raw_block);
        let mut out = Vec::new();
        while self.input_buf.len() >= 1024 {
            let block = self.input_buf.drain(..1024).collect::<Vec<f32>>();
            if let Ok(res) = resampler.process(&[block], None) {
                if let Some(ch0) = res.first() {
                    out.extend_from_slice(ch0);
                }
            }
        }
        out
    }
}

fn build_input_capture_stream(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    is_recording: Arc<AtomicBool>,
    pcm_tx: Sender<Vec<f32>>,
) -> Result<Stream, Box<dyn std::error::Error>> {
    let channels = config.channels() as usize;
    let stream_config: cpal::StreamConfig = config.clone().into();
    let err_fn = |err| crate::log_error!("Audio stream error: {}", err);

    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &stream_config,
            move |data: &[f32], _| {
                if is_recording.load(Ordering::SeqCst) {
                    let mut block = Vec::with_capacity(data.len() / channels);
                    for chunk in data.chunks(channels) {
                        let mono = chunk.iter().sum::<f32>() / channels as f32;
                        block.push(mono);
                    }
                    let _ = pcm_tx.send(block);
                }
            },
            err_fn,
            None,
        )?,
        cpal::SampleFormat::I16 => device.build_input_stream(
            &stream_config,
            move |data: &[i16], _| {
                if is_recording.load(Ordering::SeqCst) {
                    let mut block = Vec::with_capacity(data.len() / channels);
                    for chunk in data.chunks(channels) {
                        let mono_i16 = chunk.iter().map(|&x| x as f32).sum::<f32>()
                            / channels as f32;
                        block.push(mono_i16 / 32768.0);
                    }
                    let _ = pcm_tx.send(block);
                }
            },
            err_fn,
            None,
        )?,
        cpal::SampleFormat::U16 => device.build_input_stream(
            &stream_config,
            move |data: &[u16], _| {
                if is_recording.load(Ordering::SeqCst) {
                    let mut block = Vec::with_capacity(data.len() / channels);
                    for chunk in data.chunks(channels) {
                        let mono_u16 = chunk.iter().map(|&x| x as f32 - 32768.0).sum::<f32>()
                            / channels as f32;
                        block.push(mono_u16 / 32768.0);
                    }
                    let _ = pcm_tx.send(block);
                }
            },
            err_fn,
            None,
        )?,
        _ => return Err("Unsupported sample format".into()),
    };
    Ok(stream)
}

/// Captures the ambient noise floor and derives a speech threshold from it.
///
/// Records `duration_ms` from the default input, resamples to 16 kHz, applies
/// the same 80 Hz high-pass + 0.97 pre-emphasis used for speech detection,
/// takes the P90 of 30 ms frame RMS values, and returns `(p90 * 2.2)` clamped
/// to a sane 0.008..=0.08 range.
pub fn calibrate_ambient_threshold(
    duration_ms: u64,
) -> Result<f32, Box<dyn std::error::Error>> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or("No audio input device found")?;
    let config = device.default_input_config()?;
    let channels = config.channels() as usize;
    let source_rate = config.sample_rate().0;
    let stream_config: cpal::StreamConfig = config.clone().into();

    let collected: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
    let err_fn = |err| crate::log_error!("[voicy] [calibrate] Audio stream error: {}", err);

    let samples_f32 = Arc::clone(&collected);
    let samples_i16 = Arc::clone(&collected);
    let samples_u16 = Arc::clone(&collected);

    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &stream_config,
            move |data: &[f32], _| {
                if let Ok(mut buf) = samples_f32.lock() {
                    for chunk in data.chunks(channels) {
                        buf.push(chunk.iter().sum::<f32>() / channels as f32);
                    }
                }
            },
            err_fn,
            None,
        )?,
        cpal::SampleFormat::I16 => device.build_input_stream(
            &stream_config,
            move |data: &[i16], _| {
                if let Ok(mut buf) = samples_i16.lock() {
                    for chunk in data.chunks(channels) {
                        let mono = chunk.iter().map(|&x| x as f32).sum::<f32>() / channels as f32;
                        buf.push(mono / 32768.0);
                    }
                }
            },
            err_fn,
            None,
        )?,
        cpal::SampleFormat::U16 => device.build_input_stream(
            &stream_config,
            move |data: &[u16], _| {
                if let Ok(mut buf) = samples_u16.lock() {
                    for chunk in data.chunks(channels) {
                        let mono = chunk
                            .iter()
                            .map(|&x| x as f32 - 32768.0)
                            .sum::<f32>()
                            / channels as f32;
                        buf.push(mono / 32768.0);
                    }
                }
            },
            err_fn,
            None,
        )?,
        _ => return Err("Unsupported sample format".into()),
    };

    stream.play()?;
    std::thread::sleep(Duration::from_millis(duration_ms.max(100)));
    let _ = stream.pause();
    drop(stream);

    let raw = collected
        .lock()
        .map(|mut buf| std::mem::take(&mut *buf))
        .unwrap_or_default();

    if raw.is_empty() {
        return Err("Calibration captured no audio".into());
    }

    let resampled = resample_to_16k(raw, source_rate);

    // High-pass (80 Hz) followed by pre-emphasis (0.97), matching detection.
    let dt = 1.0f32 / 16000.0;
    let rc = 1.0f32 / (2.0 * std::f32::consts::PI * 80.0);
    let high_pass_alpha = rc / (rc + dt);
    let mut hp_prev_x = resampled.first().copied().unwrap_or(0.0);
    let mut hp_prev_y = hp_prev_x;
    let mut pre_prev_x = 0.0f32;

    let mut filtered = Vec::with_capacity(resampled.len());
    for (index, &sample) in resampled.iter().enumerate() {
        let hp = high_pass_alpha * (hp_prev_y + sample - hp_prev_x);
        hp_prev_x = sample;
        hp_prev_y = hp;

        let emphasized = if index == 0 {
            hp
        } else {
            hp - 0.97 * pre_prev_x
        };
        pre_prev_x = hp;
        filtered.push(emphasized);
    }

    const FRAME_SIZE: usize = 480; // 30 ms at 16 kHz
    let mut rms_values: Vec<f32> = filtered
        .chunks_exact(FRAME_SIZE)
        .map(|frame| {
            let sum_sq: f32 = frame.iter().map(|&x| x * x).sum();
            (sum_sq / FRAME_SIZE as f32).sqrt()
        })
        .collect();

    if rms_values.is_empty() {
        return Err("Calibration captured too little audio".into());
    }

    rms_values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p90_index = (((rms_values.len() - 1) as f32) * 0.9).round() as usize;
    let p90 = rms_values[p90_index];

    Ok((p90 * 2.2f32).clamp(0.008, 0.08))
}

fn resample_to_16k(input: Vec<f32>, source_rate: u32) -> Vec<f32> {
    if source_rate == 16000 {
        return input;
    }

    let mut resampler = match FastFixedIn::<f32>::new(
        16000_f64 / source_rate as f64,
        2.0,
        PolynomialDegree::Linear,
        1024,
        1,
    ) {
        Ok(resampler) => resampler,
        Err(_) => return input,
    };

    let mut pending = input;
    let mut out = Vec::new();
    while pending.len() >= 1024 {
        let block = pending.drain(..1024).collect::<Vec<f32>>();
        if let Ok(res) = resampler.process(&[block], None) {
            if let Some(ch0) = res.first() {
                out.extend_from_slice(ch0);
            }
        }
    }
    out
}

