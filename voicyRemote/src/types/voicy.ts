/**
 * Shared protocol and UI types for the Voicy client <-> daemon WebSocket bridge.
 *
 * Mirrors `ClientInMessage` / `DaemonOutMessage` in
 * `voicy/src/client/remote/ws_server.rs` (serde tag = "type").
 */

// ---------------------------------------------------------------------------
// UI state
// ---------------------------------------------------------------------------

export type OrbState = 'idle' | 'listening' | 'transcribing' | 'response' | 'compute';

export type DeliveryTargetSelection =
  | { kind: 'primary' }
  | { kind: 'slot'; slot: number }
  | { kind: 'dictate' };

// ---------------------------------------------------------------------------
// Daemon status payloads
// ---------------------------------------------------------------------------

export interface DaemonMemoryUsage {
  process_rss_mb: number;
  process_vmsize_mb: number;
  stt_model_memory_mb: number;
  tts_model_memory_mb: number;
}

export interface DaemonDatasetStatus {
  audio_enabled: boolean;
  audio_dir: string;
  embed_transcript: boolean;
  text_enabled: boolean;
  log_file: string | null;
}

export interface DaemonStatusFull {
  state: string;
  target: string | null;
  slots: Record<string, string>;
  is_dictate: boolean;
  is_btw: boolean;
  whisper_model: string;
  tts_model: string;
  tts_enabled: boolean;
  tts_speaking: boolean;
  voice: string;
  memory?: DaemonMemoryUsage;
  dataset?: DaemonDatasetStatus;
  client_mode_enabled?: boolean;
  client_connected?: boolean;
  route_tts_to_phone?: boolean;
}

// ---------------------------------------------------------------------------
// Query payloads
// ---------------------------------------------------------------------------

export interface VoiceCatalogEntry {
  name: string;
  description: string;
}

export interface TmuxPaneInfo {
  id: string;
  label: string;
  command: string;
  active: boolean;
}

export interface TargetsSnapshot {
  primary: string | null;
  slots: Record<string, string>;
}

export interface ModelsSnapshot {
  active: string;
  available: string[];
}

// ---------------------------------------------------------------------------
// Client -> Daemon (`ClientInMessage`)
// ---------------------------------------------------------------------------

export type ClientStateValue = 'IDLE' | 'LISTENING' | 'TRANSMITTING' | 'RESPONSE';

export interface DeliverTextMessage {
  type: 'DELIVER_TEXT';
  text: string;
  is_btw?: boolean;
  is_dictate?: boolean;
  slot?: number | null;
  target?: string | null;
  press_enter?: boolean;
}

export interface KeyPressMessage {
  type: 'KEY_PRESS';
  key: string;
  is_dictate?: boolean;
  slot?: number | null;
  target?: string | null;
}

export interface ClientStateMessage {
  type: 'CLIENT_STATE';
  state: ClientStateValue;
}

export interface SetTtsRoutingMessage {
  type: 'SET_TTS_ROUTING';
  route_to_phone: boolean;
}

export interface SpeakPayload {
  text: string;
  voice?: string;
  volume?: number;
}

export interface TargetSetPayload {
  target: string;
}

export interface TargetSlotSetPayload {
  slot: number;
  target: string;
}

export interface TargetSlotClearPayload {
  slot: number;
}

export interface SetModelPayload {
  name: string;
}

export interface DatasetTogglePayload {
  enabled: boolean;
}

export type DaemonAction =
  | 'stop_tts'
  | 'queue_free'
  | 'speak'
  | 'status'
  | 'status_full'
  | 'list_voices'
  | 'target_list'
  | 'target_set'
  | 'target_slot_set'
  | 'target_slot_clear'
  | 'target_clear_all'
  | 'list_tmux_panes'
  | 'list_models'
  | 'set_model'
  | 'dataset_status'
  | 'dataset_audio'
  | 'dataset_text';

export type ActionPayload =
  | SpeakPayload
  | TargetSetPayload
  | TargetSlotSetPayload
  | TargetSlotClearPayload
  | SetModelPayload
  | DatasetTogglePayload
  | string
  | null;

export interface ActionMessage {
  type: 'ACTION';
  action: DaemonAction;
  payload?: ActionPayload;
  request_id?: string;
}

export type ClientInMessage =
  | DeliverTextMessage
  | KeyPressMessage
  | ClientStateMessage
  | SetTtsRoutingMessage
  | ActionMessage;

// ---------------------------------------------------------------------------
// Daemon -> Client (`DaemonOutMessage`)
// ---------------------------------------------------------------------------

export interface StatusUpdateEvent {
  type: 'STATUS_UPDATE';
  target: string | null;
  is_btw: boolean;
}

export interface ClientStatusEvent {
  type: 'CLIENT_STATUS';
  enabled: boolean;
}

export interface StateUpdateEvent {
  type: 'STATE_UPDATE';
  state: string;
}

export interface TargetsUpdateEvent {
  type: 'TARGETS_UPDATE';
  primary: string | null;
  slots: Record<string, string>;
}

export interface TtsPromptEvent {
  type: 'TTS_PROMPT';
  text: string;
}

export interface ActionResultMessage {
  type: 'ACTION_RESULT';
  action: string;
  success: boolean;
  message: string;
  request_id?: string;
}

export interface ErrorEvent {
  type: 'ERROR';
  message: string;
}

export type DaemonOutEvent =
  | StatusUpdateEvent
  | ClientStatusEvent
  | StateUpdateEvent
  | TargetsUpdateEvent
  | TtsPromptEvent
  | ActionResultMessage
  | ErrorEvent;

export type DaemonOutMessage = DaemonOutEvent;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

export const FAVORITE_VOICES = [
  'Alba',
  'Noa',
  'Aldo',
  'Teddy',
  'Spencer',
  'Alfie',
  'Edwin',
  'Hugh',
  'Toby',
] as const;

export const STORAGE_KEYS = {
  host: 'voicy_host',
  port: 'voicy_port',
  activeVoice: 'voicy_active_voice',
  volume: 'voicy_volume',
  isBtw: 'voicy_is_btw',
  phoneTts: 'voicy_phone_tts',
  headsetMode: 'voicy_headset_mode',
  targetMode: 'voicy_target_mode',
  draftText: 'voicy_draft_text',
} as const;
