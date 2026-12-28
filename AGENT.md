# Voicy Agent Rules & Execution Guidelines

## 0. Mandatory Session Initialization

- At the start of every session, you MUST read and follow these critical files:
  - `AGENT.md`: Workspace rules, execution guidelines, banner rules, and media controls.
  - `~/.gemini/antigravity-cli/rules/global_rules.md`: Global workspace interaction rules, TTS behaviors, and
    zero screen text rules.
  - `README.md`: Project purpose, architecture, and configuration defaults.
  - `CHANGELOG.md`: Recent updates and version history.
- Never run `./install.sh` autonomously or unprompted. Running the installer restarts the active systemd
  daemon that powers user communication. Only run `./install.sh` when explicitly instructed by the user, and
  never test builds by installing them directly over the running setup. Use `cargo check` or `cargo test` for
  validation.

## 1. Zero Verifications / Zero Probing & Fuzzy Search

- Never waste turns checking if a tool, binary, daemon, or script exists (e.g. do not run `which`, `whereis`,
  `ps aux`, or `--help` just to see if a command is there). Assume all mentioned tools exist in `PATH` or
  `~/.local/bin/`.
- Never verify preconditions unless an operation explicitly fails. Execute the requested action directly.
- **Use Fuzzy Search Over Exact Names**: Do not take directory or file names too literally (e.g. casing
  differences like `audioProcessing` vs `audio_processing`, singular vs plural). Use case-insensitive fuzzy
  matching (`find -iname`, `fzf`, or glob patterns) instead of failing on rigid literal lookups and wasting
  turns.

## 2. Music & Media Playback

- Assume music is already playing; do not check playback status or search for running Spotify processes before
  acting.
- **Change / Play Song**: Use `play-spotify "<query | uri | url>"` directly (located in
  `~/.local/bin/play-spotify`). Do not check if the command exists.
- **Playback Control**: Use `playerctl` directly for playback controls:
  - Pause: `playerctl pause`
  - Resume: `playerctl play`
  - Play/Pause toggle: `playerctl play-pause`
  - Next track: `playerctl next`
  - Previous track: `playerctl previous`
  - Volume: `playerctl volume <level>` (e.g. `playerctl volume 0.1+` or `0.1-`)

## 3. Spoken Responses & TTS

- When instructed to respond via voice/speech:
  - Try using the TTS MCP tool (`edge-tts` or `voicy-tts`) first.
  - If the MCP tool fails or is unavailable, do NOT attempt to inspect, debug, or fix it. Immediately fall
    back to `voicy speak "<text>"` (located in `~/.local/bin/voicy`) for that turn.
  - On subsequent turns, always try the MCP tool again first (treat any MCP failure as a one-off harness
    hiccup and do not permanently abandon MCP).
- Never print duplicated text to the screen when using TTS.

## 4. Execution Style & Token Efficiency

- Execute requests directly and stop immediately.
- Zero trailing talk, conversational closers, or sign-offs.
- **Batch Pattern Automation via Commands**: When large or repetitive edits follow a consistent pattern across
  multiple files, NEVER make individual manual tool calls or waste tokens. Always write a concise
  command/script loop (e.g., Python/Bash/sed) to process all matching files in a single execution step.

## 5. File Header Banners

- **Never create or add file header banners automatically**.
- Banners signify human verification by the user (Rithik). Only the user writes banners to confirm that a
  file's code matches their exact mental model. Do not generate them on your own when creating or refactoring
  files.
- **Never edit a file containing a header banner without explicit permission from the user**. If a file
  contains a header banner, stop and ask the user for confirmation before applying any changes.
- **Remove the banner when editing**: If a file with a banner is approved for editing, remove the banner
  entirely because the file is now unreviewed. Never add banners back or add new banners on your own.

## 6. Remote Directory Scope Exclusion

- Files within `voicyCore/src/comms/remote/` (including `ws_server/`) are strictly out of scope for general cleanups and refactoring. They are tightly coupled with external mobile/remote client implementations and must remain untouched unless explicitly instructed.

## 7. Inline Review Tags

- `<changelog>`: Indicates that the accompanying note describes a change that must be logged in `CHANGELOG.md`. Once logged, remove the `<changelog>` comment from the source file.

## 8. Cargo Workspace & Adapter Rules

- **Workspace-Only Dependencies**: All dependencies (`[dependencies]` and `[build-dependencies]`) for `voicyCore`, `voicyProtocol`, `voicyAdapters/*`, and `voicyRemote/src-tauri` MUST be declared in the root `Cargo.toml` under `[workspace.dependencies]` and referenced using `{ workspace = true }` in member crates. Do not specify direct crate versions inside member `Cargo.toml` files.
- **Adapter Crate Type**: Adapters under `voicyAdapters/*` are standalone subprocess binaries (`src/main.rs`) communicating with `voicyCore` via `voicy_protocol` binary v1 framing (18-byte little-endian header) over the Core-owned Unix socket `$XDG_RUNTIME_DIR/voicyAdapter.sock` (adapters connect as clients via `voicy_protocol::connect_adapter_socket()`).

## 9. Agent Setup Prompt (Deferred for Release)

Status: placeholder. The full agent setup prompt is deferred for release and will be completed then.

When completed, this section will contain a copy-paste prompt that instructs an agent to set up Voicy end to end on a new machine. Until then, agents setting up Voicy should follow `README.md` section 3 (Installation), section 4 (Configuration), and section 5 (Models and Voices), and must not run `install.sh` autonomously (see section 0).

Placeholder prompt outline, to be expanded at release:

```text
Set up Voicy on this machine:
1. Check the system packages and Rust toolchain (README section 2).
2. Build the core and the adapters needed for this setup (README section 3.2).
3. Install the binaries, Python workers, and shared libraries.
4. Download and register the chosen STT and TTS models (README section 5).
5. Write ~/.config/voicy/config.toml and ~/.config/voicy/adapters.toml.
6. Register and start the voicyd user service (README section 3.3), unless told otherwise.
7. Verify with: voicy status, voicy adapter list, voicy test ping.
```
