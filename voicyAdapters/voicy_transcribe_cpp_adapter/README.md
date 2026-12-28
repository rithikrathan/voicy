# Transcribe.cpp Adapter

Offline speech-to-text using the transcribe.cpp ggml runtime. It loads a single GGUF model file and runs inference through the Rust transcribe-cpp bindings when built with the native feature.

## 1. Overview

- Binary: `voicy_transcribe_cpp_adapter`
- Stage: STT
- Type: Local, ggml runtime

## 2. Requirements

- A GGUF model file for transcribe.cpp.
- CMake and a C++ toolchain, only when building with the native feature.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| model_path | string | models/ggml-model.bin | Path to the GGUF model file. |
| language | string | unset | Recognition language, for example en. |
| threads | integer | unset | Inference thread count. |
| backend | string | auto | Backend selection passed to the runtime. |
| preload | boolean | false | Load the model at startup instead of on first request. |

## 4. Adding Models

Named entries under adapters.models carry a path field. A request with meta.model set to an alias loads that model file instead of model_path.

## 5. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- Per-request metadata: model selects a named model entry.

## 6. Example Configuration

```toml
[[adapters]]
name = "transcribe-cpp-local"
bin_path = "/home/user/.local/bin/voicy_transcribe_cpp_adapter"
stage = "STT"
is_primary = false
enabled = false
[adapters.settings]
model_path = "/home/user/.local/share/voicy/models/ggml-model.bin"
language = "en"
backend = "auto"
preload = false
```

## 7. Runtime Behavior

- Build with cargo build --features native to enable real inference. Without the native feature, requests return error 501.
- GPU features are available at build time: vulkan, cuda, metal, openmp.
- Drops the native model and session on Suspend and Halt, releasing model memory.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 8. Building and Testing

```bash
cargo build -p voicy_transcribe_cpp_adapter --features native
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
