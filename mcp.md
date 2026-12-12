# Voicy MCP Server Plan

## Overview
Expose Voicy's passive daemon controls over an MCP server (stdio/JSON-RPC) so agents can interact with Voicy without shelling out or polling.

## Core Tools (Initial)
- **`speak`**: Queue text for TTS playback (`text`, optional `voice`, optional `volume`).
- **`stop_tts`**: Stop the currently playing TTS utterance.
- **`queue_free`**: Stop current TTS playback and clear all queued TTS jobs.

## Suggested Additional Tools for Voicy
- **`list_voices`**: Return available TTS voices and metadata from `voices.json`.
- **`get_status`**: Return daemon state (`STATUS_FULL`: active target, slots, STT/TTS models, speaking/recording state).
- **`list_targets`**: Return primary target and configured slots `0–9`.
- **`set_target`**: Set or clear the active delivery target or a slot.
- **`list_tmux_panes`**: List available tmux sessions/windows/panes for target selection.
- **`set_tts_routing`**: Toggle routing TTS output to the mobile client vs desktop.
- **`toggle_dataset`**: Enable/disable audio or text dataset collection.
