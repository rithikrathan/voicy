# Whisper ONNX Adapter

Offline speech-to-text using sherpa-onnx INT8 Whisper models. It accepts 16 kHz mono audio, supports multiple named models with per-request selection, and releases all model memory on suspend and halt.

## 1. Overview

- Binary: `voicy_whisper_onnx_adapter`
- Stage: STT
- Type: Local, sherpa-onnx

## 2. Requirements

- sherpa-onnx runtime libraries, installed automatically by the sherpa-rs build or copied next to the binary by the installer.
- A Whisper model directory containing encoder, decoder, and tokens files.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| default_model | string | unset | Alias under adapters.models selected when a request does not name a model. |
| provider | string | unset | Execution provider, for example cpu. |
| num_threads | integer | CPU thread count | Inference threads. |
| tail_paddings | integer | 0 | Tail padding passed to the recognizer. |
| debug | boolean | false | Enable recognizer debug output. |
| default_language | string | en | Language used when a request does not specify one. |

## 4. Adding Models

Each entry under adapters.models is one named model. The next section shows the fields.

- path (alias model_dir): directory containing the encoder, decoder, and tokens files.
- Optional per-model overrides: encoder, decoder, tokens, language, num_threads.

Download a model from the sherpa-onnx releases, for example sherpa-onnx-whisper-distil-small.en, extract it under the models directory (default ~/.local/share/voicy/models), and add an entry pointing at it. Select the model per request with meta.model or as default_model.

## 5. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- Per-request metadata: model selects a named model entry; language overrides the default language.

## 6. Example Configuration

```toml
[[adapters]]
name = "whisper-onnx-local"
bin_path = "/home/user/.local/bin/voicy_whisper_onnx_adapter"
stage = "STT"
is_primary = true
enabled = true
[adapters.settings]
default_model = "distil-small.en"
num_threads = 4
default_language = "en"
[adapters.models."distil-small.en"]
path = "/home/user/.local/share/voicy/models/sherpa-onnx-whisper-distil-small.en"
```

## 7. Runtime Behavior

- Drops the ONNX recognizer handles immediately on Suspend and Halt, releasing model memory.
- Requests must be 16 kHz mono audio; the core pipeline sends audio in that form.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 8. Building and Testing

```bash
cargo build -p voicy_whisper_onnx_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
