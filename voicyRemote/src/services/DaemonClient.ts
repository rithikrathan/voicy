/**
 * WebSocket client for the Voicy desktop daemon.
 *
 * The connection lifecycle is intentionally keyed **only** on `host` / `port`.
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
  DeliverTextMessage,
  KeyPressMessage,
  ModelsSnapshot,
  TargetsSnapshot,
  TmuxPaneInfo,
  VoiceCatalogEntry,
} from '../types/voicy';

const RECONNECT_DELAY_MS = 2000;
const ACTION_TIMEOUT_MS = 6000;
const RESEND_TOKEN = '__VOICY_RESEND__';

// ---------------------------------------------------------------------------
// Public API (kept in sync with Wave 3 `App.tsx`)
// ---------------------------------------------------------------------------

export interface UseDaemonSocketOptions {
  host: string;
  port: string;
  phoneTtsEnabled: boolean;
  onClientStatus: (enabled: boolean) => void;
  onStatusUpdate: (target: string | null, isBtw: boolean) => void;
  onStateUpdate: (state: string) => void;
  onTargetsUpdate: (snapshot: TargetsSnapshot) => void;
  onTtsPrompt: (text: string) => void;
  onActionError: (message: string) => void;
  onStatusFull: (status: DaemonStatusFull) => void;
  onVoicesLoaded: (voices: VoiceCatalogEntry[]) => void;
  onModelsLoaded: (models: ModelsSnapshot) => void;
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
  fetchModels: () => Promise<ModelsSnapshot | null>;
  setModel: (name: string) => Promise<ActionResultMessage>;
  fetchVoices: () => Promise<VoiceCatalogEntry[]>;
  setDatasetAudio: (enabled: boolean) => Promise<ActionResultMessage>;
  setDatasetText: (enabled: boolean) => Promise<ActionResultMessage>;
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

function toTargetsSnapshot(primary: unknown, slots: unknown): TargetsSnapshot {
  const normalizedSlots: Record<string, string> = {};
  if (isRecord(slots)) {
    for (const [key, value] of Object.entries(slots)) {
      if (typeof value === 'string') normalizedSlots[key] = value;
    }
  }

  return {
    primary: typeof primary === 'string' && primary.length > 0 ? primary : null,
    slots: normalizedSlots,
  };
}

function parseTargets(raw: string): TargetsSnapshot | null {
  const value = parseRecord(raw);
  if (!value) return null;
  if (!('primary' in value) && !('slots' in value)) return null;
  return toTargetsSnapshot(value.primary, value.slots);
}

function parseStatusFull(raw: string): DaemonStatusFull | null {
  const value = parseRecord(raw);
  if (!value || typeof value.state !== 'string') return null;

  const targets = toTargetsSnapshot(value.target, value.slots);
  const memory = isRecord(value.memory) ? value.memory : undefined;
  const dataset = isRecord(value.dataset) ? value.dataset : undefined;

  return {
    state: value.state,
    target: targets.primary,
    slots: targets.slots,
    is_dictate: value.is_dictate === true,
    is_btw: value.is_btw === true,
    whisper_model: typeof value.whisper_model === 'string' ? value.whisper_model : '',
    tts_model: typeof value.tts_model === 'string' ? value.tts_model : '',
    tts_enabled: value.tts_enabled === true,
    tts_speaking: value.tts_speaking === true,
    voice: typeof value.voice === 'string' ? value.voice : '',
    memory: memory as unknown as DaemonStatusFull['memory'],
    dataset: dataset as unknown as DaemonStatusFull['dataset'],
    client_mode_enabled:
      typeof value.client_mode_enabled === 'boolean' ? value.client_mode_enabled : undefined,
    client_connected: typeof value.client_connected === 'boolean' ? value.client_connected : undefined,
    route_tts_to_phone:
      typeof value.route_tts_to_phone === 'boolean' ? value.route_tts_to_phone : undefined,
  };
}

function parseModels(raw: string): ModelsSnapshot | null {
  const value = parseRecord(raw);
  if (!value || typeof value.active !== 'string') return null;

  const available = Array.isArray(value.available)
    ? value.available.filter((item): item is string => typeof item === 'string')
    : [];

  return { active: value.active, available };
}

function parseVoices(raw: string): VoiceCatalogEntry[] | null {
  const value = parseJson(raw);
  if (!Array.isArray(value)) return null;

  const voices: VoiceCatalogEntry[] = [];
  for (const item of value) {
    if (!isRecord(item) || typeof item.name !== 'string' || item.name.trim().length === 0) continue;
    voices.push({
      name: item.name,
      description: typeof item.description === 'string' ? item.description : '',
    });
  }
  return voices;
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

// ---------------------------------------------------------------------------
// Hook
// ---------------------------------------------------------------------------

export function useDaemonSocket(options: UseDaemonSocketOptions): DaemonClientApi {
  const { host, port } = options;

  const [connected, setConnected] = useState(false);

  const wsRef = useRef<WebSocket | null>(null);
  const pendingRef = useRef<Map<string, PendingAction>>(new Map());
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

  /**
   * Send an `ACTION` frame and resolve with its `ACTION_RESULT`.
   *
   * Never rejects: disconnects and timeouts resolve a `success: false` result
   * so callers can stay simple and crash-free.
   */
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
        );
        break;

      case 'STATE_UPDATE':
        optionsRef.current.onStateUpdate(
          typeof data.state === 'string' && data.state.length > 0 ? data.state : 'idle',
        );
        break;

      case 'TARGETS_UPDATE':
        optionsRef.current.onTargetsUpdate(toTargetsSnapshot(data.primary, data.slots));
        break;

      case 'TTS_PROMPT':
        if (typeof data.text === 'string' && data.text.length > 0) {
          optionsRef.current.onTtsPrompt(data.text);
        }
        break;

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

        // Unsolicited failure (e.g. `resend` / `key_press` rejections).
        if (data.success !== true) {
          optionsRef.current.onActionError(
            typeof data.message === 'string' && data.message.length > 0
              ? data.message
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

  const fetchVoices = useCallback(async (): Promise<VoiceCatalogEntry[]> => {
    const result = await sendAction('list_voices');
    if (!result.success) return [];

    const voices = parseVoices(result.message);
    if (!voices) return [];

    optionsRef.current.onVoicesLoaded(voices);
    return voices;
  }, [sendAction]);

  const fetchModels = useCallback(async (): Promise<ModelsSnapshot | null> => {
    const result = await sendAction('list_models');
    if (!result.success) return null;

    const models = parseModels(result.message);
    if (!models) return null;

    optionsRef.current.onModelsLoaded(models);
    return models;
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

  const setModel = useCallback(
    async (name: string): Promise<ActionResultMessage> => {
      const result = await sendAction('set_model', { name }, 32000);
      if (result.success) await fetchModels();
      return result;
    },
    [sendAction, fetchModels],
  );

  const setDatasetAudio = useCallback(
    async (enabled: boolean): Promise<ActionResultMessage> => {
      const result = await sendAction('dataset_audio', { enabled });
      if (result.success) await fetchStatusFull();
      return result;
    },
    [sendAction, fetchStatusFull],
  );

  const setDatasetText = useCallback(
    async (enabled: boolean): Promise<ActionResultMessage> => {
      const result = await sendAction('dataset_text', { enabled });
      if (result.success) await fetchStatusFull();
      return result;
    },
    [sendAction, fetchStatusFull],
  );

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
        // UI volume is 0..100; rodio::Sink::set_volume expects 0.0..1.0.
        payload.volume = Math.max(0, Math.min(1, volumePercent / 100));
      }
      return sendAction('speak', payload);
    },
    [sendAction],
  );

  const refreshAll = useCallback(async (): Promise<void> => {
    await Promise.all([
      fetchStatusFull(),
      fetchTargets(),
      fetchVoices(),
      fetchModels(),
      fetchTmuxPanes(),
    ]);
  }, [fetchStatusFull, fetchTargets, fetchVoices, fetchModels, fetchTmuxPanes]);

  const refreshAllRef = useRef(refreshAll);
  refreshAllRef.current = refreshAll;

  // Keep daemon TTS routing in sync without ever reconnecting. `onopen` also
  // sends the latest value from `optionsRef`.
  useEffect(() => {
    sendRaw({ type: 'SET_TTS_ROUTING', route_to_phone: options.phoneTtsEnabled });
  }, [options.phoneTtsEnabled, sendRaw]);

  // -------------------------------------------------------------------------
  // Socket lifecycle: depends ONLY on host / port
  // -------------------------------------------------------------------------

  useEffect(() => {
    let disposed = false;
    let activeWs: WebSocket | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;

    // A host/port change starts a fresh connection; never show the previous
    // socket's "connected" state in the meantime.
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

      let ws: WebSocket;
      try {
        ws = new WebSocket(`ws://${host}:${port}`);
      } catch {
        scheduleReconnect();
        return;
      }

      activeWs = ws;
      wsRef.current = ws;

      ws.onopen = () => {
        if (disposed || wsRef.current !== ws) return;

        setConnected(true);
        optionsRef.current.onConnectionChange(true, 'Daemon connected');

        try {
          const routing: ClientInMessage = {
            type: 'SET_TTS_ROUTING',
            route_to_phone: optionsRef.current.phoneTtsEnabled,
          };
          ws.send(JSON.stringify(routing));
        } catch {
          // The socket is still considered connected; a later route change or
          // reconnect will resend routing.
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
    // Intentionally ONLY host/port: voice, volume, targets and callbacks must
    // never reconnect the socket.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [host, port]);

  return {
    connected,
    deliverText,
    sendKey,
    resend,
    sendClientState,
    setTtsRouting,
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
    fetchModels,
    setModel,
    fetchVoices,
    setDatasetAudio,
    setDatasetText,
    refreshAll,
  };
}
