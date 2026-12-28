# Local TTS Adapters

Installation dependencies, exact `settings.*` keys, worker framing, and memory-release guarantees for Voicy's Text-to-Speech (TTS) adapters.

All four Python-worker TTS adapters (`kokoro`, `nano_edge`, `sanotts`, `supertonic`) share a unified little-endian framing protocol: JSON lines on stdin; `tag(1B) + len_le(4B, <I) + payload` on stdout (`J` control JSON, `A` raw `F32LE` mono PCM, `E` end-of-stream JSON with `ok`, optional `error`, and `sample_rate`). All subprocesses are killed and reaped lock-free on `Cancel`, `SUSPEND`, and `HALT`.

---

## 1. Phonon TTS (`voicy_phonon_tts_adapter`)

- **Crate**: `ptts 0.6.0` (Phonon 31M EN Apache-2.0; Phonon 40M EN CC BY-NC 4.0 requiring `HF_TOKEN`).
- **Settings Keys (`[adapters.settings]`)**:
  - `default_model` (optional string alias under `[adapters.models.<alias>]`)
  - `default_voice` (optional string)
  - `missing_voice_policy` (`"fallback"` or `"error"`)
  - `temperature` (optional f32)
  - `seed` (optional u64)
  - `cfg_coef` (optional f32)
  - `max_tokens_per_chunk` (optional usize)
  - `chunk_samples` (usize)
  - `model_dir` (optional path)
- **Model Entries (`[adapters.models.<alias>]`)**: `model_dir` (alias `path`), `config_file`, `model_file`, `tokenizer_file`, `default_voice_file`, `voices_dir`.
- **Memory Release**: Drops loaded model handles on `SUSPEND` and `HALT`.

---

## 2. Edge TTS (`voicy_edge_tts_adapter`)

- **Dependencies**: `pip install edge-tts` and `ffmpeg`.
- **Settings Keys (`[adapters.settings]`)**:
  - `edge_bin` (string)
  - `ffmpeg_bin` (string, default `"ffmpeg"`)
  - `voice` (string, default `"en-US-AvaNeural"`)
  - `missing_voice_policy` (`"fallback"` or `"error"`)
  - `rate` (string, default `"+5%"`)
  - `max_retries` (u32, default `3`)
  - `retry_backoff_ms` (u64, default `400`)
  - `append_flush` (bool, default `false`)
  - `output_sample_rate` (u32, default `24000`)
  - `chunk_samples` (usize, default `4096`)

---

## 3. Kokoro TTS (`voicy_kokoro_tts_adapter`)

- **Model**: `hexgrad/Kokoro-82M` (Apache-2.0, 24 kHz).
- **Dependencies**: `pip install kokoro-onnx` (+ optional `espeak-ng`), or `kokoro` for PyTorch backend.
- **Worker Override**: `settings.worker_script` or `VOICY_KOKORO_WORKER`. Default `python_bin` honors `VOICY_PYTHON_BIN` (fallback `"python3"`).
- **Settings Keys (`[adapters.settings]`)**:
  - `python_bin` (string, default `$VOICY_PYTHON_BIN` or `"python3"`)
  - `worker_script` (optional string path to `worker.py`)
  - `model_path` (string, default `"kokoro-v1.0.onnx"`)
  - `voices_path` (string, default `"voices-v1.0.bin"`)
  - `backend` (string, `"onnx"` or `"pytorch"`, default `"onnx"`)
  - `default_voice` (string, default `"af_heart"`)
  - `language` (string, default `"en-us"`)
  - `speed` (f32, default `1.0`)
  - `sample_rate` (u32, default `24000`)
  - `preload` (bool, default `false`)
- **Request `meta` overrides**: `voice`, `speed`, `lang`.
- **Memory Release**: Immediately kills and reaps the Python worker on `Cancel`, `SUSPEND`, and `HALT`.

---

## 4. Nano Edge TTS (`voicy_nano_edge_tts_adapter`)

- **Dependencies**: `pip install onnxruntime safetensors numpy`.
- **Worker Override**: `settings.worker_script` or `VOICY_NANO_EDGE_WORKER`.
- **Settings Keys (`[adapters.settings]`)**:
  - `python_bin` (string, default `"python3"`)
  - `worker_script` (optional string path to `worker.py`)
  - `model_dir` (string)
  - `backend` (string, `"onnx"` or `"pytorch"`, default `"onnx"`)
  - `default_voice` (string, default `"af_heart"`)
  - `sample_rate` (u32, default `24000`)
  - `speed` (f32, default `1.0`)
  - `preload` (bool, default `false`)
- **Request `meta` overrides**: `voice`, `speed`.
- **Memory Release**: Kills and reaps the Python worker on `Cancel`, `SUSPEND`, and `HALT`.

---

## 5. Sano TTS (`voicy_sanotts_adapter`)

- **Dependencies**: `pip install sanotts`.
- **Worker Override**: `settings.worker_script` or `VOICY_SANOTTS_WORKER`.
- **Settings Keys (`[adapters.settings]`)**:
  - `python_bin` (string, default `"python3"`)
  - `worker_script` (optional string path to `worker.py`)
  - `default_voice` (string, default `"heart-nano"`)
  - `model_dir` (optional string)
  - `sample_rate` (u32, default `24000`; overridden by worker `load`/`E` `sample_rate`)
  - `preload` (bool, default `false`)
- **Request `meta` overrides**: `voice`.
- **Memory Release**: Kills and reaps the Python worker on `Cancel`, `SUSPEND`, and `HALT`.

---

## 6. Supertonic TTS (`voicy_supertonic_tts_adapter`)

- **Model**: `supertone-oss-archive/supertonic-py` (archived repo — pin a specific commit/tag).
- **Worker Override**: `settings.worker_script` or `VOICY_SUPERTONIC_WORKER`.
- **Settings Keys (`[adapters.settings]`)**:
  - `python_bin` (string, default `"python3"`)
  - `worker_script` (optional string path to `worker.py`)
  - `model_dir` (optional string)
  - `default_voice` (string, alias `voice`, default `"M1"`)
  - `lang` (string, alias `language`, default `"en"`)
  - `speed` (f32, default `1.05`)
  - `steps` (u32, default `5`)
  - `sample_rate` (u32, default `24000`; overridden by worker `load`/`E` `sample_rate`)
  - `preload` (bool, default `false`)
- **Request `meta` overrides**: `voice`, `lang`/`language`, `speed`, `steps`.
- **Warm Reuse & Memory Release**: Keeps the loaded worker alive across sequential requests with matching settings; kills and reaps immediately on `Cancel`, `SUSPEND`, and `HALT`.

---

## 7. Zonos-3 TTS (`voicy_zonos3_tts_adapter`)

- **Model**: `Zyphra/ZONOS3-Mini` (requires `zonos3-server` or `zonos3-cli`).
- **Settings Keys (`[adapters.settings]`)**:
  - `mode` (`"server"` or `"cli"`, default `"server"`)
  - `server_bin` (string, default `"zonos3-server"`)
  - `cli_bin` (string, default `"zonos3-cli"`)
  - `model_dir` (string, default `"/models/zonos3"`)
  - `backbone` (optional string)
  - `zac` (optional string, default `"zac-keep2.gguf"`)
  - `device` (string, `"auto"`, `"gpu"`, or `"cpu"`, default `"auto"`)
  - `port` (u16, default `0` for ephemeral free port)
  - `default_voice` (optional string)
  - `reference_audio_path` (optional string path for zero-shot cloning in server mode)
  - `sample_rate` (u32, default `44100`)
  - `timeout_secs` (u64, default `120`)
  - `startup_timeout_secs` (u64, default `60`)
  - `preload` (bool, default `false`)
- **Request `meta` overrides**: `voice` (server mode).
- **Memory Release**: Kills and reaps `zonos3-server` and any active `zonos3-cli` process immediately on `Cancel`, `SUSPEND`, and `HALT`.
