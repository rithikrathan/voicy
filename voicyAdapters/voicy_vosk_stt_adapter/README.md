# Vosk Adapter

Offline speech-to-text using the Vosk speech recognition library through a Python worker process. It is a lightweight alternative for small-footprint setups and languages where Vosk models are available.

## 1. Overview

- Binary: `voicy_vosk_stt_adapter`
- Stage: STT
- Type: Local, Python worker

## 2. Requirements

- Python 3 with the vosk package: pip install vosk
- An extracted Vosk model directory from https://alphacephei.com/vosk/models

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| python_bin | string | python3 | Python executable used for the worker. |
| worker_script | string | bundled worker.py | Override path to the Python worker script. |
| model_dir | string | required | Absolute path to the extracted Vosk model directory. |
| sample_rate | integer | 16000 | Expected input sample rate in hertz. |
| words | boolean | false | Include word-level timestamps in the result. |
| grammar | array of strings | unset | Optional recognition grammar. |
| preload | boolean | false | Load the model at startup instead of on first request. |

## 4. Adding Models

Named entries under adapters.models carry a path or model_dir field, selected per request with meta.model.

## 5. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- VOICY_VOSK_WORKER overrides the Python worker script path.
- Per-request metadata: model selects a named model entry.

## 6. Example Configuration

```toml
[[adapters]]
name = "vosk-local"
bin_path = "/home/user/.local/lib/voicy/adapters/voicy_vosk_stt_adapter/voicy_vosk_stt_adapter"
stage = "STT"
is_primary = false
enabled = false
[adapters.settings]
python_bin = "python3"
model_dir = "/home/user/.local/share/voicy/models/vosk-model-small-en-us-0.15"
sample_rate = 16000
words = false
preload = false
```

## 7. Runtime Behavior

- Kills and reaps the Python worker immediately on Cancel, Suspend, and Halt.
- The worker is installed next to the binary under python/worker.py by the installer.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 8. Building and Testing

```bash
cargo build -p voicy_vosk_stt_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
