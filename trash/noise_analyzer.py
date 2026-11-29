import numpy as np
import soundfile as sf
from scipy.signal import welch
from pathlib import Path
from typing import Dict, Any

def analyze_noise_signature(samples_or_path, sample_rate: int = 16000) -> Dict[str, Any]:
    """
    Analyzes ambient noise signature from the lowest-energy frames across the recording.
    Accepts either a numpy array of samples or a file path string / Path object.
    """
    if isinstance(samples_or_path, (str, Path)):
        if not Path(samples_or_path).exists():
            return {}
        samples, sample_rate = sf.read(str(samples_or_path), dtype='float32')
        if samples.ndim > 1:
            samples = samples.mean(axis=1)
    else:
        samples = samples_or_path

    if len(samples) == 0:
        return {}

    frame_size = int((sample_rate * 30) / 1000) # 30ms frames
    num_frames = len(samples) // frame_size
    if num_frames < 5:
        return {}

    frame_rms = []
    frames = []
    for i in range(num_frames):
        start = i * frame_size
        f = samples[start:start + frame_size]
        rms = float(np.sqrt(np.mean(f ** 2)))
        frame_rms.append(rms)
        frames.append(f)

    frame_rms = np.array(frame_rms)
    # Bottom 15% lowest RMS frames represent background noise floor
    noise_cutoff_idx = max(1, int(len(frame_rms) * 0.15))
    noise_frame_indices = np.argsort(frame_rms)[:noise_cutoff_idx]

    noise_samples = np.concatenate([frames[idx] for idx in noise_frame_indices])
    noise_floor_rms = float(np.mean(frame_rms[noise_frame_indices]))
    noise_floor_max = float(np.max(frame_rms[noise_frame_indices]))

    # Speech energy estimation (top 50% frames)
    speech_indices = np.argsort(frame_rms)[int(len(frame_rms) * 0.5):]
    speech_avg_rms = float(np.mean(frame_rms[speech_indices]))

    # Spectral analysis on noise samples to identify low-frequency rumble vs hum
    freqs, psd = welch(noise_samples, fs=sample_rate, nperseg=min(len(noise_samples), 512))
    sub_80hz_energy = float(np.sum(psd[freqs < 80]))
    total_energy = float(np.sum(psd)) + 1e-12
    rumble_ratio = sub_80hz_energy / total_energy

    # Recommendation heuristic:
    # 1. Suggested Cutoff: if high sub-80Hz rumble, recommend 90-110Hz, else 60-80Hz
    if rumble_ratio > 0.40:
        suggested_cutoff = 100.0
        rumble_desc = "High low-frequency rumble detected (desk/mic vibrations)"
    elif rumble_ratio > 0.20:
        suggested_cutoff = 80.0
        rumble_desc = "Moderate room rumble"
    else:
        suggested_cutoff = 60.0
        rumble_desc = "Clean low-frequency floor"

    # 2. Suggested RMS Silence Threshold:
    # Safety margin: noise floor max + 30% of gap between noise and speech
    suggested_threshold = noise_floor_max + 0.25 * (speech_avg_rms - noise_floor_max)
    suggested_threshold = max(0.008, min(0.045, suggested_threshold))

    # Signal-to-Noise Ratio (SNR) in dB
    snr_db = 20 * np.log10((speech_avg_rms + 1e-9) / (noise_floor_rms + 1e-9))

    return {
        "noise_floor_rms": noise_floor_rms,
        "noise_floor_max": noise_floor_max,
        "speech_avg_rms": speech_avg_rms,
        "snr_db": snr_db,
        "rumble_ratio": rumble_ratio * 100,
        "rumble_desc": rumble_desc,
        "suggested_cutoff_hz": suggested_cutoff,
        "suggested_silence_threshold": round(float(suggested_threshold), 4),
        "suggested_frame_ms": 30,
        "suggested_pad_ms": 100,
    }

def format_suggestions_markdown(metrics: Dict[str, Any]) -> str:
    if not metrics:
        return "No noise signature computed."
    return (
        f"### Noise Signature\n"
        f"- **Noise Floor RMS**: `{metrics['noise_floor_rms']:.5f}` (Peak: `{metrics['noise_floor_max']:.5f}`)\n"
        f"- **Speech Level RMS**: `{metrics['speech_avg_rms']:.5f}` (SNR: `{metrics['snr_db']:.1f} dB`)\n"
        f"- **Sub-80Hz Energy**: `{metrics['rumble_ratio']:.1f}%` ({metrics['rumble_desc']})\n\n"
        f"### Recommended Settings\n"
        f"- **High-Pass Cutoff**: `{metrics['suggested_cutoff_hz']} Hz`\n"
        f"- **Silence Threshold**: `{metrics['suggested_silence_threshold']:.4f}`\n"
        f"- **Frame Size**: `{metrics['suggested_frame_ms']} ms` | **Padding**: `{metrics['suggested_pad_ms']} ms`\n"
    )

if __name__ == "__main__":
    import sys
    sample = sys.argv[1] if len(sys.argv) > 1 else None
    if sample and Path(sample).exists():
        data, sr = sf.read(sample, dtype='float32')
        res = analyze_noise_signature(data, sr)
        print(format_suggestions_markdown(res))
    else:
        print("Usage: python noise_analyzer.py <wav_path>")
