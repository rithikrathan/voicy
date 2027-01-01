use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Sample, SampleFormat, SampleRate, SupportedStreamConfig, SupportedStreamConfigRange};
use rodio::dynamic_mixer::{self, DynamicMixerController};
use rodio::Sink;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const MIN_OUTPUT_SAMPLE_RATE: u32 = 8_000;
pub const MAX_OUTPUT_SAMPLE_RATE: u32 = 192_000;
const PREFERRED_SAMPLE_RATES: &[u32] = &[48_000, 44_100, 24_000, 32_000, 16_000];

/// Returns true when the sample rate is within a sane audible playback range.
/// Guards against PipeWire ALSA advertising `1 Hz` as a range minimum during startup.
pub fn is_valid_sample_rate(sample_rate: u32) -> bool {
    (MIN_OUTPUT_SAMPLE_RATE..=MAX_OUTPUT_SAMPLE_RATE).contains(&sample_rate)
}

/// Builds an ordered, deduplicated list of output configs with valid sample rates.
fn select_output_configs(
    default_cfg: Option<SupportedStreamConfig>,
    mut supported: Vec<SupportedStreamConfigRange>,
) -> Vec<SupportedStreamConfig> {
    let mut seen: HashSet<(u16, std::mem::Discriminant<SampleFormat>, u32)> = HashSet::new();
    let mut candidates = Vec::new();

    let mut push_unique = |cfg: SupportedStreamConfig| {
        let rate = cfg.sample_rate().0;
        if !is_valid_sample_rate(rate) {
            return;
        }
        let key = (cfg.channels(), std::mem::discriminant(&cfg.sample_format()), rate);
        if seen.insert(key) {
            candidates.push(cfg);
        }
    };

    if let Some(cfg) = default_cfg {
        push_unique(cfg);
    }

    supported.sort_by(|a, b| b.cmp_default_heuristics(a));
    for range in supported {
        let min_rate = range.min_sample_rate().0;
        let max_rate = range.max_sample_rate().0;
        for &preferred in PREFERRED_SAMPLE_RATES {
            if preferred >= min_rate && preferred <= max_rate {
                push_unique(range.clone().with_sample_rate(SampleRate(preferred)));
            }
        }
        if is_valid_sample_rate(max_rate) {
            push_unique(range.with_max_sample_rate());
        }
    }

    candidates
}

macro_rules! build_typed_stream {
    ($device:expr, $cfg:expr, $mixer_rx:expr, $err_cb:expr, $ty:ty) => {
        $device.build_output_stream::<$ty, _, _>(
            &$cfg,
            move |data, _| {
                let silence = <$ty as Sample>::from_sample(0.0f32);
                for sample in data.iter_mut() {
                    *sample = $mixer_rx
                        .next()
                        .map(Sample::from_sample)
                        .unwrap_or(silence);
                }
            },
            $err_cb,
            None,
        )
    };
}

fn build_cpal_stream(
    device: &cpal::Device,
    config: &SupportedStreamConfig,
    failed: Arc<AtomicBool>,
) -> Result<(Arc<DynamicMixerController<f32>>, cpal::Stream), String> {
    let sample_rate = config.sample_rate().0;
    let channels = config.channels();
    let (mixer_tx, mut mixer_rx) = dynamic_mixer::mixer::<f32>(channels, sample_rate);
    let stream_cfg = config.config();
    let err_cb = move |err: cpal::StreamError| {
        failed.store(true, Ordering::SeqCst);
        let msg = format!("[voicy] [audio] Output stream error: {}", err);
        crate::log_error!("{}", msg);
        eprintln!("{}", msg);
    };

    let stream = match config.sample_format() {
        SampleFormat::F32 => build_typed_stream!(device, stream_cfg, mixer_rx, err_cb, f32),
        SampleFormat::F64 => build_typed_stream!(device, stream_cfg, mixer_rx, err_cb, f64),
        SampleFormat::I8 => build_typed_stream!(device, stream_cfg, mixer_rx, err_cb, i8),
        SampleFormat::I16 => build_typed_stream!(device, stream_cfg, mixer_rx, err_cb, i16),
        SampleFormat::I32 => build_typed_stream!(device, stream_cfg, mixer_rx, err_cb, i32),
        SampleFormat::I64 => build_typed_stream!(device, stream_cfg, mixer_rx, err_cb, i64),
        SampleFormat::U8 => build_typed_stream!(device, stream_cfg, mixer_rx, err_cb, u8),
        SampleFormat::U16 => build_typed_stream!(device, stream_cfg, mixer_rx, err_cb, u16),
        SampleFormat::U32 => build_typed_stream!(device, stream_cfg, mixer_rx, err_cb, u32),
        SampleFormat::U64 => build_typed_stream!(device, stream_cfg, mixer_rx, err_cb, u64),
        other => return Err(format!("Unsupported output sample format: {:?}", other)),
    }
    .map_err(|e| e.to_string())?;

    stream.play().map_err(|e| e.to_string())?;
    Ok((mixer_tx, stream))
}

fn try_open_device(device: &cpal::Device) -> Result<ValidatedOutputStream, String> {
    let default_cfg = device.default_output_config().ok();
    let supported = device
        .supported_output_configs()
        .map(|configs| configs.collect())
        .unwrap_or_default();
    let candidates = select_output_configs(default_cfg, supported);
    if candidates.is_empty() {
        return Err(format!(
            "No valid output sample rate ({}..={}Hz) advertised",
            MIN_OUTPUT_SAMPLE_RATE, MAX_OUTPUT_SAMPLE_RATE
        ));
    }

    let mut last_err = String::from("no candidate output stream opened");
    for config in candidates {
        let failed = Arc::new(AtomicBool::new(false));
        match build_cpal_stream(device, &config, Arc::clone(&failed)) {
            Ok((mixer, stream)) => {
                return Ok(ValidatedOutputStream {
                    mixer,
                    _stream: stream,
                    sample_rate: config.sample_rate().0,
                    channels: config.channels(),
                    failed,
                });
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Output stream opened strictly with a validated audible sample rate and live error tracking.
pub struct ValidatedOutputStream {
    mixer: Arc<DynamicMixerController<f32>>,
    _stream: cpal::Stream,
    sample_rate: u32,
    channels: u16,
    failed: Arc<AtomicBool>,
}

impl ValidatedOutputStream {
    /// Opens the default output device (or first working fallback device) with a valid sample rate.
    pub fn open_default() -> Result<Self, String> {
        let host = cpal::default_host();
        let mut last_err: Option<String> = None;

        if let Some(default_device) = host.default_output_device() {
            match try_open_device(&default_device) {
                Ok(stream) => return Ok(stream),
                Err(e) => last_err = Some(e),
            }
        }

        if let Ok(devices) = host.output_devices() {
            for device in devices {
                match try_open_device(&device) {
                    Ok(stream) => return Ok(stream),
                    Err(e) => {
                        if last_err.is_none() {
                            last_err = Some(e);
                        }
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| "No audio output device available".to_string()))
    }

    pub fn play_sink(&self) -> Sink {
        let (sink, queue_rx) = Sink::new_idle();
        self.mixer.add(queue_rx);
        sink
    }

    pub fn is_failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpal::SupportedBufferSize;

    fn range(channels: u16, min: u32, max: u32, fmt: SampleFormat) -> SupportedStreamConfigRange {
        SupportedStreamConfigRange::new(
            channels,
            SampleRate(min),
            SampleRate(max),
            SupportedBufferSize::Unknown,
            fmt,
        )
    }

    #[test]
    fn rejects_degenerate_default_and_1hz_min_rate() {
        let bad_default = SupportedStreamConfig::new(
            2,
            SampleRate(1),
            SupportedBufferSize::Unknown,
            SampleFormat::F32,
        );
        let configs = select_output_configs(
            Some(bad_default),
            vec![range(2, 1, 384_000, SampleFormat::F32)],
        );
        let rates: Vec<u32> = configs.iter().map(|c| c.sample_rate().0).collect();
        assert_eq!(rates, vec![48_000, 44_100, 24_000, 32_000, 16_000]);
        assert!(rates.iter().all(|&r| is_valid_sample_rate(r)));
    }

    #[test]
    fn keeps_valid_default_first_and_deduplicates() {
        let good_default = SupportedStreamConfig::new(
            2,
            SampleRate(44_100),
            SupportedBufferSize::Unknown,
            SampleFormat::F32,
        );
        let configs = select_output_configs(
            Some(good_default),
            vec![range(2, 1, 96_000, SampleFormat::F32)],
        );
        let rates: Vec<u32> = configs.iter().map(|c| c.sample_rate().0).collect();
        assert_eq!(rates, vec![44_100, 48_000, 24_000, 32_000, 16_000, 96_000]);
    }

    #[test]
    fn returns_empty_when_only_invalid_rates_exist() {
        let configs = select_output_configs(None, vec![range(2, 1, 4_000, SampleFormat::F32)]);
        assert!(configs.is_empty());
    }

    #[test]
    fn is_valid_sample_rate_bounds() {
        assert!(!is_valid_sample_rate(0));
        assert!(!is_valid_sample_rate(1));
        assert!(!is_valid_sample_rate(7_999));
        assert!(is_valid_sample_rate(8_000));
        assert!(is_valid_sample_rate(48_000));
        assert!(is_valid_sample_rate(192_000));
        assert!(!is_valid_sample_rate(192_001));
    }
}
