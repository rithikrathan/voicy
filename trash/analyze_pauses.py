import glob
import os
from pathlib import Path
import soundfile as sf
import numpy as np

DATASET_DIR = Path("trash/dataset")

def analyze_pauses():
    files = sorted(glob.glob("trash/dataset/*.wav"))
    print(f"Total audio files found: {len(files)}")
    if not files:
        return

    frame_ms = 30
    all_pauses_ms = []
    file_pause_stats = []

    for path in files:
        try:
            data, sr = sf.read(path, dtype='float32')
            if data.ndim > 1:
                data = data.mean(axis=1)
            if len(data) < sr * 0.5: # Skip files shorter than 0.5s
                continue

            frame_size = int((sr * frame_ms) / 1000)
            num_frames = len(data) // frame_size
            if num_frames < 10:
                continue

            frame_rms = []
            for i in range(num_frames):
                f = data[i * frame_size : (i + 1) * frame_size]
                frame_rms.append(float(np.sqrt(np.mean(f ** 2))))
            frame_rms = np.array(frame_rms)

            # Estimate noise floor (bottom 20% frames)
            noise_idx = max(1, int(len(frame_rms) * 0.20))
            sorted_rms = np.sort(frame_rms)
            noise_floor = float(np.mean(sorted_rms[:noise_idx]))
            speech_level = float(np.mean(sorted_rms[int(len(sorted_rms) * 0.6):]))

            # Dynamic speech threshold for this file
            threshold = noise_floor + 0.25 * (speech_level - noise_floor)
            threshold = max(0.012, min(0.045, threshold))

            is_speech = frame_rms >= threshold
            speech_indices = np.where(is_speech)[0]
            if len(speech_indices) < 2:
                continue

            first_speech = speech_indices[0]
            last_speech = speech_indices[-1]

            # Analyze internal silence gaps between first and last speech
            silence_run = 0
            file_pauses = []
            for i in range(first_speech, last_speech + 1):
                if not is_speech[i]:
                    silence_run += 1
                else:
                    if silence_run > 0:
                        pause_ms = silence_run * frame_ms
                        # Filter out micro-pauses under 90ms (normal phonetic stop closures like p, t, k)
                        if pause_ms >= 90:
                            file_pauses.append(pause_ms)
                            all_pauses_ms.append(pause_ms)
                    silence_run = 0

            if file_pauses:
                file_pause_stats.append({
                    "file": Path(path).name,
                    "count": len(file_pauses),
                    "mean_ms": np.mean(file_pauses),
                    "median_ms": np.median(file_pauses),
                    "max_ms": np.max(file_pauses),
                })
        except Exception as e:
            continue

    all_pauses = np.array(all_pauses_ms)
    print(f"Total analyzed valid speech files: {len(file_pause_stats)}")
    print(f"Total internal pauses detected (>= 90ms): {len(all_pauses)}")

    if len(all_pauses) > 0:
        p25 = np.percentile(all_pauses, 25)
        p50 = np.percentile(all_pauses, 50)
        p75 = np.percentile(all_pauses, 75)
        p90 = np.percentile(all_pauses, 90)
        p95 = np.percentile(all_pauses, 95)
        mean = np.mean(all_pauses)
        std = np.std(all_pauses)

        print("\n--- Speech Pause Statistics ---")
        print(f"Mean pause duration:   {mean:.1f} ms")
        print(f"Std dev:               {std:.1f} ms")
        print(f"25th percentile:       {p25:.1f} ms (word boundary pauses)")
        print(f"50th percentile (med): {p50:.1f} ms (natural clause pauses)")
        print(f"75th percentile:       {p75:.1f} ms (sentence/thought pauses)")
        print(f"90th percentile:       {p90:.1f} ms (hesitations/thinking pauses)")
        print(f"95th percentile:       {p95:.1f} ms")

if __name__ == "__main__":
    analyze_pauses()
