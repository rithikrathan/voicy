# ElevenLabs Adapter

ElevenLabs text-to-speech streaming and speech-to-text over HTTP. Register separate entries per stage.

## 1. Overview

- Binary: `voicy_elevenlabs_adapter`
- Stage: TTS, STT
- Type: Cloud HTTP API, multi-stage

## 2. Requirements

- An ElevenLabs API key in the environment variable named by api_key_env.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| base_url | string | https://api.elevenlabs.io/v1 | API root URL. |
| api_key_env | string | ELEVENLABS_API_KEY | Environment variable holding the API key. |
| voice_id | string | 21m00Tcm4TlvDq8ikWAM | Default TTS voice identifier. |
| tts_model | string | eleven_flash_v2_5 | Text-to-speech model. |
| stt_model | string | scribe_v1 | Speech-to-text model. |
| language | string | unset | Language forwarded as language_code on STT. |
| output_format | string | pcm_24000 | TTS output format: pcm_16000, pcm_22050, pcm_24000, or pcm_44100. |
| stability | number | unset | Voice stability setting. |
| similarity_boost | number | unset | Voice similarity boost setting. |
| timeout_secs | integer | 60 | Request timeout in seconds. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- VOICY_ADAPTER_STAGE selects the stage when --stage is not passed.
- The variable named by api_key_env holds the API key.
- Per-request metadata: voice and model override TTS selection; model and language override STT selection.

## 5. Example Configuration

```toml
[[adapters]]
name = "elevenlabs-tts"
bin_path = "/home/user/.local/bin/voicy_elevenlabs_adapter"
stage = "TTS"
is_primary = false
enabled = false
args = ["--stage", "TTS"]
[adapters.settings]
base_url = "https://api.elevenlabs.io/v1"
tts_model = "eleven_flash_v2_5"
voice_id = "21m00Tcm4TlvDq8ikWAM"
output_format = "pcm_24000"
api_key_env = "ELEVENLABS_API_KEY"
```

## 6. Runtime Behavior

- HTTP calls run on a worker thread so Ping, Cancel, Suspend, and Halt stay responsive during requests.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_elevenlabs_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
