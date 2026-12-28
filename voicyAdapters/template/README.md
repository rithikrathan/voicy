# Template Adapter

Minimal adapter binary used as the copy-and-modify starting point for writing a new Voicy adapter. It connects to the core socket, completes the Hello handshake, reports its stage, and answers requests with an unsupported-stage error. It performs no real work.

## 1. Overview

- Binary: `template`
- Stage: Test
- Type: Reference starter adapter

## 2. Requirements

- Rust toolchain (see the workspace requirements in the root README).

## 3. Configuration

Settings live under `[adapters.settings]` in `~/.config/voicy/adapters.toml`.

This adapter takes no settings. Behaviour is fixed by the binary.

## 4. Environment Variables

- VOICY_ADAPTER_ID overrides the reported adapter name.

## 5. Example Configuration

```toml
[[adapters]]
name = "template-test"
bin_path = "/home/user/.local/bin/template"
stage = "Test"
is_primary = false
enabled = false
```

## 6. Runtime Behavior

- Connects as a client to the core-owned adapter socket. Adapters must never bind or delete that socket.
- Copy this crate, rename the package in its Cargo.toml, implement the request handling for your stage, and register it in adapters.toml.
- The adapter connects as a client to the core-owned socket at `$XDG_RUNTIME_DIR/voicyAdapter.sock` (falling back to `/tmp`). It must never bind or delete that socket.

## 7. Building and Testing

```bash
cargo build -p template
```

Register the built binary in `adapters.toml`, restart the daemon, then verify with `voicy adapter list` and `voicy log --tail 50`. For TTS adapters, `voicy test speak "Hello from Voicy" --adapter <name> --oneshot` exercises a single utterance without changing the primary adapter. For STT adapters, enable the entry (as primary, or route a request to it) and dictate with `voicy toggle`.
