# Phonon TTS Adapter

Offline text-to-speech using the ptts runtime (Gradium Phonon). It streams synthesized audio in chunks so playback can start on the first decoded audio, supports multiple named models and voices, and releases model memory on suspend and halt.

## 1. Overview

- Binary: `voicy_phonon_tts_adapter`
- Stage: TTS
- Type: Local, ptts

## 2. Requirements

- A Phonon model directory containing config.json, model.q8.gguf, tokenizer.json, and a default voice file.
- Voice files in a voices directory (the phonon-voices collection from Hugging Face).

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| default_model | string | unset | Alias under adapters.models selected when a request does not name a model. |
| default_voice | string | unset | Voice used when a request does not name one. |
| missing_voice_policy | string | fallback | fallback uses the default voice; error fails the request. |
| temperature | number | unset | Sampling temperature. |
| seed | integer | unset | Random seed. |
| cfg_coef | number | unset | Classifier-free guidance coefficient. |
| max_tokens_per_chunk | integer | unset | Maximum tokens synthesized per chunk. |
| chunk_samples | integer | unset | Audio chunk size in samples. |
| model_dir | string | unset | Shortcut model directory when only one model is configured. |

## 4. Adding Models

Each entry under adapters.models is one named model. Fields: model_dir (alias path), config_file, model_file, tokenizer_file, default_voice_file, voices_dir.

Download the model files from https://huggingface.co/gradium/phonon-31m-en (config.json, model.q8.gguf, tokenizer.json, default-voice.safetensors) into a versioned directory such as ~/.local/share/voicy/models/phonon-31m-en, and download the voice collection from https://huggingface.co/gradium/phonon-voices into its voices subdirectory. Phonon 40M EN is also published by Gradium under a non-commercial license and requires a Hugging Face token; Phonon 31M EN is Apache-2.0.

## 5. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- Per-request metadata: voice selects the voice, model selects a named model entry, and options carries temperature, seed, and other generation settings.

## 6. Example Configuration

```toml
[[adapters]]
name = "phonon-tts-local"
bin_path = "/home/user/.local/bin/voicy_phonon_tts_adapter"
stage = "TTS"
is_primary = true
enabled = true
[adapters.settings]
default_model = "phonon-31m-en"
default_voice = "Alba"
[adapters.models."phonon-31m-en"]
model_dir = "/home/user/.local/share/voicy/models/phonon-31m-en"
```

## 7. Runtime Behavior

- Drops loaded model handles on Suspend and Halt.
- Streamed chunks reach playback as they are decoded, keeping first-audio latency low.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 8. Building and Testing

```bash
cargo build -p voicy_phonon_tts_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
