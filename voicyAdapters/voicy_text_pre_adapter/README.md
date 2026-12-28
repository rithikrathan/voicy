# Text Preprocess Adapter

Prepares outbound text for speech synthesis. It strips Markdown formatting and fenced code blocks, collapses whitespace, guarantees a trailing period, and can cap the character count. Multiple registered instances chain in order.

## 1. Overview

- Binary: `voicy_text_pre_adapter`
- Stage: TextPreprocess
- Type: Local, built-in code

## 2. Requirements

- None beyond the core daemon.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| strip_markdown | boolean | true | Remove Markdown formatting markers. |
| strip_code_blocks | boolean | true | Remove fenced code blocks, including fences opened mid-line. |
| add_trailing_period | boolean | true | Append a period when the text does not end with terminal punctuation. |
| collapse_whitespace | boolean | true | Collapse repeated whitespace into single spaces. |
| max_chars | integer | unset | Optional maximum output length in characters. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.

## 5. Example Configuration

```toml
[[adapters]]
name = "text-pre"
bin_path = "/home/user/.local/bin/voicy_text_pre_adapter"
stage = "TextPreprocess"
is_primary = false
enabled = true
[adapters.settings]
strip_markdown = true
strip_code_blocks = true
```

## 6. Runtime Behavior

- Stateless and safe to chain.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_text_pre_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
