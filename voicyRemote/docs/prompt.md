# Problem Statement: Voicy Client UI Redesign & Daemon Parity

## Context & Constraints

- **Client Repository**: `/mnt/sda4/projects/voicyClient` (branch `feat/daemon-parity`, React 19 / TypeScript
  / Vite / Tailwind CSS v4 / Tauri v2 Android + desktop).
- **Daemon Source of Truth**: `/mnt/sda4/projects/voicy` (branch `agent-audit`). The daemon is the single
  source of truth; the Android/Tauri client should act as a full-featured remote control for it while keeping
  the existing interaction feel intact.
- **Strict Scope Boundaries**:
  - Do **not** modify core daemon files (`daemon.rs`, `main.rs`, `output.rs`, etc.).
  - On the daemon side, **only** `/mnt/sda4/projects/voicy/src/client/remote/ws_server.rs` is in scope for
    changes needed to bridge state, actions, and responses cleanly over WebSocket.
  - Keep phone speech-to-text and text-to-speech 100% offline on-device (Sherpa-ONNX Whisper via
    `LocalSttService.ts` / `VoicyBridge.kt` and Phonon TTS via `LocalTtsService.ts` / `VoicyBridge.kt`).
  - Do **not** add remote trigger controls for the desktop daemon's microphone.
- **Reference Notes**: `/mnt/sda4/projects/voicyClient/DAEMON_PARITY.md` summarizes the earlier cross-repo
  comparison. Legacy planning docs from before this effort are archived in
  `/mnt/sda4/projects/voicyClient/docs_ignore/`.

---

## Requested UI Redesign (Main Screen & Navigation)

1. **Compact Reactive Orb Inside the Record Button (`src/App.tsx`, `src/components/VectorOrb.tsx`)**:
   - Remove the standalone large `VectorOrb` display area and remove the mic icon from inside the record
     button.
   - Place the reactive `VectorOrb` directly inside the circular record button, scaled down to fit cleanly
     inside it.
   - Shrink the orb's dot/point width and lattice stroke proportionally so the shrunk orb looks crisp at
     button scale.
   - Keep the orb coupled to the button's movement, scaling, and touch/drag gestures, while preserving
     existing button interaction effects.
   - the orb when in motion(swiping up or down) should have efficient boid like trails of the individual dots
     in the orb and when in rest they should form the orb.
   - Change the record button's active/red fill background to black (`#000000` / dark surface) while keeping
     the red reactive wave/orb visible.
   - Reposition the record button lower down on the screen (now that the bottom buttons move into a drawer),
     leaving enough space below it for the existing downward swipe-to-discard/cancel gesture.

1. **Upper Editable Borderless Transcript Box (`src/App.tsx`, `src/services/LocalSttService.ts`)**:
   - Use the freed upper area directly beneath the top header bar for a borderless, editable text box.
   - Phone STT results should populate this text box so typos or recognition mistakes can be edited before
     sending.
   - If the text box already contains text and the record button is pressed again, new STT output should
     append to the existing text rather than overwriting it.
   - Swiping the record button **up** should send/deliver the text box contents (supporting both editing first
     then swiping up, or swiping up directly after recording, add a send paper rocket icon that should pop up
     like the trash can icon and remove the red fill for both trashcan and send popups and replace with
     background color black).

1. **Bottom Slide-Up Action Drawer / Modal (`src/App.tsx`)**:
   - Move the action/control buttons (`Stop Speech`, `Queue Free`, `/btw`, `Enter`, `ESC`, `Ctrl+C`, `Alt+M`,
     and additional remote/daemon controls) out of the main view into a slide-up modal/drawer from the bottom
     edge so they do not clutter the screen when closed.
   - While closed, display a subtle wave-animated upward `>` arrow indicator at the bottom edge to signal that
     the drawer can be slid up.

1. **Top Header Target Dropdown (`src/App.tsx`, `src/client/remote/ws_server.rs`)**:
   - Replace the static `Target` badge in the top bar with an interactive target dropdown backed by daemon
     targets/slots (`0–9` quick slots and `0..=255` support, plus primary target and `--dictate` / fallback
     awareness).
   - Mark the primary target with a lotus-like symbol.

---

## Known Bugs & Daemon Parity Gaps to Explore

Explore `/mnt/sda4/projects/voicyClient/src/` and `/mnt/sda4/projects/voicy/src/client/remote/ws_server.rs`
(alongside daemon capabilities in `src/daemon.rs`, `src/client/local/target.rs`, `src/client/local/status.rs`)
to understand and address these issues without drifting from daemon behavior:

- **`Stop Speech` and `Queue Free` Failing on Desktop Daemon (`src/App.tsx`, `ws_server.rs`)**:
  - `handleStopTts` and `handleQueueFree` stop local phone playback (`LocalTtsService.ts`), but the WebSocket
    frames they send (`STOP_TTS`, `QUEUE_FREE`) do not match what `ClientInMessage` in `ws_server.rs` expects,
    so desktop daemon Phonon TTS keeps playing. Both buttons need to stop both phone playback and desktop
    daemon TTS.
- **Incomplete WebSocket Bi-Directional Sync (`src/App.tsx`, `ws_server.rs`)**:
  - `ws_server.rs` defines `STATE_UPDATE` and `ACTION_RESULT` in `DaemonOutMessage`, yet `App.tsx` does not
    handle them and `ws_server.rs` does not emit `ActionResult` responses back to connected clients or forward
    target-list, model, dataset, full-status, voice-catalog, or `--dictate` delivery options cleanly.
  - `App.tsx` includes `activeVoice` and `volume` in its WebSocket connection `useEffect` dependency array,
    causing unnecessary disconnect/reconnect cycles when adjusting volume or selecting voices.
- **Target, Slot & Delivery Mode Parity (`src/App.tsx`, `ws_server.rs`)**:
  - Daemon supports primary target management, `u8` slots (`0..=255`, with `0–9` num-key convention),
    `TARGET:LIST`, `TARGET:CLR_ALL`, and desktop `--dictate` vs tmux targeted delivery (`ws_server.rs`
    currently fixes `is_dictate` to `false` for `DELIVER_TEXT`).
- **Daemon Telemetry, Models & Dataset Controls (`src/App.tsx`, `ws_server.rs`)**:
  - No UI or sync for `STATUS_FULL` (daemon state, `client_mode_enabled`, process RSS/virtual memory, STT/TTS
    model memory, active Whisper model, desktop TTS speaking state), Whisper `MODEL` listing/hot-swapping, or
    `DATASET` status/toggles (`audio` and `text`).
- **TTS Catalog, Direct Desktop `SPEAK`, Keys & Legacy Code (`src/App.tsx`, `src/components/`)**:
  - Voice selection hardcodes 9 `favoriteVoices` instead of reading the daemon's `voices.json` catalog
    (`LIST_VOICES`).
  - No remote trigger for desktop `SPEAK` (`ws_server.rs` `Action::speak`), limited virtual keys compared to
    `tmux::send_key`, no `__VOICY_RESEND__` (`resend`) trigger, stale Settings label
    (`Local SpeechSynthesis (Active)`), and several unused components (`ModelPromptDialog.tsx`,
    `ThinkingOrb.tsx`, `WebpOrb.tsx`, `PlexusWaveBackup.tsx`).
