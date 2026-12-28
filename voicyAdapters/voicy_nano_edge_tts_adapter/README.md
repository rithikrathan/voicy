# Nano Edge TTS Adapter

Offline text-to-speech using the Nano Edge TTS ONNX model through a Python worker. A small-footprint local alternative in the same model family as the managed Edge voices.

## 1. Overview

- Binary: `voicy_nano_edge_tts_adapter`
- Stage: TTS
- Type: Local, Python worker

## 2. Requirements

- Python 3 with onnxruntime, safetensors, and numpy: pip install onnxruntime safetensors numpy
- A Nano Edge TTS model directory.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| python_bin | string | python3 | Python executable used for the worker. |
| worker_script | string | bundled worker.py | Override path to the Python worker script. |
| model_dir | string | required | Path to the model directory. |
| backend | string | onnx | onnx or pytorch. |
| default_voice | string | af_heart | Default voice. |
| sample_rate | integer | 24000 | Output sample rate in hertz. |
| speed | number | 1.0 | Speaking speed multiplier. |
| preload | boolean | false | Load the model at startup instead of on first request. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- VOICY_NANO_EDGE_WORKER overrides the Python worker script path.
- Per-request metadata: voice and speed override settings per request.

## 5. Example Configuration

```toml
[[adapters]]
name = "nano-edge-tts-local"
bin_path = "/home/user/.local/lib/voicy/adapters/voicy_nano_edge_tts_adapter/voicy_nano_edge_tts_adapter"
stage = "TTS"
is_primary = false
enabled = false
[adapters.settings]
python_bin = "python3"
model_dir = "/home/user/.local/share/voicy/models/nano-edge-tts"
backend = "onnx"
default_voice = "af_heart"
sample_rate = 24000
speed = 1.0
preload = false
```

## 6. Runtime Behavior

- Kills and reaps the Python worker immediately on Cancel, Suspend, and Halt.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_nano_edge_tts_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
