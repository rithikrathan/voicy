# Voicy Client UI De-Noising, Copy Trimming & Target Simplification Plan

## Scope & Protected Locks
1. **Preserve Core Convenience & Motion**: Keep `TranscriptComposer` borderless editable `<textarea>` + append-on-record + swipe-up send, and keep `VectorOrb.tsx` (`boids`, physics, gesture responsiveness) untouched. Keep black fills on record button and Send/Trash popups.
2. **Preserve Color Palette**: Keep `#000000` background, `zinc-950`/`zinc-900` dark surfaces, `#ef4444` primary red orb/accent, and `emerald`/`amber` semantic states. Stop repeating red across every section heading and pill so red signals primary actions and live states only.
3. **Preserve Parity**: Keep offline Whisper STT, on-device Phonon TTS, `Stop` + `Queue Free` parity (both compactly kept for phone + desktop), and zero desktop mic capture. Do **not** modify `/mnt/sda4/projects/voicy`.
4. **Target Scope**: Remove tmux pane discovery/assignment configuration completely. Keep strictly **Primary**, **Dictate**, and **Slots `0–9`**.

---

## Single Bottom Navigation Clearance Strategy (P0 Lock)
`MainActivity.kt` (`L30-52`, `L131-132`) already applies `enableEdgeToEdge` and pads the root `WebView` container by `WindowInsetsCompat.Type.systemBars() | displayCutout()` and `ime.bottom`, consuming insets.
- **Chosen Single Strategy**: Keep **`MainActivity.kt`** as the sole owner of system bar, notch, and IME insets.
- Do **not** stack redundant fixed CSS nav bars on top of native insets:
  - In `MainActivity.kt` (`L40-52`): if Android 3-button nav in the rebuilt APK still sits tight against the bottom trigger, add a small native bottom floor inside `MainActivity.kt` (`maxOf(bars.bottom + extraGuardPx, ime.bottom)` only, zero CSS duplication).
  - In CSS (`src/App.tsx:864`, `src/components/ActionDrawer.tsx:205`): shrink root bottom padding from `pb-[max(env(safe-area-inset-bottom,0px),24px)]` to `pb-[max(env(safe-area-inset-bottom,0px),12px)]`, and record-zone `pb-20` down proportionally (`pb-12`) once tested on the **rebuilt & reinstalled Android APK** (`MainActivity.kt` changes are inactive in older already-installed APKs until rebuilt).

---

## Execution Waves & Non-Overlapping Swarm Ownership

### Wave 1 — Parallel Component Cleanup (4 Independent Workers)

#### Worker 1: `src/components/TranscriptComposer.tsx` (P1 + Word Noise)
Own ONLY `src/components/TranscriptComposer.tsx`.
- **Strip duplicate utility pills**:
  - Remove the `targetLabel` pill (#5) and `/btw` pill (#6) — header dropdown owns target and drawer owns `/btw`.
  - Remove `'Appending'` badge and `{charCount} chars` counter (#7, #8).
  - Render the top utility strip **only when `value.length > 0`** with a single minimal right-aligned `Clear` button (or hide the entire row when empty so the composer breathes).
- **Trim verbose empty-state copy (#9 + Word Noise)**:
  - Replace the multi-sentence idle block (`'Ready for voice'` + `'Tap the orb below to dictate cleanly offline, edit typos here, or swipe the orb up to send.'`) with single quiet line: **`Speak or type`**.
  - Replace the multi-sentence listening block (`'Listening on device...'` + `'Tap orb to finish, swipe up to send immediately, or swipe down to discard.'`) with single line: **`Listening…`**.
- **Preserve**: borderless `<textarea>` editing, font sizing, focus/scroll behavior.

#### Worker 2: `src/components/TargetDropdown.tsx` (P2 + Target Simplification + Word Noise)
Own ONLY `src/components/TargetDropdown.tsx`.
- **Remove all tmux pane configuration**:
  - Delete the `tmuxPanes` list, `'No tmux panes found.'`, manual `Assign` block (`draftDest` input, `slotInput` input, `Set Primary`, `Set Slot`, `Clear All`) (#22).
  - Delete the duplicate scrollable `configuredSlots` list below the grid (`L336-380`) along with its 3-button per-row controls (#20, #21).
- **Trim header chrome (#19)**:
  - Rename `'Delivery Target'` -> **`Target`**.
  - Remove the `'Linked'`/`'Offline'` badge, `Refresh` button, and `Close` button from the popover header (backdrop click + `Escape` already close cleanly).
- **Kill fallback/status word noise**:
  - Replace `'dictate (fallback)'` (`L122`) and `'none'` (`L121, L273`) with simply **`dictate`** when `primaryTarget` is unset/`none`.
  - Replace `'Desktop Dictate'` (`L289`) with **`Dictate`**.
- **Keep strictly 3 clean sections**:
  1. **Primary** row (`<LotusIcon />` + `Primary` + `{primaryTarget && primaryTarget !== 'none' ? primaryTarget : 'dictate'}`)
  2. **Dictate** row (`Dictate`)
  3. **`5×2` Slots grid (`0–9`)** (single-tap selection; active/assigned slot visually highlighted; compact pane badge `%N` or `—`).
- Simplify `TargetDropdownProps` cleanly to `{ targetMode, primaryTarget, slots, onSelectPrimary, onSelectDictate, onSelectSlot }` (no unused tmux/assign props; `App.tsx` updates in Wave 2).

#### Worker 3: `src/components/ActionDrawer.tsx` (P0 bottom strip + P2 + Word Noise)
Own ONLY `src/components/ActionDrawer.tsx`.
- **Closed bottom trigger (#12)**:
  - Remove 2 of the 3 stacked upward chevrons and remove the `'Actions'` text label. Keep one clean centered upward chevron trigger strip with light padding (`pb-2`).
- **De-noise open sheet (#13–#18)**:
  - Remove duplicate connection status pill (`L238-253`), duplicate `lastAction` toast pill (`L265-275`), and the entire **Section D status card** (`L428-479`: `Whisper`/`Client ON/OFF`/`TTS` — lives in Settings) (#13, #17, #18).
  - Compact `Stop Speech` + `Queue Free` (#16) into a **single side-by-side compact pill row**: **`Stop`** and **`Queue Free`** (retaining both daemon + phone actions while removing huge dual buttons and `"Speech"` word bloat).
  - Remove `'ON'`/`'OFF'` pill badges inside `/btw` and `--dictate` toggles (#14) — show active state via restrained border/tint + crisp label (`'/btw'`, `'--dictate'`) rather than bright red slab + badge + label triple-encoding.
  - Collapse the 12 terminal keys (#15): show the 4 primary keys (`PRIMARY_KEYS`) by default and hide `EXTENDED_KEYS` (`8` keys) behind a concise **`More keys`** toggle. Remove sub-headings `'Primary Controls'` and `'Navigation & Signals'`.
  - Trim `'Terminal Keys'` -> **`Keys`**.
  - Trim `'Speak via Daemon'` -> **`Speak`**, drop `'To Phone'`/`'To Desktop'` badge (`L404`), shorten input placeholder `'Text to speak on desktop...'` -> **`Speak text...`**.
  - Sheet header: minimal **`Actions`** (neutral `zinc-300`, not bright red) + single Close icon (`X`).

#### Worker 4: `src/components/DaemonSettingsSection.tsx` (P3 + Word Noise)
Own ONLY `src/components/DaemonSettingsSection.tsx`.
- **Merge cards & cut bloat (#23–#26, #29–#31)**:
  - Merge `Daemon Telemetry` + `Speech Engines` into one concise **`Daemon & Engines`** card.
  - Delete **`Data Boundary`** (`'Audio stays on device; text only'`) completely (#25).
  - Delete duplicate status pills (`'no /btw'`, `'targeted'`, `'TTS on phone'`/`'TTS on daemon'`) and verbose status phrases (`'linked'`/`'offline'`, `'Daemon State'`, `'Client Bridge Mode'` -> `'Client'`, `'Disabled by daemon'` -> `'Off'`, `'Active Target & Fallback'` -> `'Target'`, `'none (dictation fallback)'` -> **`'dictate'`**).
  - Collapse 4 memory tiles + 4 status rows (#26) into compact key-value rows (Status, Target, Client, Phone STT, Phone TTS, Daemon TTS, RSS/RAM compact).
- **Trim model/dataset/voice essays (Word Noise)**:
  - `Daemon Whisper Model` -> **`Daemon Whisper`**: drop `'{N} available'` (`{N}` or none), drop `'Active Model'`, replace `'Refresh status to pull the daemon model list, then tap a model pill to hot-swap.'` & `'Connect to the daemon to list and hot-swap Whisper models. On-device phone STT keeps working offline.'` with **`No models`** / **`Connect daemon`**, replace `'Reloading model on daemon…'` with **`Switching…`**.
  - `Daemon Datasets` -> **`Datasets`**: compact 2 rows (`Audio`, `Text`) with `'—'` instead of `'directory not reported'`; remove `'Transcript embedding'` subtitle.
  - `Daemon Voice Catalog` -> **`Voices`**: placeholder **`Search voices...`**, toggles **`Fav`** / **`All ({N})`**, empty result **`No matches`** (drop `'Try a partial name like "en-US", or clear the search to browse favorites.'`), drop **`Active`** label beside `<Check />`, and remove bottom helper text (`'Favorites (tap All for full catalog)'` / `'Full voices.json catalog'`).
- **De-color headings (#29, #30)**: Change red section headers (`text-red-400`/`text-red-500`) in `DaemonSettingsSection.tsx` to muted neutral uppercase (`text-zinc-400`), reserving red strictly for live/active error or CTA accents. Reduce redundant hairline borders (#31).

---

### Wave 2 — `src/App.tsx` Orchestration & Main/Settings Cleanup (After Wave 1)

#### Worker 5: `src/App.tsx` (P0, P1, P3 + Target Wiring + Word Noise)
Own ONLY `src/App.tsx`.
- **Header collapse (#1–#4, P0)**:
  - Remove the second header row (`L937-958`: permanent `displayedAction` pill + `ONLINE`/`OFFLINE` badge).
  - On main view: **1 single header row** containing one small connection dot (`emerald` connected / `red` offline), `VOICY`, `<TargetDropdown />`, and Settings gear button.
  - On Settings view (`showSettings`): hide the connection dot (#4), showing strictly `<ArrowLeft />` + **`Settings`**.
  - Replace persistent `'Voicy Ready'` (`L102`) with an empty default `''` and an **auto-hiding transient pill** (`2.5s` timeout) shown only for real events (`Delivered`, `Stopped`, `Queue cleared`, `Listening`, `Error`, `Loading %`), overlaid lightly without forcing a permanent header row.
- **Record Zone (#10, #11, P1)**:
  - Replace stacked 4 rings (`L1013-1026`: ping + spin + dashed spin + pulse) with **at most ONE active ring** (spinner ring when loading model; subtle pulse ring when listening/arming).
  - Drop `'Release to send'` (`L998-1002`) and `'Release to discard'` (`L1084-1088`) text labels; keep ONLY the crisp black-filled `Send` & `Trash2` icon popups and untouched `<VectorOrb />`.
  - Keep root bottom clearance aligned to the single native strategy (`pb-[max(env(safe-area-inset-bottom,0px),12px)]` on root and tightened record-zone padding once APK is rebuilt).
- **Trim action notice strings**:
  - Replace `'Transcript added — edit or swipe up to send'` (drop idle noise), `'Listening (on-device)'` -> `'Listening'`, `'TTS playback stopped'` -> `'Stopped'`, `'TTS queue cleared'` -> `'Queue cleared'`, `'Resent last delivery'` -> `'Resent'`, `'Delivery: --dictate'` -> `'Dictate'`, `'Delivery: primary target'` -> `'Primary'`, `'Delivery slot: ${mode.slot}'` -> `'Slot ${mode.slot}'`.
- **Target wiring cleanup**:
  - Remove `tmuxPanes` state, `onTmuxPanesLoaded` wiring, and `fetchTmuxPanes` / assign callbacks passed to `<TargetDropdown />`, passing only `{ targetMode, primaryTarget, slots, onSelectPrimary, onSelectDictate, onSelectSlot }`.
- **Settings cleanup (#23, #27–#31, P3 + Word Noise)**:
  - Merge/compact Settings cards using quiet surfaces (`zinc-950/60`, subtle dividers rather than boxed hairlines everywhere) and **neutral section labels (`text-zinc-400`)**, keeping red for active state or primary CTAs only (#29–#31).
  - `'Sherpa Whisper ONNX Model'` (`L1126`) -> **`Phone Whisper`**: single compact status + button (**`Load`** / **`Ready`**; remove `'Loaded & Active'` and `'Model Loaded'` repetition).
  - `'Daemon Connection Settings'` -> **`Daemon`** (`ws://...` input only).
  - `'Interaction & Audio Routing'` -> **`Audio & Headset`**:
    - `'Play Daemon TTS on Phone'` + `'Process prompts locally using on-device Phonon'` -> **`Phone TTS`** (`On` / `Off`, drop `'ENABLED'`/`'DISABLED'`).
    - `'Headset Button Behavior'` + `'Single click toggle vs Hold push-to-talk'` -> **`Headset`** (`Toggle` / `Hold`, drop `'CLICK TOGGLE'`/`'PUSH TO TALK'`).
  - `'Audio Volume'` + `'Output Level'` (`L1297-1331`) -> **`Volume`** with **`Mute` / `50%` / `100%` preset pills only** (remove duplicate range slider, #27).
  - Remove bottom **`Done`** footer (`L1334-1342`) — keep ONLY header `<ArrowLeft />` exit (#28).

---

### Wave 3 — Verification
1. Run `pnpm exec tsc --noEmit` in `/mnt/sda4/projects/voicyClient` — zero TypeScript errors.
2. Run `pnpm build` (or Vite bundle check) to verify clean production bundle.
3. Verify `/mnt/sda4/projects/voicy` has zero new modifications outside `ws_server.rs`.
4. Rebuild & reinstall Android APK (`MainActivity.kt` edge-to-edge native insets take effect on the installed app only after APK rebuild) and verify no overlap with Android 3-button nav bar, gesture pill, or top notch.
