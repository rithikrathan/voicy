# Dispatch Adapter

Final delivery stage. It records dispatched text as structured log lines and can echo them to stdout. It does not replace core delivery to tmux panes, desktop windows, or the clipboard; use it for auditing and integration logging.

## 1. Overview

- Binary: `voicy_dispatch_adapter`
- Stage: Dispatch
- Type: Local, built-in code

## 2. Requirements

- None beyond the core daemon.

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| format | string | jsonl | Output format. Currently jsonl (one JSON object per line). |
| log_path | string | unset | Optional file path to append log lines to. |
| stdout_echo | boolean | true | Also print each log line to the adapter stdout. |

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.

## 5. Example Configuration

```toml
[[adapters]]
name = "dispatch-log"
bin_path = "/home/user/.local/bin/voicy_dispatch_adapter"
stage = "Dispatch"
is_primary = false
enabled = true
[adapters.settings]
format = "jsonl"
log_path = "/home/user/.local/share/voicy/dispatch.jsonl"
stdout_echo = true
```

## 6. Runtime Behavior

- Each record contains the approval text, confidence metadata when present, a timestamp, and the dispatch result.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p voicy_dispatch_adapter
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
