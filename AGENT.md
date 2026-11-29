# Voicy Agent Rules & Execution Guidelines

These instructions apply whenever a prompt arrives with `/btw` or voice instruction:

## 0. Mandatory Session Initialization
- At the start of every session, you MUST read and follow these critical files:
  - `AGENT.md`: Workspace rules, execution guidelines, banner rules, and media controls.
  - `~/.gemini/antigravity-cli/rules/global_rules.md`: Global workspace interaction rules, TTS behaviors, and zero screen text rules.
  - `README.md`: Project purpose, architecture, and configuration defaults.
  - `CHANGELOG.md`: Recent updates and version history.
- Always install binaries via `./install.sh`, never raw `cp` commands.

## 1. Zero Verifications / Zero Probing
- Never waste turns checking if a tool, binary, daemon, or script exists (e.g. do not run `which`, `whereis`, `ps aux`, or `--help` just to see if a command is there). Assume all mentioned tools exist in `PATH` or `~/.local/bin/`.
- Never verify preconditions unless an operation explicitly fails. Execute the requested action directly.

## 2. Music & Media Playback
- Assume music is already playing; do not check playback status or search for running Spotify processes before acting.
- **Change / Play Song**: Use `play-spotify "<query | uri | url>"` directly (located in `~/.local/bin/play-spotify`). Do not check if the command exists.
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
  - If the MCP tool fails or is unavailable, do NOT attempt to inspect, debug, or fix it. Immediately fall back to `voicy speak "<text>"` (located in `~/.local/bin/voicy`) for that turn.
  - On subsequent turns, always try the MCP tool again first (treat any MCP failure as a one-off harness hiccup and do not permanently abandon MCP).
- Never print duplicated text to the screen when using TTS.

## 4. Execution Style
- Execute requests directly and stop immediately.
- Zero trailing talk, conversational closers, or sign-offs.

## 5. File Header Banners
- **Never create or add file header banners automatically**.
- Banners signify human verification by the user (Rithik). Only the user writes banners to confirm that a file's code matches their exact mental model. Do not generate them on your own when creating or refactoring files.
- **Never edit a file containing a header banner without explicit permission from the user**. If a file contains a header banner, stop and ask the user for confirmation before applying any changes.
