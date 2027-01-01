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

use crate::utils::mutex::MutexExt;

/// Turns a continuous 16 kHz mono PCM stream into chunks/frames for STT.
pub(crate) trait AudioSegmenter: Send {
    fn push(&mut self, samples_16k: &[f32], out: &mut Vec<Vec<f32>>);
    fn finish(&mut self, canceled: bool, out: &mut Vec<Vec<f32>>);
}

/// Zero-slicing passthrough that emits fixed-size frames (default 30 ms / 480 samples).
pub(crate) struct FramePassthroughSegmenter {
    frame_size: usize,
    frame_buf: Vec<f32>,
}

impl FramePassthroughSegmenter {
    pub(crate) fn new(frame_size: usize) -> Self {
        Self {
            frame_size: frame_size.max(1),
            frame_buf: Vec::with_capacity(frame_size.max(1)),
        }
    }
}

impl AudioSegmenter for FramePassthroughSegmenter {
    fn push(&mut self, samples_16k: &[f32], out: &mut Vec<Vec<f32>>) {
        for &sample in samples_16k {
            self.frame_buf.push(sample);
            if self.frame_buf.len() == self.frame_size {
                let frame =
                    std::mem::replace(&mut self.frame_buf, Vec::with_capacity(self.frame_size));
                out.push(frame);
            }
        }
    }

    fn finish(&mut self, canceled: bool, out: &mut Vec<Vec<f32>>) {
        if !canceled && !self.frame_buf.is_empty() {
            out.push(std::mem::take(&mut self.frame_buf));
        } else {
            self.frame_buf.clear();
        }
    }
}

/// Tunable parameters for the energy-valley chunker.
///
/// Defaults match the legacy hardcoded constants in `start_streaming()`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SegmenterConfig {
    pub(crate) frame_size: usize,
    pub(crate) silence_pad_frames: usize,
    pub(crate) min_chunk_dispatch_samples: usize,
    pub(crate) max_chunk_samples: usize,
    pub(crate) min_flush_samples: usize,
    pub(crate) pause_frames_to_dispatch: usize,
    pub(crate) enable_high_pass: bool,
    pub(crate) pre_emphasis_alpha: f32,
    pub(crate) enable_peak_norm: bool,
}

impl Default for SegmenterConfig {
    fn default() -> Self {
        Self {
            // Frame size for RMS calculation: 30ms @ 16kHz = 480 samples
            frame_size: 480,
            // Pad silence allowance around words: 200ms = ~6-7 frames
            silence_pad_frames: 7,
            // Dispatch target: between 12s and max 24s
            min_chunk_dispatch_samples: 16000 * 12,
            max_chunk_samples: 16000 * 24,
            min_flush_samples: 4000,
            // Natural pause slice: silence lasting >= 600ms (20 frames)
            pause_frames_to_dispatch: 20,
            enable_high_pass: true,
            pre_emphasis_alpha: 0.97,
            enable_peak_norm: false,
        }
    }
}

/// RMS energy-valley chunker with optional 80 Hz high-pass, pre-emphasis, and peak normalization.
pub(crate) struct EnergyValleySegmenter {
    cfg: SegmenterConfig,
    silence_threshold: Arc<AtomicU32>,
    active_chunk: Vec<f32>,
    trailing_silence_count: usize,
    frame_acc: Vec<f32>,
    filtered_frame: Vec<f32>,
    high_pass_alpha: f32,
    hp_prev_x: f32,
    hp_prev_y: f32,
    pre_prev_x: f32,
}

impl EnergyValleySegmenter {
    pub(crate) fn new(cfg: SegmenterConfig, silence_threshold: Arc<AtomicU32>) -> Self {
        let dt = 1.0f32 / 16000.0;
        let rc = 1.0f32 / (2.0 * std::f32::consts::PI * 80.0);
        Self {
            cfg,
            silence_threshold,
            active_chunk: Vec::with_capacity(cfg.max_chunk_samples + 16000),
            trailing_silence_count: 0,
            frame_acc: Vec::with_capacity(cfg.frame_size),
            filtered_frame: Vec::with_capacity(cfg.frame_size),
            high_pass_alpha: rc / (rc + dt),
            hp_prev_x: 0.0,
            hp_prev_y: 0.0,
            pre_prev_x: 0.0,
        }
    }

    fn finalize_chunk(&self, mut chunk: Vec<f32>) -> Vec<f32> {
        if self.cfg.enable_peak_norm {
            let peak = chunk
                .iter()
                .fold(0.0f32, |acc, &s| acc.max(s.abs()));
            if peak > 1e-6 {
                let gain = 0.95 / peak;
                for s in &mut chunk {
                    *s *= gain;
                }
            }
        }
        chunk
    }
}

impl AudioSegmenter for EnergyValleySegmenter {
    fn push(&mut self, samples_16k: &[f32], out: &mut Vec<Vec<f32>>) {
        for &s in samples_16k {
            self.frame_acc.push(s);

            let hp = if self.cfg.enable_high_pass {
                let y = self.high_pass_alpha * (self.hp_prev_y + s - self.hp_prev_x);
                self.hp_prev_x = s;
                self.hp_prev_y = y;
                y
            } else {
                s
            };
            let emphasized = hp - self.cfg.pre_emphasis_alpha * self.pre_prev_x;
            self.pre_prev_x = hp;
            self.filtered_frame.push(emphasized);

            if self.frame_acc.len() == self.cfg.frame_size {
                let sum_sq: f32 = self.filtered_frame.iter().map(|&x| x * x).sum();
                let rms = (sum_sq / self.cfg.frame_size as f32).sqrt();
                let threshold = f32::from_bits(self.silence_threshold.load(Ordering::SeqCst));
                let is_speech = rms >= threshold;

                if is_speech {
                    self.trailing_silence_count = 0;
                    self.active_chunk.extend_from_slice(&self.frame_acc);
                } else if !self.active_chunk.is_empty() {
                    self.trailing_silence_count += 1;
                    if self.trailing_silence_count <= self.cfg.silence_pad_frames {
                        self.active_chunk.extend_from_slice(&self.frame_acc);
                    }
                }

                let natural_pause = self.active_chunk.len() >= self.cfg.min_chunk_dispatch_samples
                    && self.trailing_silence_count >= self.cfg.pause_frames_to_dispatch;
                let hard_ceiling = self.active_chunk.len() >= self.cfg.max_chunk_samples;

                if natural_pause || hard_ceiling {
                    let chunk_to_send = std::mem::replace(
                        &mut self.active_chunk,
                        Vec::with_capacity(self.cfg.max_chunk_samples + 16000),
                    );
                    if chunk_to_send.len() >= 16000 {
                        out.push(self.finalize_chunk(chunk_to_send));
                    }
                    self.trailing_silence_count = 0;
                }

                self.frame_acc.clear();
                self.filtered_frame.clear();
            }
        }
    }

    fn finish(&mut self, canceled: bool, out: &mut Vec<Vec<f32>>) {
        if !self.frame_acc.is_empty() && !self.active_chunk.is_empty() {
            self.active_chunk.extend_from_slice(&self.frame_acc);
        }
        self.frame_acc.clear();
        self.filtered_frame.clear();

        if !canceled && self.active_chunk.len() >= self.cfg.min_flush_samples {
            let chunk = std::mem::take(&mut self.active_chunk);
            out.push(self.finalize_chunk(chunk));
        } else {
            self.active_chunk.clear();
        }
        self.trailing_silence_count = 0;
    }
}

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
        let segmenter = EnergyValleySegmenter::new(
            SegmenterConfig::default(),
            Arc::clone(&self.silence_threshold),
        );
        self.start_with_segmenter(chunk_sender, Box::new(segmenter))
    }

    /// Starts raw 16 kHz mono capture with no VAD/RMS slicing, emitting fixed 30 ms frames.
    pub fn start_raw_streaming(
        &mut self,
        chunk_sender: Sender<Vec<f32>>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.start_with_segmenter(chunk_sender, Box::new(FramePassthroughSegmenter::new(480)))
    }

    fn start_with_segmenter(
        &mut self,
        chunk_sender: Sender<Vec<f32>>,
        mut segmenter: Box<dyn AudioSegmenter>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if self.is_recording.load(Ordering::SeqCst) {
            return Ok(());
        }

        self.raw_session_buffer.lock_recover().clear();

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

        let stream = match build_input_capture_stream(
            &device,
            &config,
            Arc::clone(&self.is_recording),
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
            let mut emitted: Vec<Vec<f32>> = Vec::new();
            while let Ok(raw_block) = pcm_rx.recv() {
                let samples_16k = resampler.process_block(raw_block);
                if samples_16k.is_empty() {
                    continue;
                }
                raw_session_clone
                    .lock_recover()
                    .extend_from_slice(&samples_16k);
                segmenter.push(&samples_16k, &mut emitted);
                for chunk in emitted.drain(..) {
                    let _ = chunk_sender.send(chunk);
                }
            }
            segmenter.finish(is_canceled_worker.load(Ordering::SeqCst), &mut emitted);
            for chunk in emitted.drain(..) {
                let _ = chunk_sender.send(chunk);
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

        std::mem::take(&mut *self.raw_session_buffer.lock_recover())
    }

    pub fn cancel(&mut self) {
        self.is_canceled.store(true, Ordering::SeqCst);
        self.is_recording.store(false, Ordering::SeqCst);
        self.stream = None;
        self.pcm_sender = None;
        if let Some(handle) = self.chunker_handle.take() {
            let _ = handle.join();
        }
        self.raw_session_buffer.lock_recover().clear();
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
                let mut buf = samples_f32.lock_recover();
                for chunk in data.chunks(channels) {
                    buf.push(chunk.iter().sum::<f32>() / channels as f32);
                }
            },
            err_fn,
            None,
        )?,
        cpal::SampleFormat::I16 => device.build_input_stream(
            &stream_config,
            move |data: &[i16], _| {
                let mut buf = samples_i16.lock_recover();
                for chunk in data.chunks(channels) {
                    let mono = chunk.iter().map(|&x| x as f32).sum::<f32>() / channels as f32;
                    buf.push(mono / 32768.0);
                }
            },
            err_fn,
            None,
        )?,
        cpal::SampleFormat::U16 => device.build_input_stream(
            &stream_config,
            move |data: &[u16], _| {
                let mut buf = samples_u16.lock_recover();
                for chunk in data.chunks(channels) {
                    let mono = chunk
                        .iter()
                        .map(|&x| x as f32 - 32768.0)
                        .sum::<f32>()
                        / channels as f32;
                    buf.push(mono / 32768.0);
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

    let raw = std::mem::take(&mut *collected.lock_recover());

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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_tone(samples: usize, amplitude: f32) -> Vec<f32> {
        (0..samples)
            .map(|i| {
                let phase = 2.0 * std::f32::consts::PI * 440.0 * (i as f32 / 16000.0);
                amplitude * phase.sin()
            })
            .collect()
    }

    #[test]
    fn frame_passthrough_emits_fixed_480_sample_frames_and_flushes() {
        let mut seg = FramePassthroughSegmenter::new(480);
        let mut out = Vec::new();

        seg.push(&vec![0.1; 1000], &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].len(), 480);
        assert_eq!(out[1].len(), 480);

        seg.finish(false, &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[2].len(), 40);
    }

    #[test]
    fn frame_passthrough_discards_remainder_when_canceled() {
        let mut seg = FramePassthroughSegmenter::new(480);
        let mut out = Vec::new();

        seg.push(&vec![0.2; 500], &mut out);
        assert_eq!(out.len(), 1);
        seg.finish(true, &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn energy_valley_dispatches_on_natural_pause_and_hard_ceiling() {
        let threshold = Arc::new(AtomicU32::new(0.01f32.to_bits()));
        let cfg = SegmenterConfig {
            frame_size: 480,
            silence_pad_frames: 2,
            min_chunk_dispatch_samples: 16000,
            max_chunk_samples: 16000 * 2,
            min_flush_samples: 480,
            pause_frames_to_dispatch: 4,
            enable_high_pass: true,
            pre_emphasis_alpha: 0.97,
            enable_peak_norm: false,
        };
        let mut seg = EnergyValleySegmenter::new(cfg, threshold);
        let mut out = Vec::new();

        // 1.1 s of speech (>= min_chunk_dispatch_samples) followed by 5 silence frames (>= 4).
        seg.push(&make_tone(16000 + 1600, 0.2), &mut out);
        assert!(out.is_empty());
        seg.push(&vec![0.0; 480 * 5], &mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].len() >= 16000);

        // Continuous speech exceeding hard ceiling (2 s).
        seg.push(&make_tone(16000 * 2 + 480, 0.2), &mut out);
        assert_eq!(out.len(), 2);
        assert!(out[1].len() >= 16000 * 2);

        // Cancel drops remaining buffer.
        seg.finish(true, &mut out);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn energy_valley_flushes_on_stop_and_applies_optional_peak_norm() {
        let threshold = Arc::new(AtomicU32::new(0.01f32.to_bits()));
        let cfg = SegmenterConfig {
            enable_high_pass: false,
            enable_peak_norm: true,
            min_flush_samples: 480,
            ..SegmenterConfig::default()
        };
        let mut seg = EnergyValleySegmenter::new(cfg, threshold);
        let mut out = Vec::new();

        seg.push(&make_tone(4800, 0.1), &mut out);
        assert!(out.is_empty());
        seg.finish(false, &mut out);
        assert_eq!(out.len(), 1);
        let peak = out[0].iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!((peak - 0.95).abs() < 1e-3, "expected peak ~0.95, got {}", peak);
    }
}

