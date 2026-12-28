# Voicy Pipeline Design

## Adapter Modes

Adapters can be configured with a **mode** per stage:

- **`extend`**: The stage's default built-in definition runs first, and its output is passed as input to the adapter. The adapter's input/output contract must stay compatible with the next stage so nothing clashes.
- **`override`**: The adapter completely replaces the stage's default definition.

Additional rules:
- **No chaining**: At most one adapter runs per stage (keeps execution and contracts simple).
- **Stage skipping / disabling**: Stages can be disabled, or an adapter can skip stages in the pipeline if configured.

---

## Direction 1: Listen / Input Pipeline (User -> Daemon)

### 1. Capture
- **Owner**: `voicyCore` (daemon)
- **Adapter**: None
- **Role**: Records audio from the microphone and stores it for processing.

### 2. AudioPreprocess
- **Adapter Modes**: `extend` or `override` (single adapter, no chaining)
- **`extend`**: Default built-in audio preprocessing runs first; its output is fed into the `AudioPreprocess` adapter.
- **`override`**: The adapter replaces default audio preprocessing completely.
- **Contract**: Output must remain compatible with the next stage (`STT`).

### 3. STT
- **Owner**: Adapter only (no `extend` or `override` mode)
- **Lifecycle**: Primary adapter — launched with the daemon at startup (not triggered by an invoker).
- **Role**: Acts as the interface to a speech-to-text model (or endpoint). Its configuration supports registering/loading different models supported by that adapter or calling endpoints with different models.

### 4. TextPostprocess
- **Adapter Modes**: `extend` or `override` (single adapter, no chaining)
- **`extend`**: Default built-in postprocessing (`rules.toml`) runs first; its output is fed into the `TextPostprocess` adapter.
- **`override`**: The adapter replaces default text postprocessing completely.

### 5. Dispatch
- **Adapter Mode**: `extend` only (no `override`)
- **Default (`voicyCore`)**: `tmux` panes, dictate, normally focused window, `voicyRemote`, future web API interface, and GUI overlay bubble (to preview text processing changes and confirm).
- **Adapter Role**: Adds additional dispatch destinations/behaviors on top of the default dispatch.

---

## Direction 2: Speak / Output Pipeline (Daemon -> User)

### 1. Ingest
- **Owner**: `voicyCore` (daemon)
- **Adapter**: None
- **Sources**: IPC, MCP, WebSocket, socket, future web API / web dashboard, TUI dashboard, and external app API bindings.

### 2. TextPreprocess
- **Adapter Modes**: `extend` or `override` (single adapter, no chaining)
- **`extend`**: Default built-in text cleanup/chunking runs first; its output is fed into the `TextPreprocess` adapter.
- **`override`**: The adapter replaces default text preprocessing completely.

### 3. TTS
- **Owner**: Adapter only (no `extend` or `override` mode)
- **Lifecycle**: Primary adapter — launched with the daemon at startup (not triggered by an invoker).
- **Role**: Acts as the interface to a text-to-speech model (or endpoint). Its configuration supports registering/loading different models supported by that adapter or calling endpoints with different models.

### 4. AudioPostprocess
- **Owner**: Adapter only (daemon has no built-in functionality)
- **Default State**: Disabled by default (`TTS` dumps its output directly to `Playback`). Can be enabled when needed.
- **Realtime Requirement**: Must support realtime speech generation/streaming (as models generate speech chunks and dispatch them for playback while generating subsequent chunks) so `Playback` continues to work seamlessly.

### 5. Playback
- **Owner**: `voicyCore` (daemon)
- **Adapter**: None
- **Role**: Plays synthesized audio (including realtime streamed chunks directly from `TTS`, or from `AudioPostprocess` when enabled).
