# STT Rework Plan (`transcribe.cpp` + `sherpa-onnx` Legacy)

## Goal
Support `transcribe-cpp` (GGUF / ggml runtime) alongside the existing `sherpa-rs` (`sherpa-onnx`) Whisper engine, selectable per model profile in `config.toml`.

## Design

### 1. Per-Model Engine Selection (`src/config.rs`)
Add an `engine` field to `ModelProfile` under `[models.<name>]`:
- `"sherpa_onnx"` (default for backwards compatibility with existing `config.toml` profiles)
- `"transcribe_cpp"`

When `active_model` is switched, the corresponding `SttEngine` implementation is instantiated automatically from that model's `engine` field.

### 2. `transcribe-cpp` Engine (`src/stt/engine/transcribe_cpp.rs`)
- Add `transcribe-cpp` (from `/mnt/sda4/transcribe.cpp/bindings/rust/transcribe-cpp`) to `Cargo.toml` with backend feature flags (`vulkan`, `cuda`, `rocm`, or CPU).
- Implement `SttEngine` for `TranscribeCppEngine`:
  - Load single `.gguf` model file via `transcribe_cpp::Model::load(&profile.path)?.session()?`.
  - Run inference on 16 kHz mono `f32` samples via `session.run(samples, &RunOptions::default())`.
- Wire `"transcribe_cpp"` and `"sherpa_onnx"` in `src/stt/mod.rs` (`create_engine`).
