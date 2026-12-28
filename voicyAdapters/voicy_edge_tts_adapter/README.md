# Edge TTS Adapter

Text-to-speech through the edge-tts command line tool, backed by Microsoft Edge online voices. It streams converted audio, retries failed attempts with backoff, and kills its child processes on cancel.

## 1. Overview

- Binary: `voicy_edge_tts_adapter`
- Stage: TTS
- Type: Cloud-backed local binary, Microsoft Edge voices

## 2. Requirements

- Python package: pip install edge-tts
- ffmpeg on PATH (or set ffmpeg_bin).

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| edge_bin | string | edge-tts | Path or name of the edge-tts executable. |
| ffmpeg_bin | string | ffmpeg | Path or name of the ffmpeg executable. |
| voice | string | en-US-AvaNeural | Default voice. |
| missing_voice_policy | string | fallback | fallback uses the default voice; error fails the request. |
| rate | string | +5% | Speaking rate adjustment such as +5% or -10%. |
| max_retries | integer | 3 | Retries per synthesis attempt. |
| retry_backoff_ms | integer | 400 | Delay between retries in milliseconds. |
| append_flush | boolean | false | Append a flush sentence to short inputs. |
| output_sample_rate | integer | 24000 | Output sample rate in hertz. |
| chunk_samples | integer | 4096 | Audio chunk size in samples. |

## 4. Adding Models

There are no local model files. Voices are selected by name. List available voices with edge-tts --list-voices, then set voice in settings or per request with --voice. This adapter requires network access to the Edge speech service.

## 5. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- Per-request metadata: voice selects the voice; rate overrides the speaking rate.

## 6. Example Configuration

```toml
[[adapters]]
name = "edge-tts"
bin_path = "/home/user/.local/bin/voicy_edge_tts_adapter"
stage = "TTS"
is_primary = false
enabled = false
[adapters.settings]
voice = "en-US-AvaNeural"
rate = "+5%"
output_sample_rate = 24000
```

## 7. Runtime Behavior

- Kills and reaps the edge-tts and ffmpeg child processes on Cancel and Halt and removes its temporary files.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 8. Building and Testing

```bash
cargo build -p voicy_edge_tts_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
