# Kokoro TTS Adapter

Offline text-to-speech using the Kokoro 82M model through a Python worker. Supports the ONNX backend by default and an optional PyTorch backend, with many built-in voices.

## 1. Overview

- Binary: `voicy_kokoro_tts_adapter`
- Stage: TTS
- Type: Local, Python worker

## 2. Requirements

- Python 3 with kokoro-onnx: pip install kokoro-onnx (or kokoro for the PyTorch backend).
- espeak-ng is recommended for text normalization.
- The model file kokoro-v1.0.onnx and voices file voices-v1.0.bin from hexgrad/Kokoro-82M.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| python_bin | string | python3 | Python executable. Falls back to VOICY_PYTHON_BIN. |
| worker_script | string | bundled worker.py | Override path to the Python worker script. |
| model_path | string | kokoro-v1.0.onnx | Path to the ONNX model file. |
| voices_path | string | voices-v1.0.bin | Path to the voices file. |
| backend | string | onnx | onnx or pytorch. |
| default_voice | string | af_heart | Default voice. |
| language | string | en-us | Language code. |
| speed | number | 1.0 | Speaking speed multiplier. |
| sample_rate | integer | 24000 | Output sample rate in hertz. |
| preload | boolean | false | Load the model at startup instead of on first request. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- VOICY_KOKORO_WORKER overrides the Python worker script path.
- VOICY_PYTHON_BIN sets the default Python executable.
- Per-request metadata: voice, speed, and lang override settings per request.

## 5. Example Configuration

```toml
[[adapters]]
name = "kokoro-tts-local"
bin_path = "/home/user/.local/lib/voicy/adapters/voicy_kokoro_tts_adapter/voicy_kokoro_tts_adapter"
stage = "TTS"
is_primary = false
enabled = false
[adapters.settings]
python_bin = "python3"
model_path = "/home/user/.local/share/voicy/models/kokoro/kokoro-v1.0.onnx"
voices_path = "/home/user/.local/share/voicy/models/kokoro/voices-v1.0.bin"
backend = "onnx"
default_voice = "af_heart"
language = "en-us"
speed = 1.0
sample_rate = 24000
preload = false
```

## 6. Runtime Behavior

- Kills and reaps the Python worker immediately on Cancel, Suspend, and Halt.
- The worker is installed next to the binary under python/worker.py by the installer.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_kokoro_tts_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
