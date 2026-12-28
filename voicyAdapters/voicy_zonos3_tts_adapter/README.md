# Zonos-3 TTS Adapter

Offline text-to-speech using Zyphra ZONOS3-Mini through an external zonos3 server or CLI binary. Supports server mode with streaming over a local HTTP endpoint and one-shot CLI mode.

## 1. Overview

- Binary: `voicy_zonos3_tts_adapter`
- Stage: TTS
- Type: Local, external server or CLI

## 2. Requirements

- The zonos3-server or zonos3-cli executable for ZONOS3-Mini, on PATH or set with server_bin / cli_bin.
- Model files including the ZAC weights (default zac-keep2.gguf) in model_dir.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| mode | string | server | server or cli. |
| server_bin | string | zonos3-server | Path or name of the server executable. |
| cli_bin | string | zonos3-cli | Path or name of the CLI executable. |
| model_dir | string | /models/zonos3 | Directory containing the model files. |
| backbone | string | unset | Optional backbone model override. |
| zac | string | zac-keep2.gguf | ZAC weights file name inside model_dir. |
| device | string | auto | auto, gpu, or cpu. |
| port | integer | 0 | Server port. Zero selects a free ephemeral port. |
| default_voice | string | unset | Default voice for server mode. |
| reference_audio_path | string | unset | Reference audio for zero-shot voice cloning in server mode. |
| sample_rate | integer | 44100 | Output sample rate in hertz. |
| timeout_secs | integer | 120 | Request timeout in seconds. |
| startup_timeout_secs | integer | 60 | Server startup timeout in seconds. |
| preload | boolean | false | Start the server at adapter startup. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- Per-request metadata: voice selects the voice in server mode.

## 5. Example Configuration

```toml
[[adapters]]
name = "zonos3-tts-local"
bin_path = "/home/user/.local/bin/voicy_zonos3_tts_adapter"
stage = "TTS"
is_primary = false
enabled = false
[adapters.settings]
mode = "server"
server_bin = "zonos3-server"
cli_bin = "zonos3-cli"
model_dir = "/home/user/.local/share/voicy/models/zonos3"
zac = "zac-keep2.gguf"
device = "auto"
port = 0
sample_rate = 44100
timeout_secs = 120
startup_timeout_secs = 60
preload = false
```

## 6. Runtime Behavior

- Kills and reaps the zonos3 server and any active CLI process immediately on Cancel, Suspend, and Halt.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_zonos3_tts_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
