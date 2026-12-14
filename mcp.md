# Voicy MCP Server Plan

## Overview
Expose Voicy's passive daemon controls over an MCP server (`voicy mcp`, stdio/JSON-RPC) so agents can interact with Voicy without shelling out or polling.

## Core Tools (Initial)
- **`speak`**: Queue text for TTS playback (`text`, optional `voice`, optional `volume`).
- **`stop_tts`**: Stop the currently playing TTS utterance.
- **`queue_free`**: Stop current TTS playback and clear all queued TTS jobs.

## Passive Tools
- **`list_voices`**: Return available TTS voices and metadata from `voices.json`.
- **`get_status`**: Return daemon state (`STATUS_FULL`: active target, slots, STT/TTS models, speaking/recording state).
- **`list_targets`**: Return primary target and configured slots `0–9`.
- **`set_target`**: Set or clear the active delivery target or a slot.
- **`list_tmux_panes`**: List available tmux sessions/windows/panes for target selection.

## Discussion Notes (2026-12-14)
On discussion with the user we decided the following commands are unnecessary and removed them from the plan:

- `set_tts_routing` — not needed; TTS routing to the mobile client stays a client/WebSocket concern.
- `toggle_dataset` — not needed; dataset collection is managed outside agent tooling.

The MCP server is exposed as `voicy mcp`, an stdio JSON-RPC subcommand of the existing Voicy binary that forwards to the running daemon over the Voicy IPC socket.
