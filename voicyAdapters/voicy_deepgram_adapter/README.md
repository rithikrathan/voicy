# Deepgram Adapter

Deepgram speech-to-text and text-to-speech over HTTP. Register separate entries for transcription and synthesis stages.

## 1. Overview

- Binary: `voicy_deepgram_adapter`
- Stage: STT, TTS
- Type: Cloud HTTP API, multi-stage

## 2. Requirements

- A Deepgram API key in the environment variable named by api_key_env.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| base_url | string | https://api.deepgram.com/v1 | API root URL. |
| api_key_env | string | DEEPGRAM_API_KEY | Environment variable holding the API key. |
| stt_model | string | nova-2 | Speech-to-text model. |
| tts_model | string | aura-asteria-en | Text-to-speech model. |
| language | string | unset | Language sent as a query parameter on STT. |
| smart_format | boolean | true | Enable Deepgram smart formatting on STT. |
| punctuate | boolean | true | Enable punctuation on STT. |
| sample_rate | integer | 24000 | Output sample rate in hertz for TTS. |
| timeout_secs | integer | 60 | Request timeout in seconds. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- VOICY_ADAPTER_STAGE selects the stage when --stage is not passed.
- The variable named by api_key_env holds the API key.
- Per-request metadata: model overrides the STT model; voice or model overrides the TTS voice or model.

## 5. Example Configuration

```toml
[[adapters]]
name = "deepgram-stt"
bin_path = "/home/user/.local/bin/voicy_deepgram_adapter"
stage = "STT"
is_primary = false
enabled = false
args = ["--stage", "STT"]
[adapters.settings]
base_url = "https://api.deepgram.com/v1"
stt_model = "nova-2"
api_key_env = "DEEPGRAM_API_KEY"
smart_format = true
punctuate = true
```

## 6. Runtime Behavior

- HTTP calls run on a worker thread so Ping, Cancel, Suspend, and Halt stay responsive during requests.
- TTS streams until the true end of the response body.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_deepgram_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
