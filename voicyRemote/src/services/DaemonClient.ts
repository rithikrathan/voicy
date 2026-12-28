/**
 * WebSocket client for the Voicy desktop daemon.
 *
 * The connection lifecycle is intentionally keyed **only** on `host` / `port` / `authToken`.
 * Callback identity, the selected voice, volume, phone-TTS routing and target
 * selection are read through refs, so those values never tear down and
 * recreate the socket.
 *
 * Request/response actions use `request_id` correlation: every `ACTION` gets a
 * unique id, and the matching `ACTION_RESULT` resolves the caller's promise.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  ActionMessage,
  ActionPayload,
  ActionResultMessage,
  ClientInMessage,
  ClientStateValue,
  DaemonAction,
  DaemonOutEvent,
  DaemonStatusFull,
  DatasetDumpAckEvent,
  DatasetDumpReadyEvent,
  DatasetSampleAckEvent,
  DeliverTextMessage,
  KeyPressMessage,
  TargetsSnapshot,
  TmuxPaneInfo,
  TtsAckMessage,
  TtsPromptEvent,
} from '../types/voicy';
import {
  localDataset,
  type DatasetDumpProgress,
  type DatasetDumpSummary,
  type PendingDatasetSample,
} from './LocalDatasetService';

const RECONNECT_DELAY_MS = 2000;
const ACTION_TIMEOUT_MS = 6000;
const DUMP_READY_TIMEOUT_MS = 15000;
const SAMPLE_ACK_TIMEOUT_MS = 20000;
const DUMP_ACK_TIMEOUT_MS = 60000;
const DEFAULT_MAX_CHUNK_BYTES = 65536;
const DEFAULT_MAX_BATCH_FILES = 500;
const DEFAULT_MAX_BATCH_BYTES = 524288000; // 500 MiB
const RESEND_TOKEN = '__VOICY_RESEND__';

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

export interface UseDaemonSocketOptions {
  host: string;
  port: string;
  authToken: string;
  phoneTtsEnabled: boolean;
  onClientStatus: (enabled: boolean) => void;
  onStatusUpdate: (target: string | null, isBtw: boolean, targetName?: string | null) => void;
  onStateUpdate: (state: string) => void;
  onTargetsUpdate: (snapshot: TargetsSnapshot) => void;
  onTtsPrompt: (event: TtsPromptEvent) => void;
  onTtsCancel: (requestId: string | null) => void;
  onTtsClear: () => void;
  onActionError: (message: string) => void;
  onStatusFull: (status: DaemonStatusFull) => void;
  onTmuxPanesLoaded: (panes: TmuxPaneInfo[]) => void;
  onConnectionChange: (connected: boolean, notice: string) => void;
}

export interface DeliverTextParams {
  text: string;
  isBtw?: boolean;
  isDictate?: boolean;
  slot?: number;
  target?: string;
  pressEnter?: boolean;
  requestId?: string;
}

export interface SendKeyParams {
  key: string;
  isDictate?: boolean;
  slot?: number;
  target?: string;
}

export interface DaemonClientApi {
  connected: boolean;
  deliverText: (params: DeliverTextParams) => boolean;
  sendKey: (params: SendKeyParams) => boolean;
  /** Re-deliver the daemon's last delivered text (`__VOICY_RESEND__`). */
  resend: (params?: { isDictate?: boolean; slot?: number; target?: string }) => boolean;
  sendClientState: (state: ClientStateValue) => void;
  setTtsRouting: (routeToPhone: boolean) => void;
  sendTtsAck: (
    requestId: string,
    status: 'started' | 'done' | 'cancelled' | 'error',
    message?: string,
  ) => void;
  stopDaemonTts: () => Promise<ActionResultMessage>;
  queueFreeDaemonTts: () => Promise<ActionResultMessage>;
  speakDesktop: (text: string, voice?: string, volumePercent?: number) => Promise<ActionResultMessage>;
  fetchStatusFull: () => Promise<DaemonStatusFull | null>;
  fetchTargets: () => Promise<TargetsSnapshot | null>;
  fetchTmuxPanes: () => Promise<TmuxPaneInfo[]>;
  setPrimaryTarget: (target: string) => Promise<ActionResultMessage>;
  setTargetSlot: (slot: number, target: string) => Promise<ActionResultMessage>;
  clearTargetSlot: (slot: number) => Promise<ActionResultMessage>;
  clearAllTargets: () => Promise<ActionResultMessage>;
  dumpDataset: (onProgress?: (p: DatasetDumpProgress) => void) => Promise<DatasetDumpSummary>;
  refreshAll: () => Promise<void>;
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

interface PendingAction {
  action: string;
  resolve: (result: ActionResultMessage) => void;
  timer: ReturnType<typeof setTimeout>;
}

interface PendingWaiter<T> {
  resolve: (value: T) => void;
  reject: (err: Error) => void;
  timer: ReturnType<typeof setTimeout>;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function parseJson(raw: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

function parseRecord(raw: string): Record<string, unknown> | null {
  const value = parseJson(raw);
  return isRecord(value) ? value : null;
}

function normalizeStringRecord(value: unknown): Record<string, string> | undefined {
  if (!isRecord(value)) return undefined;
  const out: Record<string, string> = {};
  for (const [key, item] of Object.entries(value)) {
    if (typeof item === 'string') out[key] = item;
  }
  return out;
}

function toTargetsSnapshot(primary: unknown, slots: unknown, paneNames?: unknown): TargetsSnapshot {
  const normalizedSlots: Record<string, string> = {};
  if (isRecord(slots)) {
    for (const [key, value] of Object.entries(slots)) {
      if (typeof value === 'string') normalizedSlots[key] = value;
    }
  }

  return {
    primary: typeof primary === 'string' && primary.length > 0 ? primary : null,
    slots: normalizedSlots,
    pane_names: normalizeStringRecord(paneNames),
  };
}

function parseTargets(raw: string): TargetsSnapshot | null {
  const value = parseRecord(raw);
  if (!value) return null;
  if (!('primary' in value) && !('slots' in value)) return null;
  return toTargetsSnapshot(value.primary, value.slots, value.pane_names);
}

function parseStatusFull(raw: string): DaemonStatusFull | null {
  const value = parseRecord(raw);
  if (!value || typeof value.state !== 'string') return null;

  const targets = toTargetsSnapshot(value.target, value.slots, value.pane_names);
  const memory = isRecord(value.memory) ? value.memory : undefined;

  return {
    state: value.state,
    target: targets.primary,
    slots: targets.slots,
    pane_names: targets.pane_names,
    is_dictate: value.is_dictate === true,
    is_btw: value.is_btw === true,
    whisper_model: typeof value.whisper_model === 'string' ? value.whisper_model : '',
    tts_model: typeof value.tts_model === 'string' ? value.tts_model : '',
    tts_enabled: value.tts_enabled === true,
    tts_speaking: value.tts_speaking === true,
    voice: typeof value.voice === 'string' ? value.voice : '',
    memory: memory as unknown as DaemonStatusFull['memory'],
    client_mode_enabled:
      typeof value.client_mode_enabled === 'boolean' ? value.client_mode_enabled : undefined,
    client_connected: typeof value.client_connected === 'boolean' ? value.client_connected : undefined,
    route_tts_to_phone:
      typeof value.route_tts_to_phone === 'boolean' ? value.route_tts_to_phone : undefined,
  };
}

function parseTmuxPanes(raw: string): TmuxPaneInfo[] {
  const value = parseJson(raw);
  if (!Array.isArray(value)) return [];

  const panes: TmuxPaneInfo[] = [];
  for (const item of value) {
    if (!isRecord(item) || typeof item.id !== 'string') continue;
    panes.push({
      id: item.id,
      label: typeof item.label === 'string' ? item.label : '',
      command: typeof item.command === 'string' ? item.command : '',
      active: item.active === true,
    });
  }
  return panes;
}

function disconnectedResult(action: string, message: string): ActionResultMessage {
  return { type: 'ACTION_RESULT', action, success: false, message };
}

function partitionBatches(
  samples: PendingDatasetSample[],
  maxFiles: number,
  maxBytes: number,
): PendingDatasetSample[][] {
  const batches: PendingDatasetSample[][] = [];
  let current: PendingDatasetSample[] = [];
  let currentBytes = 0;

  for (const sample of samples) {
    const wouldExceedFiles = current.length >= maxFiles;
    const wouldExceedBytes = current.length > 0 && currentBytes + sample.size_bytes > maxBytes;
    if (wouldExceedFiles || wouldExceedBytes) {
      batches.push(current);
      current = [];
      currentBytes = 0;
    }
    current.push(sample);
    currentBytes += sample.size_bytes;
  }

  if (current.length > 0) batches.push(current);
  return batches;
}

function makeDumpId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  return `dump_${Date.now()}_${Math.random().toString(16).slice(2, 10)}`;
}

// ---------------------------------------------------------------------------
// Hook
// ---------------------------------------------------------------------------

export function useDaemonSocket(options: UseDaemonSocketOptions): DaemonClientApi {
  const { host, port, authToken } = options;

  const [connected, setConnected] = useState(false);

  const wsRef = useRef<WebSocket | null>(null);
  const pendingRef = useRef<Map<string, PendingAction>>(new Map());
  const dumpInProgressRef = useRef(false);
  const dumpReadyWaitersRef = useRef<Map<string, PendingWaiter<DatasetDumpReadyEvent>>>(new Map());
  const sampleAckWaitersRef = useRef<Map<string, PendingWaiter<DatasetSampleAckEvent>>>(new Map());
  const dumpAckWaitersRef = useRef<Map<string, PendingWaiter<DatasetDumpAckEvent>>>(new Map());
  const seqRef = useRef(0);

  // Latest options without making them socket-lifecycle dependencies.
  const optionsRef = useRef(options);
  optionsRef.current = options;

  const flushPending = useCallback((message: string) => {
    pendingRef.current.forEach((pending) => {
      clearTimeout(pending.timer);
      pending.resolve(disconnectedResult(pending.action, message));
    });
    pendingRef.current.clear();

    const err = new Error(message);
    dumpReadyWaitersRef.current.forEach((waiter) => {
      clearTimeout(waiter.timer);
      waiter.reject(err);
    });
    dumpReadyWaitersRef.current.clear();

    sampleAckWaitersRef.current.forEach((waiter) => {
      clearTimeout(waiter.timer);
      waiter.reject(err);
    });
    sampleAckWaitersRef.current.clear();

    dumpAckWaitersRef.current.forEach((waiter) => {
      clearTimeout(waiter.timer);
      waiter.reject(err);
    });
    dumpAckWaitersRef.current.clear();
  }, []);

  const sendRaw = useCallback((message: ClientInMessage): boolean => {
    const ws = wsRef.current;
    if (!ws || ws.readyState !== WebSocket.OPEN) return false;

    try {
      ws.send(JSON.stringify(message));
      return true;
    } catch {
      return false;
    }
  }, []);

  const sendAction = useCallback(
    (action: DaemonAction, payload?: ActionPayload, timeoutMs: number = ACTION_TIMEOUT_MS) => {
      const ws = wsRef.current;
      if (!ws || ws.readyState !== WebSocket.OPEN) {
        return Promise.resolve(disconnectedResult(action, 'Daemon disconnected'));
      }

      const requestId = `req_${++seqRef.current}_${Date.now()}`;

      return new Promise<ActionResultMessage>((resolve) => {
        const timer = setTimeout(() => {
          pendingRef.current.delete(requestId);
          resolve(disconnectedResult(action, 'Daemon request timed out'));
        }, timeoutMs);

        pendingRef.current.set(requestId, { action, resolve, timer });

        const message: ActionMessage = {
          type: 'ACTION',
          action,
          payload: payload ?? null,
          request_id: requestId,
        };

        try {
          ws.send(JSON.stringify(message));
        } catch (error) {
          clearTimeout(timer);
          pendingRef.current.delete(requestId);
          resolve(
            disconnectedResult(
              action,
              error instanceof Error ? error.message : 'Failed to send daemon action',
            ),
          );
        }
      });
    },
    [],
  );

  const handleMessage = useCallback((raw: string) => {
    const data = parseJson(raw) as DaemonOutEvent | null;
    if (!isRecord(data) || typeof data.type !== 'string') return;

    switch (data.type) {
      case 'CLIENT_STATUS':
        optionsRef.current.onClientStatus(data.enabled === true);
        break;

      case 'STATUS_UPDATE':
        optionsRef.current.onStatusUpdate(
          typeof data.target === 'string' && data.target.length > 0 ? data.target : null,
          data.is_btw === true,
          typeof data.target_name === 'string' ? data.target_name : data.target_name === null ? null : undefined,
        );
        break;

      case 'STATE_UPDATE':
        optionsRef.current.onStateUpdate(
          typeof data.state === 'string' && data.state.length > 0 ? data.state : 'idle',
        );
        break;

      case 'TARGETS_UPDATE':
        optionsRef.current.onTargetsUpdate(
          toTargetsSnapshot(data.primary, data.slots, data.pane_names),
        );
        break;

      case 'TTS_PROMPT':
        if (typeof data.text === 'string' && data.text.length > 0) {
          optionsRef.current.onTtsPrompt(data);
        }
        break;

      case 'TTS_CANCEL':
        optionsRef.current.onTtsCancel(
          typeof data.request_id === 'string' && data.request_id.length > 0 ? data.request_id : null,
        );
        break;

      case 'TTS_CLEAR':
        optionsRef.current.onTtsClear();
        break;

      case 'DATASET_DUMP_READY': {
        const waiter = dumpReadyWaitersRef.current.get(data.dump_id);
        if (waiter) {
          clearTimeout(waiter.timer);
          dumpReadyWaitersRef.current.delete(data.dump_id);
          waiter.resolve(data);
        }
        break;
      }

      case 'DATASET_SAMPLE_ACK': {
        const key = `${data.dump_id}:${data.sample_id}`;
        const waiter = sampleAckWaitersRef.current.get(key);
        if (waiter) {
          clearTimeout(waiter.timer);
          sampleAckWaitersRef.current.delete(key);
          waiter.resolve(data);
        }
        break;
      }

      case 'DATASET_DUMP_ACK': {
        const waiter = dumpAckWaitersRef.current.get(data.dump_id);
        if (waiter) {
          clearTimeout(waiter.timer);
          dumpAckWaitersRef.current.delete(data.dump_id);
          waiter.resolve(data);
        }
        break;
      }

      case 'ACTION_RESULT': {
        const requestId = typeof data.request_id === 'string' ? data.request_id : null;
        const pending = requestId ? pendingRef.current.get(requestId) : undefined;

        if (requestId && pending) {
          clearTimeout(pending.timer);
          pendingRef.current.delete(requestId);
          pending.resolve({
            type: 'ACTION_RESULT',
            action: typeof data.action === 'string' ? data.action : pending.action,
            success: data.success === true,
            message: typeof data.message === 'string' ? data.message : '',
            request_id: requestId,
          });
          break;
        }

        // Unsolicited failure (including `deliver_text` / `resend` / `key_press` rejections).
        if (data.success !== true) {
          optionsRef.current.onActionError(
            typeof data.message === 'string' && data.message.length > 0
              ? data.message
              : data.action === 'deliver_text'
                ? 'Delivery failed'
                : 'Daemon action failed',
          );
        }
        break;
      }

      case 'ERROR':
        optionsRef.current.onActionError(
          typeof data.message === 'string' && data.message.length > 0
            ? data.message
            : 'Unknown daemon error',
        );
        break;

      default:
        break;
    }
  }, []);

  // -------------------------------------------------------------------------
  // Outbound messages
  // -------------------------------------------------------------------------

  const deliverText = useCallback(
    (params: DeliverTextParams): boolean => {
      const message: DeliverTextMessage = {
        type: 'DELIVER_TEXT',
        text: params.text,
        is_btw: params.isBtw ?? false,
        is_dictate: params.isDictate ?? false,
        slot: params.slot ?? null,
        target: params.target ?? null,
        press_enter: params.pressEnter ?? true,
        ...(params.requestId ? { request_id: params.requestId } : {}),
      };
      return sendRaw(message);
    },
    [sendRaw],
  );

  const sendKey = useCallback(
    (params: SendKeyParams): boolean => {
      const message: KeyPressMessage = {
        type: 'KEY_PRESS',
        key: params.key,
        is_dictate: params.isDictate ?? false,
        slot: params.slot ?? null,
        target: params.target ?? null,
      };
      return sendRaw(message);
    },
    [sendRaw],
  );

  const resend = useCallback(
    (params?: { isDictate?: boolean; slot?: number; target?: string }): boolean =>
      deliverText({
        text: RESEND_TOKEN,
        isDictate: params?.isDictate,
        slot: params?.slot,
        target: params?.target,
      }),
    [deliverText],
  );

  const sendClientState = useCallback(
    (state: ClientStateValue) => {
      sendRaw({ type: 'CLIENT_STATE', state });
    },
    [sendRaw],
  );

  const setTtsRouting = useCallback(
    (routeToPhone: boolean) => {
      sendRaw({ type: 'SET_TTS_ROUTING', route_to_phone: routeToPhone });
    },
    [sendRaw],
  );

  const sendTtsAck = useCallback(
    (
      requestId: string,
      status: 'started' | 'done' | 'cancelled' | 'error',
      message?: string,
    ) => {
      if (!requestId) return;
      const ack: TtsAckMessage = {
        type: 'TTS_ACK',
        request_id: requestId,
        status,
        ...(message ? { message } : {}),
      };
      sendRaw(ack);
    },
    [sendRaw],
  );

  // -------------------------------------------------------------------------
  // Queries / actions
  // -------------------------------------------------------------------------

  const fetchStatusFull = useCallback(async (): Promise<DaemonStatusFull | null> => {
    const result = await sendAction('status_full');
    if (!result.success) return null;

    const status = parseStatusFull(result.message);
    if (!status) return null;

    optionsRef.current.onStatusFull(status);
    return status;
  }, [sendAction]);

  const fetchTargets = useCallback(async (): Promise<TargetsSnapshot | null> => {
    const result = await sendAction('target_list');
    if (!result.success) return null;

    const snapshot = parseTargets(result.message);
    if (!snapshot) return null;

    optionsRef.current.onTargetsUpdate(snapshot);
    return snapshot;
  }, [sendAction]);

  const fetchTmuxPanes = useCallback(async (): Promise<TmuxPaneInfo[]> => {
    const result = await sendAction('list_tmux_panes');
    if (!result.success) return [];

    const panes = parseTmuxPanes(result.message);
    optionsRef.current.onTmuxPanesLoaded(panes);
    return panes;
  }, [sendAction]);

  const setPrimaryTarget = useCallback(
    async (target: string): Promise<ActionResultMessage> => {
      const result = await sendAction('target_set', { target });
      if (result.success) {
        const snapshot = parseTargets(result.message);
        if (snapshot) optionsRef.current.onTargetsUpdate(snapshot);
      }
      return result;
    },
    [sendAction],
  );

  const setTargetSlot = useCallback(
    async (slot: number, target: string): Promise<ActionResultMessage> => {
      const result = await sendAction('target_slot_set', { slot, target });
      if (result.success) {
        const snapshot = parseTargets(result.message);
        if (snapshot) optionsRef.current.onTargetsUpdate(snapshot);
      }
      return result;
    },
    [sendAction],
  );

  const clearTargetSlot = useCallback(
    async (slot: number): Promise<ActionResultMessage> => {
      const result = await sendAction('target_slot_clear', { slot });
      if (result.success) {
        const snapshot = parseTargets(result.message);
        if (snapshot) optionsRef.current.onTargetsUpdate(snapshot);
      }
      return result;
    },
    [sendAction],
  );

  const clearAllTargets = useCallback(async (): Promise<ActionResultMessage> => {
    const result = await sendAction('target_clear_all');
    if (result.success) {
      const snapshot = parseTargets(result.message);
      if (snapshot) optionsRef.current.onTargetsUpdate(snapshot);
    }
    return result;
  }, [sendAction]);

  const stopDaemonTts = useCallback(
    (): Promise<ActionResultMessage> => sendAction('stop_tts'),
    [sendAction],
  );

  const queueFreeDaemonTts = useCallback(
    (): Promise<ActionResultMessage> => sendAction('queue_free'),
    [sendAction],
  );

  const speakDesktop = useCallback(
    (text: string, voice?: string, volumePercent?: number): Promise<ActionResultMessage> => {
      const payload: { text: string; voice?: string; volume?: number } = { text };
      if (voice) payload.voice = voice;
      if (volumePercent !== undefined && Number.isFinite(volumePercent)) {
        payload.volume = Math.max(0, Math.min(1, volumePercent / 100));
      }
      return sendAction('speak', payload);
    },
    [sendAction],
  );

  const waitForDumpReady = useCallback(
    (dumpId: string) =>
      new Promise<DatasetDumpReadyEvent>((resolve, reject) => {
        const timer = setTimeout(() => {
          dumpReadyWaitersRef.current.delete(dumpId);
          reject(new Error('DATASET_DUMP_READY timed out'));
        }, DUMP_READY_TIMEOUT_MS);
        dumpReadyWaitersRef.current.set(dumpId, { resolve, reject, timer });
      }),
    [],
  );

  const waitForSampleAck = useCallback(
    (dumpId: string, sampleId: string) => {
      const key = `${dumpId}:${sampleId}`;
      return new Promise<DatasetSampleAckEvent>((resolve, reject) => {
        const timer = setTimeout(() => {
          sampleAckWaitersRef.current.delete(key);
          reject(new Error(`DATASET_SAMPLE_ACK timed out for ${sampleId}`));
        }, SAMPLE_ACK_TIMEOUT_MS);
        sampleAckWaitersRef.current.set(key, { resolve, reject, timer });
      });
    },
    [],
  );

  const waitForDumpAck = useCallback(
    (dumpId: string) =>
      new Promise<DatasetDumpAckEvent>((resolve, reject) => {
        const timer = setTimeout(() => {
          dumpAckWaitersRef.current.delete(dumpId);
          reject(new Error('DATASET_DUMP_ACK timed out'));
        }, DUMP_ACK_TIMEOUT_MS);
        dumpAckWaitersRef.current.set(dumpId, { resolve, reject, timer });
      }),
    [],
  );

  const dumpDataset = useCallback(
    async (onProgress?: (p: DatasetDumpProgress) => void): Promise<DatasetDumpSummary> => {
      const summary: DatasetDumpSummary = {
        committed: 0,
        alreadyExisted: 0,
        failed: 0,
        errors: [],
      };

      if (dumpInProgressRef.current) {
        summary.errors.push('Dataset dump already in progress');
        return summary;
      }

      const ws = wsRef.current;
      if (!ws || ws.readyState !== WebSocket.OPEN) {
        summary.errors.push('Daemon disconnected');
        return summary;
      }

      const allSamples = localDataset.listPendingSamples();
      if (allSamples.length === 0) {
        return summary;
      }

      dumpInProgressRef.current = true;
      try {
        const totalAllBytes = allSamples.reduce((acc, s) => acc + s.size_bytes, 0);
        let sentAllBytes = 0;
        let completedAllFiles = 0;

        let batches = partitionBatches(allSamples, DEFAULT_MAX_BATCH_FILES, DEFAULT_MAX_BATCH_BYTES);

        for (let bIdx = 0; bIdx < batches.length; bIdx++) {
          const batch = batches[bIdx];
          const activeWs = wsRef.current;
          if (!activeWs || activeWs.readyState !== WebSocket.OPEN) {
            summary.errors.push('Daemon disconnected before batch started');
            break;
          }

          const dumpId = makeDumpId();
          const batchTotalBytes = batch.reduce((acc, s) => acc + s.size_bytes, 0);

          const readyPromise = waitForDumpReady(dumpId);
          const beginSent = sendRaw({
            type: 'DATASET_DUMP_BEGIN',
            dump_id: dumpId,
            expected_count: batch.length,
            total_bytes: batchTotalBytes,
          });
          if (!beginSent) {
            summary.errors.push('Failed to send DATASET_DUMP_BEGIN');
            break;
          }

          let ready: DatasetDumpReadyEvent;
          try {
            ready = await readyPromise;
          } catch (err) {
            summary.errors.push(err instanceof Error ? err.message : 'DATASET_DUMP_READY failed');
            if (wsRef.current?.readyState === WebSocket.OPEN) {
              sendRaw({ type: 'DATASET_DUMP_ABORT', dump_id: dumpId });
            }
            break;
          }

          const maxChunkBytes = Math.max(
            1,
            Math.min(DEFAULT_MAX_CHUNK_BYTES, ready.max_chunk_bytes || DEFAULT_MAX_CHUNK_BYTES),
          );
          const maxFileBytes =
            ready.max_file_bytes && ready.max_file_bytes > 0 ? ready.max_file_bytes : Number.MAX_SAFE_INTEGER;

          // Respect daemon-returned batch limits for any remaining batches.
          if (bIdx + 1 < batches.length) {
            const daemonMaxFiles =
              ready.max_batch_files && ready.max_batch_files > 0
                ? Math.min(DEFAULT_MAX_BATCH_FILES, ready.max_batch_files)
                : DEFAULT_MAX_BATCH_FILES;
            const daemonMaxBytes =
              ready.max_batch_bytes && ready.max_batch_bytes > 0
                ? Math.min(DEFAULT_MAX_BATCH_BYTES, ready.max_batch_bytes)
                : DEFAULT_MAX_BATCH_BYTES;
            const remaining = batches.slice(bIdx + 1).flat();
            batches = [
              ...batches.slice(0, bIdx + 1),
              ...partitionBatches(remaining, daemonMaxFiles, daemonMaxBytes),
            ];
          }

          const batchSampleIds = batch.map((s) => s.sample_id);
          localDataset.markDumpSamplesActive(batchSampleIds);

          let stagedCount = 0;
          let aborted = false;

          try {
            for (const sample of batch) {
              if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) {
                summary.errors.push('Daemon disconnected during transfer');
                aborted = true;
                break;
              }

              if (sample.size_bytes > maxFileBytes) {
                summary.failed++;
                summary.errors.push(`${sample.filename}: exceeds max_file_bytes (${maxFileBytes})`);
                completedAllFiles++;
                continue;
              }

              onProgress?.({
                batchIndex: bIdx + 1,
                batchCount: batches.length,
                completedFiles: completedAllFiles,
                totalFiles: allSamples.length,
                sentBytes: sentAllBytes,
                totalBytes: totalAllBytes,
                currentFilename: sample.filename,
              });

              const sampleBeginOk = sendRaw({
                type: 'DATASET_SAMPLE_BEGIN',
                dump_id: dumpId,
                sample_id: sample.sample_id,
                source: sample.source,
                filename: sample.filename,
                size_bytes: sample.size_bytes,
                file_sha256: sample.file_sha256,
                sample_rate: sample.sample_rate,
                duration_ms: sample.duration_ms,
                created_at: sample.created_at,
              });
              if (!sampleBeginOk) {
                summary.errors.push(`${sample.filename}: failed to send DATASET_SAMPLE_BEGIN`);
                aborted = true;
                break;
              }

              let offset = 0;
              let chunkFailed = false;
              while (offset < sample.size_bytes) {
                const currentWs = wsRef.current;
                if (!currentWs || currentWs.readyState !== WebSocket.OPEN) {
                  chunkFailed = true;
                  aborted = true;
                  summary.errors.push(`${sample.filename}: disconnected while streaming chunks`);
                  break;
                }
                const toRead = Math.min(maxChunkBytes, sample.size_bytes - offset);
                const chunk = localDataset.readSampleChunkBytes(sample.sample_id, offset, toRead);
                if (chunk.byteLength === 0) {
                  chunkFailed = true;
                  summary.failed++;
                  summary.errors.push(`${sample.filename}: unexpected EOF at offset ${offset}`);
                  break;
                }
                try {
                  currentWs.send(chunk);
                } catch (err) {
                  chunkFailed = true;
                  aborted = true;
                  summary.errors.push(
                    `${sample.filename}: send failed (${err instanceof Error ? err.message : 'error'})`,
                  );
                  break;
                }
                offset += chunk.byteLength;
                sentAllBytes += chunk.byteLength;
                onProgress?.({
                  batchIndex: bIdx + 1,
                  batchCount: batches.length,
                  completedFiles: completedAllFiles,
                  totalFiles: allSamples.length,
                  sentBytes: sentAllBytes,
                  totalBytes: totalAllBytes,
                  currentFilename: sample.filename,
                });
              }

              if (chunkFailed) {
                completedAllFiles++;
                if (aborted) break;
                continue;
              }

              const ackPromise = waitForSampleAck(dumpId, sample.sample_id);
              const sampleEndOk = sendRaw({
                type: 'DATASET_SAMPLE_END',
                dump_id: dumpId,
                sample_id: sample.sample_id,
              });
              if (!sampleEndOk) {
                summary.errors.push(`${sample.filename}: failed to send DATASET_SAMPLE_END`);
                aborted = true;
                break;
              }

              try {
                const sampleAck = await ackPromise;
                if (
                  sampleAck.status === 'staged_verified' ||
                  sampleAck.status === 'already_exists_verified'
                ) {
                  stagedCount++;
                } else {
                  summary.failed++;
                  summary.errors.push(
                    `${sample.filename}: ${sampleAck.reason || 'staging verification failed'}`,
                  );
                }
              } catch (err) {
                summary.errors.push(
                  `${sample.filename}: ${err instanceof Error ? err.message : 'sample ack failed'}`,
                );
                aborted = true;
                break;
              }

              completedAllFiles++;
            }

            if (aborted || stagedCount === 0) {
              if (wsRef.current?.readyState === WebSocket.OPEN) {
                sendRaw({ type: 'DATASET_DUMP_ABORT', dump_id: dumpId });
              }
              if (aborted) break;
              continue;
            }

            const dumpAckPromise = waitForDumpAck(dumpId);
            const commitOk = sendRaw({
              type: 'DATASET_DUMP_COMMIT',
              dump_id: dumpId,
            });
            if (!commitOk) {
              summary.errors.push('Failed to send DATASET_DUMP_COMMIT');
              break;
            }

            const dumpAck = await dumpAckPromise;
            // CRITICAL DELETION INVARIANT: pass ONLY ack.verified to verifyAndDeleteSamples.
            if (Array.isArray(dumpAck.verified) && dumpAck.verified.length > 0) {
              localDataset.verifyAndDeleteSamples(dumpAck.verified);
              for (const item of dumpAck.verified) {
                if (item.status === 'committed') summary.committed++;
                else if (item.status === 'already_exists_verified') summary.alreadyExisted++;
              }
            }
            if (Array.isArray(dumpAck.failed) && dumpAck.failed.length > 0) {
              summary.failed += dumpAck.failed.length;
              for (const fail of dumpAck.failed) {
                summary.errors.push(`${fail.sample_id}: ${fail.reason}`);
              }
            }
          } catch (err) {
            summary.errors.push(err instanceof Error ? err.message : 'Dataset dump failed');
            if (wsRef.current?.readyState === WebSocket.OPEN) {
              sendRaw({ type: 'DATASET_DUMP_ABORT', dump_id: dumpId });
            }
            break;
          } finally {
            localDataset.clearDumpSamplesActive();
          }
        }

        onProgress?.({
          batchIndex: batches.length,
          batchCount: batches.length,
          completedFiles: allSamples.length,
          totalFiles: allSamples.length,
          sentBytes: sentAllBytes,
          totalBytes: totalAllBytes,
          currentFilename: '',
        });

        return summary;
      } finally {
        dumpInProgressRef.current = false;
      }
    },
    [sendRaw, waitForDumpReady, waitForSampleAck, waitForDumpAck],
  );

  const refreshAll = useCallback(async (): Promise<void> => {
    await Promise.all([fetchStatusFull(), fetchTargets(), fetchTmuxPanes()]);
  }, [fetchStatusFull, fetchTargets, fetchTmuxPanes]);

  const refreshAllRef = useRef(refreshAll);
  refreshAllRef.current = refreshAll;

  // Keep daemon TTS routing in sync without ever reconnecting.
  useEffect(() => {
    sendRaw({ type: 'SET_TTS_ROUTING', route_to_phone: options.phoneTtsEnabled });
  }, [options.phoneTtsEnabled, sendRaw]);

  // -------------------------------------------------------------------------
  // Socket lifecycle: depends ONLY on host / port / authToken
  // -------------------------------------------------------------------------

  useEffect(() => {
    let disposed = false;
    let activeWs: WebSocket | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;

    setConnected(false);

    const scheduleReconnect = () => {
      if (disposed) return;
      if (reconnectTimer !== null) clearTimeout(reconnectTimer);
      reconnectTimer = setTimeout(() => {
        reconnectTimer = null;
        connect();
      }, RECONNECT_DELAY_MS);
    };

    const connect = () => {
      if (disposed) return;

      const trimmedToken = authToken.trim();
      const wsUrl = trimmedToken
        ? `ws://${host}:${port}?token=${encodeURIComponent(trimmedToken)}`
        : `ws://${host}:${port}`;

      let ws: WebSocket;
      try {
        ws = new WebSocket(wsUrl);
      } catch {
        scheduleReconnect();
        return;
      }

      activeWs = ws;
      wsRef.current = ws;

      ws.onopen = () => {
        if (disposed || wsRef.current !== ws) return;

        // Send AUTH frame first when authToken is configured.
        if (trimmedToken.length > 0) {
          try {
            const authMsg: ClientInMessage = { type: 'AUTH', token: trimmedToken };
            ws.send(JSON.stringify(authMsg));
          } catch {
            // Best-effort; daemon will reject if auth required.
          }
        }

        setConnected(true);
        optionsRef.current.onConnectionChange(true, 'Daemon connected');

        try {
          const routing: ClientInMessage = {
            type: 'SET_TTS_ROUTING',
            route_to_phone: optionsRef.current.phoneTtsEnabled,
          };
          ws.send(JSON.stringify(routing));
        } catch {
          // A later route change or reconnect will resend routing.
        }

        void refreshAllRef.current().catch(() => {});
      };

      ws.onmessage = (event: MessageEvent) => {
        if (disposed || wsRef.current !== ws) return;
        if (typeof event.data !== 'string') return;
        handleMessage(event.data);
      };

      ws.onclose = () => {
        if (disposed || wsRef.current !== ws) return;

        wsRef.current = null;
        setConnected(false);
        flushPending('Daemon disconnected');
        optionsRef.current.onConnectionChange(false, 'Reconnecting...');
        scheduleReconnect();
      };

      ws.onerror = () => {
        if (disposed || wsRef.current !== ws) return;
        setConnected(false);
      };
    };

    connect();

    return () => {
      disposed = true;

      if (reconnectTimer !== null) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }

      const ws = activeWs;
      if (ws) {
        ws.onopen = null;
        ws.onmessage = null;
        ws.onclose = null;
        ws.onerror = null;

        if (wsRef.current === ws) wsRef.current = null;

        try {
          ws.close();
        } catch {
          // Already closed.
        }
      }

      flushPending('Daemon disconnected');
    };
    // Intentionally ONLY host/port/authToken.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [host, port, authToken]);

  return {
    connected,
    deliverText,
    sendKey,
    resend,
    sendClientState,
    setTtsRouting,
    sendTtsAck,
    stopDaemonTts,
    queueFreeDaemonTts,
    speakDesktop,
    fetchStatusFull,
    fetchTargets,
    fetchTmuxPanes,
    setPrimaryTarget,
    setTargetSlot,
    clearTargetSlot,
    clearAllTargets,
    dumpDataset,
    refreshAll,
  };
}
