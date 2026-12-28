# Local STT Adapters

Installation, model configuration, exact `settings.*` keys, and memory-release guarantees for Voicy's local Speech-to-Text (STT) adapters.

---

## 1. Whisper ONNX STT (`voicy_whisper_onnx_adapter`)

- **Engine**: `sherpa-onnx` INT8 Whisper runtime (MIT / Apache-2.0).
- **Settings Keys (`[adapters.settings]`)**:
  - `default_model` (optional string, alias under `[adapters.models.<alias>]`)
  - `provider` (optional string, e.g. `"cpu"`)
  - `num_threads` (i32, default CPU thread count)
  - `tail_paddings` (i32, default `0`)
  - `debug` (bool, default `false`)
  - `default_language` (string, default `"en"`)
- **Model Entries (`[adapters.models.<alias>]`)**:
  - `path` (string, alias `model_dir`): directory containing encoder, decoder, and tokens files
  - Optional overrides: `encoder`, `decoder`, `tokens`, `language`, `num_threads`
- **Memory Release**: Drops ONNX recognizer handles immediately on `SUSPEND` and `HALT`.

---

## 2. Transcribe.cpp STT (`voicy_transcribe_cpp_adapter`)

- **Engine**: `handy-computer/transcribe.cpp` (`transcribe-cpp` v0.6.0, MIT).
- **Cargo Build Features**: Build with `--features native` to enable real `transcribe_cpp::Model` inference (without `--features native`, requests return error code `501`). Also requires CMake and a C++ toolchain for native builds.
- **Settings Keys (`[adapters.settings]`)**:
  - `model_path` (string, default `"models/ggml-model.bin"`)
  - `language` (optional string, e.g. `"en"`)
  - `threads` (optional u32)
  - `backend` (string, default `"auto"`)
  - `preload` (bool, default `false`)
- **Model Overrides (`[adapters.models.<alias>]`)**:
  - `path` (string): selected when a request passes `meta.model = "<alias>"`.
- **Memory Release**: Drops `Model`/`Session` (`self.model = None`) on `SUSPEND` (staying in `SUSPEND` until `Resume`) and `HALT`.

---

## 3. Vosk STT (`voicy_vosk_stt_adapter`)

- **Engine**: `alphacep/vosk-api` (Apache-2.0) via `python/worker.py` (JSON-lines + raw `I16LE` mono PCM byte count on stdin).
- **Installation**: `pip install vosk` (bundles `libvosk`). Download models from [Alpha Cephei Vosk Models](https://alphacephei.com/vosk/models).
- **Worker Script Override**: `settings.worker_script` or `VOICY_VOSK_WORKER`; otherwise resolves `<exe_dir>/python/worker.py`.
- **Settings Keys (`[adapters.settings]`)**:
  - `python_bin` (string, default `"python3"`)
  - `worker_script` (optional string path to `worker.py`)
  - `model_dir` (string, absolute path to extracted Vosk model directory)
  - `sample_rate` (u32, default `16000`)
  - `words` (bool, default `false`)
  - `grammar` (optional array of strings)
  - `preload` (bool, default `false`)
- **Model Overrides (`[adapters.models.<alias>]`)**:
  - `path` or `model_dir` (string): selected when a request passes `meta.model = "<alias>"`.
- **Memory Release**: Immediately kills and reaps the Python worker subprocess on `Cancel`, `SUSPEND`, and `HALT` without holding worker locks during blocking I/O.
