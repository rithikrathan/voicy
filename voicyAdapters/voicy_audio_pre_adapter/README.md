# Audio Preprocess Adapter

Deterministic audio cleanup stage that runs before speech-to-text. It applies a high-pass filter, peak normalization, pre-emphasis, and silence trimming with padding, mirroring the core preprocess defaults. Multiple registered instances chain in order.

## 1. Overview

- Binary: `voicy_audio_pre_adapter`
- Stage: AudioPreprocess
- Type: Local, built-in code

## 2. Requirements

- None beyond the core daemon.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| enable_preprocessing | boolean | true | Master switch for the whole preprocessing chain. |
| enable_high_pass | boolean | true | Enable the high-pass filter. |
| high_pass_hz | number | 80.0 | High-pass filter cutoff frequency in hertz. |
| enable_peak_norm | boolean | true | Normalize the peak level toward target_peak. |
| target_peak | number | 0.90 | Target peak amplitude after normalization. |
| enable_pre_emphasis | boolean | true | Enable pre-emphasis filtering. |
| pre_emphasis_alpha | number | 0.97 | Pre-emphasis coefficient. |
| enable_silence_trim | boolean | true | Trim leading and trailing silence. |
| threshold | number | 0.015 | Silence detection threshold. |
| frame_ms | integer | 30 | Analysis frame size in milliseconds. |
| pad_ms | integer | 100 | Silence padding kept around speech in milliseconds. |
| compress_internal | boolean | true | Compress detected internal pauses. |
| max_pause_ms | integer | 340 | Maximum internal pause retained, in milliseconds. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.

## 5. Example Configuration

```toml
[[adapters]]
name = "audio-pre"
bin_path = "/home/user/.local/bin/voicy_audio_pre_adapter"
stage = "AudioPreprocess"
is_primary = false
enabled = true
[adapters.settings]
threshold = 0.015
max_pause_ms = 340
```

## 6. Runtime Behavior

- Stateless and safe to chain; each instance receives the previous instance output.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_audio_pre_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
