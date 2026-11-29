import math
import numpy as np
import soundfile as sf
import os
import glob
from pathlib import Path

ENABLE_PREPROCESSING = True
ENABLE_HIGH_PASS = True
ENABLE_SILENCE_TRIM = True
ENABLE_PEAK_NORM = True
ENABLE_PRE_EMPHASIS = False

def high_pass_80hz(samples: np.ndarray, sample_rate: float = 16000.0) -> np.ndarray:
    if len(samples) == 0:
        return samples
    cutoff = 80.0
    dt = 1.0 / sample_rate
    rc = 1.0 / (2.0 * math.pi * cutoff)
    alpha = rc / (rc + dt)

    out = np.zeros_like(samples)
    prev_x = float(samples[0])
    prev_y = float(samples[0])

    for i in range(len(samples)):
        x = float(samples[i])
        y = alpha * (prev_y + x - prev_x)
        prev_x = x
        prev_y = y
        out[i] = y
    return out

def trim_silence(samples: np.ndarray, sample_rate: int = 16000, threshold: float = 0.005, pad_ms: int = 100) -> np.ndarray:
    frame_size = (sample_rate * 30) // 1000  # 480 samples @ 16kHz
    if len(samples) <= frame_size:
        return samples

    pad_samples = (sample_rate * pad_ms) // 1000
    num_frames = len(samples) // frame_size

    first_speech_frame = None
    last_speech_frame = None

    for i in range(num_frames):
        start = i * frame_size
        end = start + frame_size
        frame = samples[start:end]
        rms = float(np.sqrt(np.mean(frame ** 2)))

        if rms >= threshold:
            if first_speech_frame is None:
                first_speech_frame = i
            last_speech_frame = i

    if first_speech_frame is None or last_speech_frame is None:
        return np.array([], dtype=np.float32)

    start_sample = max(0, first_speech_frame * frame_size - pad_samples)
    end_sample = min(len(samples), (last_speech_frame + 1) * frame_size + pad_samples)
    return samples[start_sample:end_sample]

def normalize_peak(samples: np.ndarray, target: float = 0.90) -> np.ndarray:
    max_peak = float(np.max(np.abs(samples))) if len(samples) > 0 else 0.0
    if max_peak > 1e-6:
        gain = target / max_peak
        return samples * gain
    return samples

def process_audio(samples: np.ndarray, sample_rate: int = 16000) -> np.ndarray:
    if not ENABLE_PREPROCESSING or len(samples) == 0:
        return samples

    audio = samples.copy()
    if ENABLE_HIGH_PASS:
        audio = high_pass_80hz(audio, float(sample_rate))

    if ENABLE_SILENCE_TRIM:
        audio = trim_silence(audio, sample_rate, 0.005, 100)

    if len(audio) == 0:
        return audio

    if ENABLE_PEAK_NORM:
        audio = normalize_peak(audio, 0.90)

    return audio

def analyze_sample(file_path: str):
    data, sr = sf.read(file_path, dtype='float32')
    print(f"\n--- Analyzing: {Path(file_path).name} ---")
    print(f"Raw duration: {len(data)/sr:.2f}s ({len(data)} samples, sr={sr})")
    raw_rms = float(np.sqrt(np.mean(data ** 2)))
    raw_peak = float(np.max(np.abs(data)))
    print(f"Raw RMS: {raw_rms:.5f}, Raw Peak: {raw_peak:.5f}")

    processed = process_audio(data, sr)
    if len(processed) == 0:
        print("Result: ALL SILENCE TRIMMED / DROPPED")
    else:
        proc_rms = float(np.sqrt(np.mean(processed ** 2)))
        proc_peak = float(np.max(np.abs(processed)))
        print(f"Processed duration: {len(processed)/sr:.2f}s ({len(processed)} samples)")
        print(f"Processed RMS: {proc_rms:.5f}, Processed Peak: {proc_peak:.5f}")
        print(f"Trimmed away: {(len(data) - len(processed))/sr:.2f}s")

if __name__ == "__main__":
    dataset_dir = Path("trash/dataset")
    if dataset_dir.exists():
        wav_files = sorted(glob.glob("trash/dataset/*.wav"), key=os.path.getmtime, reverse=True)
        print(f"Found {len(wav_files)} dataset audio samples.")
        for wav in wav_files[:5]:
            analyze_sample(wav)
    else:
        print("Dataset directory not found.")
