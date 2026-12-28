# OpenAI-Compatible Adapter

One binary that works at four stages against any OpenAI-compatible HTTP API: speech recognition, speech synthesis, and LLM-based text pre and post processing. Works with OpenAI, Groq, OpenRouter, Ollama, LM Studio, llama.cpp, and vLLM.

## 1. Overview

- Binary: `voicy_openai_compat_adapter`
- Stage: STT, TTS, TextPreprocess, TextPostprocess
- Type: Cloud and local HTTP APIs, multi-stage

## 2. Requirements

- Network access to the configured base_url, unless the server runs locally.
- An API key in the environment for hosted services. Local keyless servers need none.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| base_url | string | https://api.openai.com/v1 | API root URL. |
| api_key_env | string | OPENAI_API_KEY | Name of the environment variable holding the API key. Unset, empty, or null disables the Authorization header for keyless local servers. |
| model | string | stage default | Model name. Defaults: whisper-1 for STT, gpt-4o-mini-tts for TTS, gpt-4o-mini for chat stages. |
| voice | string | alloy | Default TTS voice. |
| response_format | string | pcm | TTS response format: pcm or wav. |
| sample_rate | integer | 24000 | Output sample rate in hertz for TTS. |
| language | string | unset | Language forwarded on STT requests. |
| prompt | string | unset | Prompt forwarded on STT requests. |
| system_prompt | string | unset | System prompt for the chat stages, overriding the stage default. |
| temperature | number | unset | Temperature forwarded on chat completions. |
| timeout_secs | integer | 60 | Request timeout in seconds. |
| extra_headers | map | empty | Additional HTTP headers as string key and value pairs. |
| speed | number | unset | Speaking speed forwarded on TTS requests. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.
- VOICY_ADAPTER_STAGE selects the stage when --stage is not passed.
- The variable named by api_key_env holds the API key.
- Per-request metadata: model overrides the model at every stage; voice overrides the TTS voice.

## 5. Example Configuration

```toml
[[adapters]]
name = "openai-tts"
bin_path = "/home/user/.local/bin/voicy_openai_compat_adapter"
stage = "TTS"
is_primary = false
enabled = false
args = ["--stage", "TTS"]
[adapters.settings]
base_url = "https://api.openai.com/v1"
model = "gpt-4o-mini-tts"
voice = "alloy"
response_format = "pcm"
sample_rate = 24000
api_key_env = "OPENAI_API_KEY"
```

## 6. Runtime Behavior

- Register one entry per stage; the --stage argument or VOICY_ADAPTER_STAGE selects the active stage, defaulting to TTS.
- HTTP calls run on a worker thread so Ping, Cancel, Suspend, and Halt stay responsive during requests.
- For a keyless local server such as Ollama, point base_url at http://localhost:11434/v1 and omit api_key_env.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_openai_compat_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
