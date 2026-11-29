import gradio as gr
import numpy as np
import soundfile as sf
import os
import glob
from pathlib import Path
import math
from noise_analyzer import analyze_noise_signature, format_suggestions_markdown

DATASET_DIR = Path("trash/dataset")

def high_pass_filter(samples: np.ndarray, cutoff: float, sample_rate: float) -> np.ndarray:
    if len(samples) == 0 or cutoff <= 0:
        return samples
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

def trim_silence_dynamic(
    samples: np.ndarray,
    sample_rate: int,
    threshold: float,
    frame_ms: int,
    pad_ms: int,
    compress_internal: bool = False,
    max_pause_ms: int = 250,
) -> tuple[np.ndarray, float, float, float]:
    frame_size = int((sample_rate * frame_ms) / 1000)
    if len(samples) <= frame_size:
        return samples, 0.0, 0.0, 0.0

    pad_samples = int((sample_rate * pad_ms) / 1000)
    num_frames = len(samples) // frame_size

    is_speech = np.zeros(num_frames, dtype=bool)
    for i in range(num_frames):
        start = i * frame_size
        frame = samples[start:start + frame_size]
        rms = float(np.sqrt(np.mean(frame ** 2)))
        if rms >= threshold:
            is_speech[i] = True

    speech_indices = np.where(is_speech)[0]
    if len(speech_indices) == 0:
        return np.array([], dtype=np.float32), 0.0, 0.0, 0.0

    first_speech = speech_indices[0]
    last_speech = speech_indices[-1]

    lead_sample = max(0, first_speech * frame_size - pad_samples)
    trail_sample = min(len(samples), (last_speech + 1) * frame_size + pad_samples)

    leading_trimmed_s = lead_sample / sample_rate
    trailing_trimmed_s = (len(samples) - trail_sample) / sample_rate

    trimmed_outer = samples[lead_sample:trail_sample]

    if not compress_internal:
        return trimmed_outer, leading_trimmed_s, trailing_trimmed_s, 0.0

    # Internal pause compression
    max_pause_frames = max(1, int(max_pause_ms / frame_ms))
    outer_num_frames = len(trimmed_outer) // frame_size
    outer_speech = np.zeros(outer_num_frames, dtype=bool)

    for i in range(outer_num_frames):
        start = i * frame_size
        frame = trimmed_outer[start:start + frame_size]
        if float(np.sqrt(np.mean(frame ** 2))) >= threshold:
            outer_speech[i] = True

    keep_mask = np.zeros(len(trimmed_outer), dtype=bool)
    silence_run = 0

    for i in range(outer_num_frames):
        start = i * frame_size
        end = start + frame_size
        if outer_speech[i]:
            silence_run = 0
            keep_mask[start:end] = True
        else:
            silence_run += 1
            if silence_run <= max_pause_frames:
                keep_mask[start:end] = True

    # Trailing remainder samples
    remainder_start = outer_num_frames * frame_size
    if remainder_start < len(trimmed_outer):
        keep_mask[remainder_start:] = True

    compressed = trimmed_outer[keep_mask]
    internal_trimmed_s = (len(trimmed_outer) - len(compressed)) / sample_rate
    return compressed, leading_trimmed_s, trailing_trimmed_s, internal_trimmed_s

def peak_normalize(samples: np.ndarray, target_peak: float) -> np.ndarray:
    max_peak = float(np.max(np.abs(samples))) if len(samples) > 0 else 0.0
    if max_peak > 1e-6:
        gain = target_peak / max_peak
        return samples * gain
    return samples

def process_pipeline(
    audio_path: str,
    enable_hp: bool,
    cutoff_hz: float,
    enable_trim: bool,
    silence_threshold: float,
    frame_ms: int,
    pad_ms: int,
    compress_internal: bool,
    max_pause_ms: int,
    enable_norm: bool,
    target_peak: float,
):
    if not audio_path or not os.path.exists(audio_path):
        return None, None, "Select a valid audio file", ""

    data, sr = sf.read(audio_path, dtype="float32")
    if data.ndim > 1:
        data = data.mean(axis=1)

    raw_dur = len(data) / sr
    raw_rms = float(np.sqrt(np.mean(data ** 2)))
    raw_peak = float(np.max(np.abs(data)))

    processed = data.copy()
    if enable_hp:
        processed = high_pass_filter(processed, cutoff_hz, sr)

    lead_trim = 0.0
    trail_trim = 0.0
    int_trim = 0.0
    if enable_trim:
        processed, lead_trim, trail_trim, int_trim = trim_silence_dynamic(
            processed,
            sr,
            silence_threshold,
            int(frame_ms),
            int(pad_ms),
            compress_internal=compress_internal,
            max_pause_ms=int(max_pause_ms),
        )

    if len(processed) > 0 and enable_norm:
        processed = peak_normalize(processed, target_peak)

    proc_dur = len(processed) / sr
    proc_rms = float(np.sqrt(np.mean(processed ** 2))) if len(processed) > 0 else 0.0
    proc_peak = float(np.max(np.abs(processed))) if len(processed) > 0 else 0.0

    stats = (
        f"### Metrics\n"
        f"- **Raw**: {raw_dur:.2f}s | RMS: {raw_rms:.5f} | Peak: {raw_peak:.4f}\n"
        f"- **Processed**: {proc_dur:.2f}s | RMS: {proc_rms:.5f} | Peak: {proc_peak:.4f}\n"
        f"- **Trimmed**: {raw_dur - proc_dur:.2f}s (Lead: {lead_trim:.2f}s, Trail: {trail_trim:.2f}s, Internal: {int_trim:.2f}s)\n"
    )

    suggestions_text = ""
    try:
        sig = analyze_noise_signature(audio_path)
        suggestions_text = format_suggestions_markdown(sig)
    except Exception as e:
        suggestions_text = f"Noise signature analysis error: {e}"

    orig_audio = (sr, (data * 32767).astype(np.int16))
    proc_audio = (sr, (processed * 32767).astype(np.int16)) if len(processed) > 0 else None

    return orig_audio, proc_audio, stats, suggestions_text

def get_sample_list():
    if not DATASET_DIR.exists():
        return []
    files = sorted(glob.glob("trash/dataset/*.wav"), key=os.path.getmtime, reverse=True)
    return files[:30]

CUSTOM_JS = """
function() {
    function enforceAudioVolume() {
        document.querySelectorAll('audio').forEach(function(el) {
            if (!el.dataset.volumeSet) {
                el.volume = 0.10;
                el.dataset.volumeSet = 'true';
            }
            if (el.volume > 0.15) {
                el.volume = 0.10;
            }
        });
    }

    document.addEventListener('play', function(e) {
        if (e.target && e.target.tagName === 'AUDIO') {
            e.target.volume = 0.10;
        }
    }, true);

    document.addEventListener('loadedmetadata', function(e) {
        if (e.target && e.target.tagName === 'AUDIO') {
            e.target.volume = 0.10;
        }
    }, true);

    setInterval(enforceAudioVolume, 250);

    document.addEventListener('keydown', function(e) {
        if (e.code === 'Space') {
            const active = document.activeElement;
            const isInput = active && (active.tagName === 'INPUT' || active.tagName === 'TEXTAREA');
            if (!isInput) {
                e.preventDefault();
                const btn = document.getElementById('run-btn');
                if (btn) btn.click();
            }
        }
    });
}
"""

def apply_recommended_values(audio_path: str):
    if not audio_path or not os.path.exists(audio_path):
        return 0.015, 80.0
    try:
        sig = analyze_noise_signature(audio_path)
        if sig:
            thresh = sig.get("suggested_silence_threshold", 0.015)
            cutoff = float(sig.get("suggested_cutoff_hz", 80.0))
            return thresh, cutoff
    except Exception:
        pass
    return 0.015, 80.0

def build_app():
    samples = get_sample_list()
    default_sample = samples[0] if samples else None

    with gr.Blocks(title="Voicy Audio Preprocessing Workbench") as app:
        with gr.Row():
            # LEFT SIDEBAR: Top for selection & actions, bottom for configs
            with gr.Column(scale=2):
                # Top: file selection, reload files, and run button
                file_dropdown = gr.Dropdown(
                    label="Dataset Sample",
                    choices=samples,
                    value=default_sample,
                )
                with gr.Row():
                    refresh_btn = gr.Button("Reload Files", scale=1)
                    process_btn = gr.Button("Run (Space)", variant="primary", elem_id="run-btn", scale=1)

                # Bottom: configurations in tabs
                with gr.Tab("Silence Trimmer"):
                    enable_trim = gr.Checkbox(label="Enable Silence Trim", value=True)
                    silence_threshold = gr.Slider(
                        label="RMS Threshold", minimum=0.001, maximum=0.08, value=0.015, step=0.001
                    )
                    frame_ms = gr.Slider(label="Frame Window (ms)", minimum=10, maximum=100, value=30, step=5)
                    pad_ms = gr.Slider(label="Padding (ms)", minimum=20, maximum=300, value=100, step=10)
                    compress_internal = gr.Checkbox(label="Compress Internal Pauses", value=False)
                    max_pause_ms = gr.Slider(label="Max Pause (ms)", minimum=50, maximum=1000, value=250, step=25)

                with gr.Tab("High-Pass"):
                    enable_hp = gr.Checkbox(label="Enable High-Pass", value=True)
                    cutoff_hz = gr.Slider(label="Cutoff (Hz)", minimum=20, maximum=300, value=80, step=5)

                with gr.Tab("Normalization"):
                    enable_norm = gr.Checkbox(label="Enable Normalization", value=True)
                    target_peak = gr.Slider(label="Target Peak", minimum=0.5, maximum=1.0, value=0.90, step=0.05)

                suggestions_box = gr.Markdown("Noise suggestions will appear here...")
                apply_btn = gr.Button("Apply Suggestions")

            # RIGHT SIDE: Audio waveforms & metrics
            with gr.Column(scale=3):
                orig_audio_view = gr.Audio(label="Input Audio (Raw)", type="numpy")
                proc_audio_view = gr.Audio(label="Output Audio (Processed)", type="numpy")
                stats_box = gr.Markdown("Click Run to inspect statistics...")

        inputs = [
            file_dropdown,
            enable_hp, cutoff_hz,
            enable_trim, silence_threshold, frame_ms, pad_ms,
            compress_internal, max_pause_ms,
            enable_norm, target_peak,
        ]
        outputs = [orig_audio_view, proc_audio_view, stats_box, suggestions_box]

        process_btn.click(fn=process_pipeline, inputs=inputs, outputs=outputs)
        refresh_btn.click(fn=lambda: gr.update(choices=get_sample_list()), outputs=file_dropdown)
        file_dropdown.change(fn=process_pipeline, inputs=inputs, outputs=outputs)
        apply_btn.click(
            fn=apply_recommended_values,
            inputs=[file_dropdown],
            outputs=[silence_threshold, cutoff_hz],
        )

    return app

if __name__ == "__main__":
    app = build_app()
    app.launch(server_name="127.0.0.1", server_port=7860, share=False, js=CUSTOM_JS)
