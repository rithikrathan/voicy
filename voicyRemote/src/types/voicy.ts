/**
 * Shared protocol and UI types for the Voicy client <-> daemon WebSocket bridge.
 *
 * Mirrors `ClientInMessage` / `DaemonOutMessage` in
 * `voicyCore/src/comms/remote/ws_server/` (serde tag = "type").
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

export interface DaemonStatusFull {
  state: string;
  target: string | null;
  slots: Record<string, string>;
  pane_names?: Record<string, string>;
  is_dictate: boolean;
  is_btw: boolean;
  whisper_model: string;
  tts_model: string;
  tts_enabled: boolean;
  tts_speaking: boolean;
  voice: string;
  memory?: DaemonMemoryUsage;
  client_mode_enabled?: boolean;
  client_connected?: boolean;
  route_tts_to_phone?: boolean;
}

// ---------------------------------------------------------------------------
// Query / catalog payloads
// ---------------------------------------------------------------------------

export interface AndroidVoiceInfo {
  name: string;
  locale: string;
  description: string;
  quality: number;
  network: boolean;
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
  pane_names?: Record<string, string>;
}

// ---------------------------------------------------------------------------
// Client -> Daemon (`ClientInMessage`)
// ---------------------------------------------------------------------------

export type ClientStateValue = 'IDLE' | 'LISTENING' | 'TRANSMITTING' | 'RESPONSE';

export interface AuthMessage {
  type: 'AUTH';
  token: string;
}

export interface DeliverTextMessage {
  type: 'DELIVER_TEXT';
  text: string;
  is_btw?: boolean;
  is_dictate?: boolean;
  slot?: number | null;
  target?: string | null;
  press_enter?: boolean;
  request_id?: string;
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

export interface TtsAckMessage {
  type: 'TTS_ACK';
  request_id: string;
  status: 'started' | 'done' | 'cancelled' | 'error';
  message?: string;
}

export interface DatasetDumpBeginMessage {
  type: 'DATASET_DUMP_BEGIN';
  dump_id: string;
  expected_count: number;
  total_bytes: number;
}

export interface DatasetSampleBeginMessage {
  type: 'DATASET_SAMPLE_BEGIN';
  dump_id: string;
  sample_id: string;
  source: 'stt' | 'tts';
  filename: string;
  size_bytes: number;
  file_sha256: string;
  sample_rate: number;
  duration_ms: number;
  created_at: string;
}

export interface DatasetSampleEndMessage {
  type: 'DATASET_SAMPLE_END';
  dump_id: string;
  sample_id: string;
}

export interface DatasetDumpCommitMessage {
  type: 'DATASET_DUMP_COMMIT';
  dump_id: string;
}

export interface DatasetDumpAbortMessage {
  type: 'DATASET_DUMP_ABORT';
  dump_id: string;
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

export type DaemonAction =
  | 'stop_tts'
  | 'queue_free'
  | 'speak'
  | 'status'
  | 'status_full'
  | 'target_list'
  | 'target_set'
  | 'target_slot_set'
  | 'target_slot_clear'
  | 'target_clear_all'
  | 'list_tmux_panes';

export type ActionPayload =
  | SpeakPayload
  | TargetSetPayload
  | TargetSlotSetPayload
  | TargetSlotClearPayload
  | string
  | null;

export interface ActionMessage {
  type: 'ACTION';
  action: DaemonAction;
  payload?: ActionPayload;
  request_id?: string;
}

export type ClientInMessage =
  | AuthMessage
  | DeliverTextMessage
  | KeyPressMessage
  | ClientStateMessage
  | SetTtsRoutingMessage
  | TtsAckMessage
  | DatasetDumpBeginMessage
  | DatasetSampleBeginMessage
  | DatasetSampleEndMessage
  | DatasetDumpCommitMessage
  | DatasetDumpAbortMessage
  | ActionMessage;

// ---------------------------------------------------------------------------
// Daemon -> Client (`DaemonOutMessage`)
// ---------------------------------------------------------------------------

export interface StatusUpdateEvent {
  type: 'STATUS_UPDATE';
  target: string | null;
  is_btw: boolean;
  target_name?: string | null;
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
  pane_names?: Record<string, string>;
}

export interface TtsPromptEvent {
  type: 'TTS_PROMPT';
  text: string;
  request_id?: string;
  raw_text?: string;
  preprocessed?: boolean;
  interrupt?: boolean;
}

export interface TtsCancelEvent {
  type: 'TTS_CANCEL';
  request_id?: string;
}

export interface TtsClearEvent {
  type: 'TTS_CLEAR';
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

export interface DatasetDumpReadyEvent {
  type: 'DATASET_DUMP_READY';
  dump_id: string;
  max_chunk_bytes: number;
  max_file_bytes: number;
  max_batch_files: number;
  max_batch_bytes: number;
}

export interface DatasetSampleAckEvent {
  type: 'DATASET_SAMPLE_ACK';
  dump_id: string;
  sample_id: string;
  status: 'staged_verified' | 'already_exists_verified' | 'failed';
  reason?: string;
}

export interface DatasetAckVerifiedEntry {
  sample_id: string;
  file_sha256: string;
  status: 'committed' | 'already_exists_verified';
}

export interface DatasetAckFailedEntry {
  sample_id: string;
  reason: string;
}

export interface DatasetDumpAckEvent {
  type: 'DATASET_DUMP_ACK';
  dump_id: string;
  verified: DatasetAckVerifiedEntry[];
  failed: DatasetAckFailedEntry[];
}

export type DaemonOutEvent =
  | StatusUpdateEvent
  | ClientStatusEvent
  | StateUpdateEvent
  | TargetsUpdateEvent
  | TtsPromptEvent
  | TtsCancelEvent
  | TtsClearEvent
  | ActionResultMessage
  | ErrorEvent
  | DatasetDumpReadyEvent
  | DatasetSampleAckEvent
  | DatasetDumpAckEvent;

export type DaemonOutMessage = DaemonOutEvent;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

export const STORAGE_KEYS = {
  host: 'voicy_host',
  port: 'voicy_port',
  authToken: 'voicy_auth_token',
  activeVoice: 'voicy_active_voice',
  favAndroidVoices: 'voicy_android_fav_voices',
  volume: 'voicy_volume',
  isBtw: 'voicy_is_btw',
  phoneTts: 'voicy_phone_tts',
  headsetMode: 'voicy_headset_mode',
  targetMode: 'voicy_target_mode',
  draftText: 'voicy_draft_text',
  localDatasetEnabled: 'voicy_local_dataset_enabled',
} as const;
