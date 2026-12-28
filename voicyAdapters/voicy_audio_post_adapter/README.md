# Audio Postprocess Adapter

Post-synthesis audio stage that runs after text-to-speech and before playback. It applies gain, optional soft limiting, optional DC blocking, and an optional fade-in. Multiple registered instances chain in order.

## 1. Overview

- Binary: `voicy_audio_post_adapter`
- Stage: AudioPostprocess
- Type: Local, built-in code

## 2. Requirements

- None beyond the core daemon.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| gain | number | 1.0 | Linear gain applied to all samples. |
| soft_limit | boolean | true | Soft-limit samples to prevent clipping after gain. |
| dc_block | boolean | false | Remove DC offset from the signal. |
| fade_in_ms | integer | 0 | Fade-in length at the start of the clip, in milliseconds. Zero disables it. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.

## 5. Example Configuration

```toml
[[adapters]]
name = "audio-post"
bin_path = "/home/user/.local/bin/voicy_audio_post_adapter"
stage = "AudioPostprocess"
is_primary = false
enabled = true
[adapters.settings]
gain = 1.1
fade_in_ms = 10
```

## 6. Runtime Behavior

- Stateless and safe to chain.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_audio_post_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
