# Local TTS Adapters

This guide covers installation dependencies, weight downloads, exact `settings.*` configuration keys, hardware/RAM requirements, and license notes for all local Text-to-Speech (TTS) adapters supported by Voicy.

---

## 1. Phonon TTS (`voicy_phonon_tts_adapter`)

- **Crate**: `ptts 0.6.0`
- **Supported Models**:
  - **Phonon 31M EN**: Apache-2.0 license. Lightweight and fast.
  - **Phonon 40M EN**: **CC BY-NC 4.0** (Non-commercial). Requires an accepted license agreement on Hugging Face and `HF_TOKEN`.
- **Language Note**: The current adapter hardcodes `Lang::En`.
- **Settings Keys (`settings.*`)**:
  - `model_path`: Absolute path to the model weights file.
  - `voice`: Voice identifier (default: `default`).
- **Memory Release**: Drops model structures immediately on `Suspend`.

---

## 2. Edge TTS (`voicy_edge_tts_adapter`)

- **Dependencies**: Python `edge-tts` CLI package + `ffmpeg`.
- **Install**: `pip install edge-tts`
- **Settings Keys (`settings.*`)**:
  - `voice`: Microsoft Edge TTS voice name (e.g., `en-US-AriaNeural`).
  - `rate`: Speech rate adjustment (e.g., `+0%`).
  - `pitch`: Pitch adjustment (e.g., `+0Hz`).
- **Memory Release**: Terminates the Python subprocess on `Suspend`.

---

## 3. Kokoro TTS (`voicy_kokoro_tts_adapter`)

- **Model**: `hexgrad/Kokoro-82M` (Apache-2.0, 24 kHz high-quality neural TTS).
- **Dependencies**: `pip install kokoro-onnx` (+ optional `espeak-ng` for phonemization).
- **Required Files**: `kokoro-v1.0.onnx` and `voices-v1.0.bin`.
- **Settings Keys (`settings.*`)**:
  - `onnx_path`: Absolute path to `kokoro-v1.0.onnx`.
  - `voices_path`: Absolute path to `voices-v1.0.bin`.
  - `voice`: Voice name (e.g., `af_heart`).
- **Memory Release**: Unloads ONNX runtime sessions on `Suspend`.

---

## 4. Nano Edge TTS (`voicy_nano_edge_tts_adapter`)

- **Model**: `drmhse/nano-edge-tts-standalone` v2.4 (Apache-2.0, 3.27M params, ~13 MB size, 28 English Kokoro voices).
- **Performance**: ~31× realtime on 1 CPU thread, ~12 ms first chunk latency. No PyTorch, no `espeak-ng`, no spaCy required!
- **Dependencies**: `pip install onnxruntime safetensors numpy`
- **Model Download**: `huggingface-cli download drmhse/nano-edge-tts-standalone`
- **Settings Keys (`settings.*`)**:
  - `model_dir`: Absolute path to the directory containing model weights and voice safetensors.
  - `voice`: Voice name (e.g., `en_us_001`).
- **Memory Release**: Terminates Python inference subprocess on `Suspend`.

---

## 5. Sano TTS (`voicy_sanotts_adapter`)

- **Model**: `ampixa/sanoTTS` v0.11.0 (Tiny 8k–2.3M param voices, 124 languages, CPU-only pure NumPy inference).
- **Dependencies**: `pip install sanotts`
- **Settings Keys (`settings.*`)**:
  - `voice`: Voice identifier.
  - `language`: ISO language code.
- **Memory Release**: Terminates Python process on `Suspend`.

---

## 6. Supertonic TTS (`voicy_supertonic_tts_adapter`)

- **Model**: `supertone-oss-archive/supertonic-py` (**Archived repo** — pin a specific commit/tag!). Direct ONNX Python loading without HTTP server.
- **Voices**: `M1`–`M5`, `F1`–`F5` (24 kHz).
- **Settings Keys (`settings.*`)**:
  - `model_dir`: Absolute path to Supertonic model directory.
  - `voice`: Voice ID (`M1`–`M5`, `F1`–`F5`).
- **Memory Release**: Releases subprocess on `Suspend`.

---

## 7. Zonos-3 TTS (`voicy_zonos3_tts_adapter`)

- **Model**: `Zyphra/ZONOS3-Mini` (Apache-2.0 weights / MIT runtime, 886M/100M active MoE, 44.1 kHz ZAC-1 audio, 27 voices + zero-shot voice cloning).
- **Hardware**: Requires ~5 GB VRAM on GPU.
- **Setup**: Build `zonos3-server` or `zonos3-cli` (requires CMake and Rust toolchain for `zyphra-textnorm`). Download GGUFs (`backbone-ptq.gguf`, `zac-keep2.gguf`, `spk-encoder.gguf`).
- **Settings Keys (`settings.*`)**:
  - `mode`: `"server"` or `"cli"`.
  - `executable_path`: Path to `zonos3-server` or `zonos3-cli`.
  - `model_dir`: Path to GGUF model files directory.
  - `voice`: Voice name or reference speaker audio path.
- **Memory Release**: Kills server/CLI process instantly on `Suspend` to reclaim 100% VRAM.
