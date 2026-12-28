# Sano TTS Adapter

Offline text-to-speech using the sanoTTS Python package through a worker process.

## 1. Overview

- Binary: `voicy_sanotts_adapter`
- Stage: TTS
- Type: Local, Python worker

## 2. Requirements

- Python 3 with the sanotts package: pip install sanotts

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| python_bin | string | python3 | Python executable used for the worker. |
| worker_script | string | bundled worker.py | Override path to the Python worker script. |
| default_voice | string | heart-nano | Default voice. |
| model_dir | string | unset | Optional model directory override. |
| sample_rate | integer | 24000 | Output sample rate in hertz. The worker-reported rate takes precedence when present. |
| preload | boolean | false | Load the model at startup instead of on first request. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- VOICY_SANOTTS_WORKER overrides the Python worker script path.
- Per-request metadata: voice overrides the default voice per request.

## 5. Example Configuration

```toml
[[adapters]]
name = "sano-tts-local"
bin_path = "/home/user/.local/lib/voicy/adapters/voicy_sanotts_adapter/voicy_sanotts_adapter"
stage = "TTS"
is_primary = false
enabled = false
[adapters.settings]
python_bin = "python3"
default_voice = "heart-nano"
sample_rate = 24000
preload = false
```

## 6. Runtime Behavior

- Kills and reaps the Python worker immediately on Cancel, Suspend, and Halt.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_sanotts_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
