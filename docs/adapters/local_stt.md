# Local STT Adapters

This guide covers installation, model downloads, settings keys, licenses, and memory-release guarantees for all local Speech-to-Text (STT) adapters supported by Voicy.

---

## 1. Whisper ONNX STT (`voicy_whisper_onnx_adapter`)

- **Engine**: `sherpa-onnx` INT8 Whisper implementation.
- **Licenses**: MIT / Apache-2.0.
- **Settings Keys (`settings.*`)**:
  - `model_dir`: Absolute path to sherpa-onnx whisper model directory (containing encoder, decoder, tokens, and model configuration).
  - `num_threads`: Number of CPU threads to use (default: `4`).
- **Memory Release**: Drops ONNX session handles and model weights immediately upon transitioning to `SUSPEND` or `HALT`.

---

## 2. Transcribe.cpp STT (`voicy_transcribe_cpp_adapter`)

- **Engine**: `handy-computer/transcribe.cpp` (`transcribe-cpp` v0.6.0 crate).
- **License**: MIT.
- **Supported Models**: GGUF/GGML format models covering 16+ model families (including Whisper, Parakeet, GigaAM, and Cohere Transcribe 2).
- **Cargo Build Features**:
  - `--features native`: Default CPU-accelerated build.
  - `--features vulkan`: Vulkan GPU acceleration.
  - `--features cuda`: CUDA GPU acceleration (requires NVIDIA CUDA toolkit).
  - `--features metal`: Apple Metal acceleration (macOS).
  - `--features openmp`: OpenMP parallelization.
  - Requires CMake and a C++ compiler toolchain during build.
- **Settings Keys (`settings.*`)**:
  - `model_path`: Absolute path to the `.gguf` model file.
  - `language`: Target language code (e.g., `en`).
  - `beam_size`: Beam search size (default: `5`).
- **Memory Release**: Drops Rust model handles and frees native memory allocations instantly on `Suspend`.

---

## 3. Vosk STT (`voicy_vosk_stt_adapter`)

- **Engine**: `alphacep/vosk-api` (~50 MB lightweight models, supporting 20+ languages).
- **License**: Apache-2.0.
- **Installation**: `pip install vosk` (bundles `libvosk`, eliminating manual `.so` or dynamic library linking headaches).
- **Model Download**: Download small or large models from [Alpha Cephei Vosk Models](https://alphacephei.com/vosk/models).
- **Settings Keys (`settings.*`)**:
  - `model_path`: Absolute path to the extracted Vosk model directory.
- **Memory Release**: Terminates Python subprocess and unloads model graph on `Suspend`.
