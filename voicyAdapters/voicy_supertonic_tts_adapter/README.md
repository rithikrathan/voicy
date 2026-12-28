# Supertonic TTS Adapter

Offline text-to-speech using the Supertonic model through a Python worker. The upstream supertonic-py repository is archived, so pin a known commit or tag when installing.

## 1. Overview

- Binary: `voicy_supertonic_tts_adapter`
- Stage: TTS
- Type: Local, Python worker

## 2. Requirements

- Python 3 with supertonic-py installed from a pinned commit of https://github.com/supertone-oss-archive/supertonic-py.git
- A Supertonic model directory.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| python_bin | string | python3 | Python executable used for the worker. |
| worker_script | string | bundled worker.py | Override path to the Python worker script. |
| model_dir | string | unset | Path to the model directory. |
| default_voice | string | M1 | Default voice. The alias voice is also accepted. |
| lang | string | en | Language code. The alias language is also accepted. |
| speed | number | 1.05 | Speaking speed multiplier. |
| steps | integer | 5 | Diffusion steps. |
| sample_rate | integer | 24000 | Output sample rate in hertz. The worker-reported rate takes precedence when present. |
| preload | boolean | false | Load the model at startup instead of on first request. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- VOICY_SUPERTONIC_WORKER overrides the Python worker script path.
- Per-request metadata: voice, lang (or language), speed, and steps override settings per request.

## 5. Example Configuration

```toml
[[adapters]]
name = "supertonic-tts-local"
bin_path = "/home/user/.local/lib/voicy/adapters/voicy_supertonic_tts_adapter/voicy_supertonic_tts_adapter"
stage = "TTS"
is_primary = false
enabled = false
[adapters.settings]
python_bin = "python3"
model_dir = "/home/user/.local/share/voicy/models/supertonic"
default_voice = "M1"
lang = "en"
speed = 1.05
steps = 5
sample_rate = 24000
preload = false
```

## 6. Runtime Behavior

- Keeps the loaded worker alive across sequential requests with matching settings, and kills and reaps it immediately on Cancel, Suspend, and Halt.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_supertonic_tts_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
