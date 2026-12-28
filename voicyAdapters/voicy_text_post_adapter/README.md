# Text Postprocess Adapter

Normalizes transcribed text before delivery. Built-in default rules handle greetings on their own line and the /btw marker, and custom exact-match and prefix rules can be supplied in settings. Multiple registered instances chain in order.

## 1. Overview

- Binary: `voicy_text_post_adapter`
- Stage: TextPostprocess
- Type: Local, rule engine

## 2. Requirements

- None beyond the core daemon.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| enable_defaults | boolean | true | Apply the built-in default rules. |
| trim | boolean | true | Trim surrounding whitespace. |
| exact | array of rules | empty | Rules applied when the whole text equals pattern; each rule has pattern and replace string fields. |
| starts_with | array of rules | empty | Rules applied when the text starts with pattern; each rule has pattern and replace string fields. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.

## 5. Example Configuration

```toml
[[adapters]]
name = "text-post"
bin_path = "/home/user/.local/bin/voicy_text_post_adapter"
stage = "TextPostprocess"
is_primary = false
enabled = true
[adapters.settings]
enable_defaults = true
trim = true
[[adapters.settings.exact]]
pattern = "hello"
replace = "Hello"
[[adapters.settings.starts_with]]
pattern = "btw"
replace = "/btw"
```

## 6. Runtime Behavior

- Stateless and safe to chain.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_text_post_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
