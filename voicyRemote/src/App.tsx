import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  ArrowLeft,
  Send,
  Server,
  Settings,
  SlidersHorizontal,
  Trash2,
  Volume2,
} from 'lucide-react';
import { STORAGE_KEYS } from './types/voicy';
import type {
  AndroidVoiceInfo,
  DaemonStatusFull,
  DeliveryTargetSelection,
  OrbState,
  TmuxPaneInfo,
  TtsPromptEvent,
} from './types/voicy';
import { useDaemonSocket } from './services/DaemonClient';
import type { DaemonClientApi } from './services/DaemonClient';
import {
  localDataset,
  type DatasetDumpProgress,
  type DatasetDumpSummary,
  type DatasetStats,
} from './services/LocalDatasetService';
import { VectorOrb } from './components/VectorOrb';
import { TargetDropdown } from './components/TargetDropdown';
import { TranscriptComposer } from './components/TranscriptComposer';
import { ActionDrawer } from './components/ActionDrawer';
import { DaemonSettingsSection } from './components/DaemonSettingsSection';
import { localTts } from './services/LocalTtsService';
import { localStt } from './services/LocalSttService';

const SWIPE_ACTIVATE_PX = 18;
const DISCARD_TRIGGER_PX = 85;
const SEND_TRIGGER_PX = 85;
const TAP_SLOP_PX = 12;
const MAX_DRAG_PX = 115;

const ORB_STATES = new Set<string>(['idle', 'listening', 'transcribing', 'response', 'compute']);

const normalizeOrbState = (raw: string): OrbState | null => {
  const value = raw.toLowerCase();
  if (value === 'speaking') return 'response';
  return ORB_STATES.has(value) ? (value as OrbState) : null;
};

const readStoredTargetSelection = (): DeliveryTargetSelection => {
  try {
    const raw = localStorage.getItem(STORAGE_KEYS.targetMode);
    if (!raw) return { kind: 'primary' };
    const parsed: unknown = JSON.parse(raw);
    if (parsed && typeof parsed === 'object' && 'kind' in parsed) {
      const candidate = parsed as { kind?: unknown; slot?: unknown };
      if (candidate.kind === 'dictate') return { kind: 'dictate' };
      if (
        candidate.kind === 'slot' &&
        typeof candidate.slot === 'number' &&
        Number.isInteger(candidate.slot) &&
        candidate.slot >= 0 &&
        candidate.slot <= 255
      ) {
        return { kind: 'slot', slot: candidate.slot };
      }
      if (candidate.kind === 'primary') return { kind: 'primary' };
    }
  } catch {
    // Ignore malformed persisted selection.
  }
  return { kind: 'primary' };
};

const buildDeliveryOptions = (selection: DeliveryTargetSelection) => ({
  isDictate: selection.kind === 'dictate',
  slot: selection.kind === 'slot' ? selection.slot : undefined,
});

const readInitialLocalDatasetEnabled = (): boolean => {
  const stored = localStorage.getItem(STORAGE_KEYS.localDatasetEnabled);
  if (stored === 'true') return true;
  if (stored === 'false') return false;
  return localDataset.isCollectionEnabled();
};

export default function App() {
  // Connection and settings
  const [daemonHost, setDaemonHost] = useState(
    () => localStorage.getItem(STORAGE_KEYS.host) || '192.168.1.100',
  );
  const [daemonPort, setDaemonPort] = useState(
    () => localStorage.getItem(STORAGE_KEYS.port) || '9099',
  );
  const [authToken, setAuthToken] = useState(
    () => localStorage.getItem(STORAGE_KEYS.authToken) || '',
  );
  const [showSettings, setShowSettings] = useState(false);
  const [connected, setConnected] = useState(false);

  // Client / delivery state
  const [clientEnabled, setClientEnabled] = useState(true);
  const [isBtwMode, setIsBtwMode] = useState(
    () => localStorage.getItem(STORAGE_KEYS.isBtw) === 'true',
  );
  const [targetSelection, setTargetSelection] =
    useState<DeliveryTargetSelection>(readStoredTargetSelection);
  const [primaryTarget, setPrimaryTarget] = useState<string | null>(null);
  const [slots, setSlots] = useState<Record<string, string>>({});
  const [paneNames, setPaneNames] = useState<Record<string, string>>({});

  // UI / orb state
  const [activeState, setActiveState] = useState<OrbState>('idle');
  const [lastAction, setLastAction] = useState('');
  const [activeVoice, setActiveVoice] = useState(
    () => localStorage.getItem(STORAGE_KEYS.activeVoice) || '',
  );
  const [volume, setVolume] = useState(() => {
    const raw = localStorage.getItem(STORAGE_KEYS.volume);
    if (raw === null) return 100;
    const stored = Number(raw);
    if (!Number.isFinite(stored)) return 100;
    return Math.min(100, Math.max(0, stored));
  });
  const [phoneTtsEnabled, setPhoneTtsEnabled] = useState(
    () => localStorage.getItem(STORAGE_KEYS.phoneTts) === 'true',
  );
  const [headsetMode, setHeadsetMode] = useState<'toggle' | 'ptt'>(
    () => (localStorage.getItem(STORAGE_KEYS.headsetMode) as 'toggle' | 'ptt') || 'toggle',
  );
  const [sttAvailable, setSttAvailable] = useState(false);
  const [isTtsSpeaking, setIsTtsSpeaking] = useState(false);

  // Daemon telemetry & Android voices
  const [daemonStatusFull, setDaemonStatusFull] = useState<DaemonStatusFull | null>(null);
  const [androidVoices, setAndroidVoices] = useState<AndroidVoiceInfo[]>([]);
  const [, setTmuxPanes] = useState<TmuxPaneInfo[]>([]);

  // Local dataset state
  const [localDatasetEnabled, setLocalDatasetEnabled] = useState<boolean>(
    readInitialLocalDatasetEnabled,
  );
  const [datasetStats, setDatasetStats] = useState<DatasetStats>(() => localDataset.getStats());
  const [isDumpingDataset, setIsDumpingDataset] = useState(false);
  const [dumpProgress, setDumpProgress] = useState<DatasetDumpProgress | null>(null);
  const [lastDumpSummary, setLastDumpSummary] = useState<DatasetDumpSummary | null>(null);

  // Recording / gesture state
  const [isRecording, setIsRecording] = useState(false);
  const [dragY, setDragY] = useState(0);
  const [isSendingAnim, setIsSendingAnim] = useState(false);
  const [isDiscarding, setIsDiscarding] = useState(false);
  const [isDrawerOpen, setIsDrawerOpen] = useState(false);
  const [isTargetMenuOpen, setIsTargetMenuOpen] = useState(false);
  const [isViewportShrunk, setIsViewportShrunk] = useState(false);
  const isKeyboardOpen = isViewportShrunk;
  const [draftText, setDraftText] = useState(
    () => localStorage.getItem(STORAGE_KEYS.draftText) || '',
  );

  // Refs
  const phoneTtsEnabledRef = useRef(phoneTtsEnabled);
  const localDatasetEnabledRef = useRef(localDatasetEnabled);
  const activeVoiceRef = useRef(activeVoice);
  const volumeRef = useRef(volume);
  const isBtwRef = useRef(isBtwMode);
  const isRecordingRef = useRef(false);
  const activeStateRef = useRef<OrbState>(activeState);
  const isTtsSpeakingRef = useRef(isTtsSpeaking);
  const targetSelectionRef = useRef(targetSelection);
  const primaryTargetRef = useRef(primaryTarget);
  const slotsRef = useRef(slots);
  const draftTextRef = useRef(draftText);
  const lastSttSampleIdsRef = useRef<string[]>([]);
  const daemonTtsRequestIdsRef = useRef<Set<string>>(new Set());
  const audioLevelRef = useRef(0);
  const dragOffsetYRef = useRef(0);
  const isDraggingRef = useRef(false);
  const autoSendAfterStopRef = useRef(false);
  const wasSwipeGestureRef = useRef(false);
  const pointerStartYRef = useRef<number | null>(null);
  const daemonRef = useRef<DaemonClientApi | null>(null);
  const startRecordingRef = useRef<() => void>(() => {});
  const stopRecordingRef = useRef<() => void>(() => {});
  const toggleRecordingRef = useRef<() => void>(() => {});
  const audioPoolRef = useRef<Record<string, HTMLAudioElement>>({});

  useEffect(() => {
    phoneTtsEnabledRef.current = phoneTtsEnabled;
    localStorage.setItem(STORAGE_KEYS.phoneTts, String(phoneTtsEnabled));
  }, [phoneTtsEnabled]);

  useEffect(() => {
    localDatasetEnabledRef.current = localDatasetEnabled;
    localStorage.setItem(STORAGE_KEYS.localDatasetEnabled, String(localDatasetEnabled));
    localDataset.setCollectionEnabled(localDatasetEnabled);
  }, [localDatasetEnabled]);

  useEffect(() => {
    activeVoiceRef.current = activeVoice;
    localStorage.setItem(STORAGE_KEYS.activeVoice, activeVoice);
    localTts.setActiveVoiceName(activeVoice);
  }, [activeVoice]);

  useEffect(() => {
    volumeRef.current = volume;
    localStorage.setItem(STORAGE_KEYS.volume, String(volume));
  }, [volume]);

  useEffect(() => {
    isBtwRef.current = isBtwMode;
    localStorage.setItem(STORAGE_KEYS.isBtw, String(isBtwMode));
  }, [isBtwMode]);

  useEffect(() => {
    isRecordingRef.current = isRecording;
  }, [isRecording]);

  useEffect(() => {
    activeStateRef.current = activeState;
  }, [activeState]);

  useEffect(() => {
    isTtsSpeakingRef.current = isTtsSpeaking;
  }, [isTtsSpeaking]);

  useEffect(() => {
    targetSelectionRef.current = targetSelection;
    localStorage.setItem(STORAGE_KEYS.targetMode, JSON.stringify(targetSelection));
  }, [targetSelection]);

  useEffect(() => {
    primaryTargetRef.current = primaryTarget;
  }, [primaryTarget]);

  useEffect(() => {
    slotsRef.current = slots;
  }, [slots]);

  useEffect(() => {
    draftTextRef.current = draftText;
    localStorage.setItem(STORAGE_KEYS.draftText, draftText);
  }, [draftText]);

  const refreshAndroidVoices = useCallback(() => {
    setAndroidVoices(localTts.listVoices());
  }, []);

  const refreshDatasetStats = useCallback(() => {
    setDatasetStats(localDataset.getStats());
  }, []);

  // Sync native bridge availability, voices, dataset stats, and dataset change events.
  useEffect(() => {
    setSttAvailable(localStt.isAvailable() || localStt.isNativeBridgeAvailable());
    localDataset.setCollectionEnabled(localDatasetEnabledRef.current);
    refreshAndroidVoices();
    refreshDatasetStats();

    const unsubscribe = localDataset.onDatasetChanged(() => {
      refreshDatasetStats();
    });

    const handleVisibility = () => {
      if (document.visibilityState === 'visible') {
        setSttAvailable(localStt.isAvailable() || localStt.isNativeBridgeAvailable());
        refreshAndroidVoices();
        refreshDatasetStats();
      }
    };
    document.addEventListener('visibilitychange', handleVisibility);

    return () => {
      unsubscribe();
      document.removeEventListener('visibilitychange', handleVisibility);
    };
  }, [refreshAndroidVoices, refreshDatasetStats]);

  // Wire TTS lifecycle events -> daemon TTS_ACK (for daemon-issued requests) and orb state.
  useEffect(() => {
    localTts.setEventListener((requestId, status, message) => {
      if (daemonTtsRequestIdsRef.current.has(requestId)) {
        daemonRef.current?.sendTtsAck(requestId, status, message || undefined);
        if (status !== 'started') {
          daemonTtsRequestIdsRef.current.delete(requestId);
        }
      }

      if (status === 'started') {
        setIsTtsSpeaking(true);
        setActiveState('response');
      } else if (!localTts.isSpeaking()) {
        setIsTtsSpeaking(false);
        if (!isRecordingRef.current && activeStateRef.current === 'response') {
          setActiveState('idle');
        }
      }

      if (status === 'error' && message) {
        setLastAction(`TTS error: ${message}`);
      }
    });

    return () => {
      localTts.setEventListener(null);
    };
  }, []);

  // Pre-instantiated audio pool to prevent first-play latency / clipping.
  useEffect(() => {
    const sounds = [
      '/sounds/agentPop.mp3',
      '/sounds/delivered.mp3',
      '/sounds/discard.mp3',
      '/sounds/tts_start.wav',
    ];
    sounds.forEach((src) => {
      try {
        const audio = new Audio(src);
        audio.preload = 'auto';
        audioPoolRef.current[src] = audio;
      } catch {
        // Audio is best-effort only.
      }
    });
  }, []);

  const playSound = (src: string) => {
    try {
      const level = Math.max(0.1, Math.min(1.0, volumeRef.current / 100));
      const cached = audioPoolRef.current[src];
      if (cached) {
        cached.currentTime = 0;
        cached.volume = level;
        cached.play().catch(() => {});
      } else {
        const audio = new Audio(src);
        audio.volume = level;
        audio.play().catch(() => {});
      }
    } catch {
      // Ignore playback failures.
    }
  };

  // Android hardware back button: close overlays in priority order.
  useEffect(() => {
    (window as unknown as { handleHardwareBack?: () => string }).handleHardwareBack = () => {
      if (isTargetMenuOpen) {
        setIsTargetMenuOpen(false);
        return 'true';
      }
      if (isDrawerOpen) {
        setIsDrawerOpen(false);
        return 'true';
      }
      if (showSettings) {
        setShowSettings(false);
        return 'true';
      }
      return 'false';
    };

    return () => {
      delete (window as unknown as { handleHardwareBack?: () => string }).handleHardwareBack;
    };
  }, [isTargetMenuOpen, isDrawerOpen, showSettings]);

  // Track onscreen keyboard authoritatively via Android WindowInsetsCompat.Type.ime()
  // (so Back-button dismiss always restores UI), with visualViewport fallback on web.
  useEffect(() => {
    let nativeImeActive = false;
    let wasOpen = false;
    const applyImeState = (open: boolean) => {
      setIsViewportShrunk(open);
      if (wasOpen && !open) {
        const el = document.activeElement;
        if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
          el.blur();
        }
      }
      wasOpen = open;
    };

    (window as unknown as { onVoicyImeChanged?: (visible: boolean, heightPx?: number) => void }).onVoicyImeChanged = (
      visible: boolean,
    ) => {
      nativeImeActive = true;
      applyImeState(Boolean(visible));
    };

    const vv = window.visualViewport;
    let baseline = vv ? Math.max(window.innerHeight, vv.height) : window.innerHeight;
    const checkViewport = () => {
      if (nativeImeActive) return;
      const h = vv ? vv.height : window.innerHeight;
      if (h > baseline) baseline = h;
      applyImeState(baseline - h > 120);
    };

    vv?.addEventListener('resize', checkViewport);
    window.addEventListener('resize', checkViewport);
    return () => {
      delete (window as unknown as { onVoicyImeChanged?: (visible: boolean, heightPx?: number) => void }).onVoicyImeChanged;
      vv?.removeEventListener('resize', checkViewport);
      window.removeEventListener('resize', checkViewport);
    };
  }, []);

  // Headset button routing (auto-send immediately after headset recording stops).
  useEffect(() => {
    (window as unknown as { onHeadsetEvent?: (evt: 'down' | 'up' | 'toggle') => void }).onHeadsetEvent = (
      evt: 'down' | 'up' | 'toggle',
    ) => {
      if (!clientEnabled) return;
      if (evt === 'toggle') {
        if (isRecordingRef.current) {
          autoSendAfterStopRef.current = true;
        }
        toggleRecordingRef.current();
      } else if (headsetMode === 'ptt') {
        if (evt === 'down') {
          if (!isRecordingRef.current) startRecordingRef.current();
        } else if (evt === 'up') {
          if (isRecordingRef.current) {
            autoSendAfterStopRef.current = true;
            stopRecordingRef.current();
          }
        }
      } else if (evt === 'down') {
        if (isRecordingRef.current) {
          autoSendAfterStopRef.current = true;
        }
        toggleRecordingRef.current();
      }
    };

    return () => {
      delete (window as unknown as { onHeadsetEvent?: (evt: 'down' | 'up' | 'toggle') => void }).onHeadsetEvent;
    };
  }, [clientEnabled, headsetMode]);

  const daemon = useDaemonSocket({
    host: daemonHost,
    port: daemonPort,
    authToken,
    phoneTtsEnabled,
    onClientStatus: (enabled) => {
      setClientEnabled(enabled);
      if (!enabled) setLastAction('Client disabled by daemon');
    },
    onStatusUpdate: (target, _isBtw, targetName) => {
      setPrimaryTarget(target);
      if (target && targetName) {
        setPaneNames((prev) => ({ ...prev, [target]: targetName }));
      }
      void daemonRef.current?.fetchTargets();
    },
    onStateUpdate: (state) => {
      const mapped = normalizeOrbState(state);
      if (
        mapped &&
        !isRecordingRef.current &&
        !isTtsSpeakingRef.current &&
        activeStateRef.current !== 'transcribing'
      ) {
        setActiveState(mapped);
      }
    },
    onTargetsUpdate: (snapshot) => {
      setPrimaryTarget(snapshot.primary);
      setSlots(snapshot.slots);
      if (snapshot.pane_names) {
        setPaneNames(snapshot.pane_names);
      }
    },
    onTtsPrompt: (event: TtsPromptEvent) => {
      playSound('/sounds/tts_start.wav');
      if (!phoneTtsEnabledRef.current) return;
      const localId = `local_tts_${Date.now()}_${Math.random().toString(16).slice(2, 8)}`;
      const reqId = event.request_id || localId;
      if (event.request_id) {
        daemonTtsRequestIdsRef.current.add(event.request_id);
      }
      localTts.speakQueued({
        requestId: reqId,
        text: event.text,
        rawText: event.raw_text || event.text,
        voice: activeVoiceRef.current,
        volume: volumeRef.current,
        interrupt: event.interrupt === true,
        saveToDataset: localDatasetEnabledRef.current,
      });
    },
    onTtsCancel: (requestId) => {
      localTts.cancel(requestId);
    },
    onTtsClear: () => {
      localTts.clearQueue();
      setIsTtsSpeaking(false);
      if (!isRecordingRef.current && activeStateRef.current === 'response') {
        setActiveState('idle');
      }
    },
    onActionError: (message) => {
      setLastAction(`Error: ${message}`);
    },
    onStatusFull: (status) => {
      setDaemonStatusFull(status);
      setPrimaryTarget(status.target);
      setSlots(status.slots);
      if (status.pane_names) {
        setPaneNames(status.pane_names);
      }
    },
    onTmuxPanesLoaded: (panes) => {
      setTmuxPanes(panes);
    },
    onConnectionChange: (isConnected, notice) => {
      setConnected(isConnected);
      setLastAction(notice);
    },
  });

  daemonRef.current = daemon;

  const saveHostSettings = (host: string, port: string) => {
    setDaemonHost(host);
    setDaemonPort(port);
    localStorage.setItem(STORAGE_KEYS.host, host);
    localStorage.setItem(STORAGE_KEYS.port, port);
  };

  const saveAuthToken = (token: string) => {
    setAuthToken(token);
    localStorage.setItem(STORAGE_KEYS.authToken, token);
  };

  const resolveCurrentTargetLabel = (): string => {
    const sel = targetSelectionRef.current;
    if (sel.kind === 'dictate') return 'dictate';
    if (sel.kind === 'slot') return slotsRef.current[String(sel.slot)] || `slot:${sel.slot}`;
    return primaryTargetRef.current || '';
  };

  const deliverCurrentText = (textToSend: string) => {
    const clean = textToSend.trim();
    if (!clean) {
      setActiveState('idle');
      daemonRef.current?.sendClientState('IDLE');
      return;
    }

    const options = buildDeliveryOptions(targetSelectionRef.current);
    const requestId = `del_${Date.now()}`;
    const delivered = daemonRef.current?.deliverText({
      text: clean,
      isBtw: isBtwRef.current,
      isDictate: options.isDictate,
      slot: options.slot,
      pressEnter: true,
      requestId,
    });

    if (!delivered) {
      setLastAction('Daemon offline — draft kept');
      setActiveState('idle');
      return;
    }

    // Update local STT sample metadata if this delivery corresponds to a single captured utterance.
    if (lastSttSampleIdsRef.current.length === 1) {
      localDataset.updateSttSampleMetadata(
        lastSttSampleIdsRef.current[0],
        clean,
        resolveCurrentTargetLabel(),
      );
      refreshDatasetStats();
    }
    lastSttSampleIdsRef.current = [];

    setDraftText('');
    draftTextRef.current = '';
    setActiveState('idle');
    daemonRef.current?.sendClientState('IDLE');
    setLastAction(`Delivered: "${clean.slice(0, 24)}..."`);
    playSound('/sounds/delivered.mp3');
  };

  const startRecording = () => {
    if (activeStateRef.current === 'transcribing') return;
    if (!clientEnabled) {
      setLastAction('Client disabled by daemon');
      return;
    }

    playSound('/sounds/agentPop.mp3');
    setIsRecording(true);
    isRecordingRef.current = true;
    setActiveState('listening');
    setLastAction('');
    daemonRef.current?.sendClientState('LISTENING');

    const baseDraft = draftTextRef.current;
    let lastPartial = '';
    const joinDraft = (incoming: string) => {
      const trimmed = incoming.trim();
      if (!trimmed) return baseDraft;
      if (!baseDraft.trim()) return trimmed;
      return `${baseDraft}${/\s$/.test(baseDraft) ? '' : ' '}${trimmed}`;
    };

    localStt.start({
      onPartial: (partial) => {
        const trimmed = partial.trim();
        if (!trimmed) return;
        lastPartial = trimmed;
        const nextText = joinDraft(trimmed);
        setDraftText(nextText);
        draftTextRef.current = nextText;
      },
      onFinal: (text, sampleId, _hasAudio) => {
        const incoming = text.trim() || lastPartial;
        const nextText = joinDraft(incoming);

        if (incoming && sampleId) {
          lastSttSampleIdsRef.current = [...lastSttSampleIdsRef.current, sampleId];
        }

        setDraftText(nextText);
        draftTextRef.current = nextText;
        setIsRecording(false);
        isRecordingRef.current = false;

        if (autoSendAfterStopRef.current) {
          autoSendAfterStopRef.current = false;
          if (nextText.trim()) {
            deliverCurrentText(nextText);
          } else {
            setActiveState('idle');
            daemonRef.current?.sendClientState('IDLE');
            setLastAction('');
          }
        } else {
          setActiveState('idle');
          daemonRef.current?.sendClientState('IDLE');
          setLastAction('');
        }
      },
      onError: (err) => {
        setIsRecording(false);
        isRecordingRef.current = false;

        if (lastPartial) {
          const nextText = joinDraft(lastPartial);
          setDraftText(nextText);
          draftTextRef.current = nextText;
          if (autoSendAfterStopRef.current) {
            autoSendAfterStopRef.current = false;
            deliverCurrentText(nextText);
            return;
          }
          setActiveState('idle');
          daemonRef.current?.sendClientState('IDLE');
          setLastAction('');
          return;
        }

        autoSendAfterStopRef.current = false;
        setActiveState('idle');
        daemonRef.current?.sendClientState('IDLE');
        setLastAction(`STT notice: ${err}`);
      },
      onStateChange: (listening) => {
        if (!listening) {
          isRecordingRef.current = false;
          setIsRecording(false);
        }
      },
      onAudioLevel: (level) => {
        audioLevelRef.current = level;
      },
    });
  };

  const stopRecording = () => {
    setIsRecording(false);
    isRecordingRef.current = false;
    setDragY(0);
    dragOffsetYRef.current = 0;
    setActiveState('transcribing');
    setLastAction('');
    daemonRef.current?.sendClientState('TRANSMITTING');
    localStt.stop();
  };

  const discardRecording = () => {
    autoSendAfterStopRef.current = false;
    setIsDiscarding(true);
    playSound('/sounds/discard.mp3');
    localStt.abort();
    daemonRef.current?.sendClientState('IDLE');
    dragOffsetYRef.current = 0;
    setDragY(0);

    setTimeout(() => {
      setIsRecording(false);
      isRecordingRef.current = false;
      setIsDiscarding(false);
      setActiveState('idle');
      setLastAction('');
    }, 280);
  };

  const toggleRecording = () => {
    if (isRecordingRef.current) {
      stopRecording();
    } else {
      if (activeStateRef.current === 'transcribing') return;
      startRecording();
    }
  };

  startRecordingRef.current = startRecording;
  stopRecordingRef.current = stopRecording;
  toggleRecordingRef.current = toggleRecording;

  // Unified pointer gestures: swipe up sends, swipe down discards.
  const handlePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (
      !clientEnabled ||
      isDiscarding ||
      isSendingAnim ||
      activeStateRef.current === 'transcribing'
    ) {
      return;
    }
    pointerStartYRef.current = e.clientY;
    wasSwipeGestureRef.current = false;
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // Pointer capture is best-effort.
    }
  };

  const handlePointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    if (pointerStartYRef.current === null) return;

    const deltaY = e.clientY - pointerStartYRef.current;
    if (Math.abs(deltaY) > TAP_SLOP_PX) wasSwipeGestureRef.current = true;

    let clamped = deltaY;
    if (deltaY > 0 && !isRecordingRef.current) clamped = 0;
    if (deltaY < 0 && !(isRecordingRef.current || Boolean(draftTextRef.current.trim()))) {
      clamped = 0;
    }

    if (Math.abs(clamped) > 2) isDraggingRef.current = true;
    clamped = Math.max(-MAX_DRAG_PX, Math.min(MAX_DRAG_PX, clamped));
    dragOffsetYRef.current = clamped;
    setDragY(clamped);
  };

  const releasePointer = (e: React.PointerEvent<HTMLDivElement>) => {
    try {
      e.currentTarget.releasePointerCapture(e.pointerId);
    } catch {
      // Already released.
    }
  };

  const handlePointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    pointerStartYRef.current = null;
    isDraggingRef.current = false;
    releasePointer(e);

    const deltaY = dragOffsetYRef.current;
    if (deltaY >= DISCARD_TRIGGER_PX && isRecordingRef.current) {
      discardRecording();
      return;
    }

    if (deltaY <= -SEND_TRIGGER_PX) {
      if (isRecordingRef.current) {
        autoSendAfterStopRef.current = true;
        dragOffsetYRef.current = 0;
        setDragY(0);
        stopRecording();
        return;
      }
      if (draftTextRef.current.trim()) {
        setIsSendingAnim(true);
        dragOffsetYRef.current = 0;
        setDragY(0);
        deliverCurrentText(draftTextRef.current);
        setTimeout(() => setIsSendingAnim(false), 240);
        return;
      }
    }

    dragOffsetYRef.current = 0;
    setDragY(0);
  };

  const handlePointerCancel = (e: React.PointerEvent<HTMLDivElement>) => {
    pointerStartYRef.current = null;
    isDraggingRef.current = false;
    dragOffsetYRef.current = 0;
    setDragY(0);
    releasePointer(e);
  };

  const handleRecordClick = () => {
    if (wasSwipeGestureRef.current) {
      wasSwipeGestureRef.current = false;
      return;
    }
    if (!clientEnabled || isDiscarding) return;
    toggleRecording();
  };

  const handleStopTts = () => {
    localTts.clearQueue();
    setIsTtsSpeaking(false);
    setActiveState('idle');
    setLastAction('');
    void daemonRef.current?.stopDaemonTts();
  };

  const handleQueueFree = () => {
    localTts.clearQueue();
    setIsTtsSpeaking(false);
    setActiveState('idle');
    setLastAction('');
    void daemonRef.current?.queueFreeDaemonTts();
  };

  const handleResend = () => {
    const options = buildDeliveryOptions(targetSelectionRef.current);
    const sent =
      daemonRef.current?.resend({
        isDictate: options.isDictate,
        slot: options.slot,
      }) ?? false;
    if (!sent) setLastAction('Resend unavailable');
  };

  const sendRemoteKey = (key: string, _label: string) => {
    if (!clientEnabled) return;
    const options = buildDeliveryOptions(targetSelectionRef.current);
    const sent =
      daemonRef.current?.sendKey({
        key,
        isDictate: options.isDictate,
        slot: options.slot,
      }) ?? false;
    if (!sent) setLastAction('Daemon offline');
  };

  const handleSpeakDesktop = (text: string) => {
    const target = daemonRef.current;
    if (!connected || !target) {
      localTts.speakQueued({
        requestId: `local_speak_${Date.now()}_${Math.random().toString(16).slice(2, 8)}`,
        text,
        rawText: text,
        voice: activeVoiceRef.current,
        volume: volumeRef.current,
        interrupt: false,
        saveToDataset: localDatasetEnabledRef.current,
      });
      return;
    }
    void target.speakDesktop(text, undefined, volumeRef.current).then((result) => {
      if (!result.success) setLastAction(`Speak failed: ${result.message}`);
    });
  };

  const handleToggleBtw = () => {
    const next = !isBtwRef.current;
    isBtwRef.current = next;
    setIsBtwMode(next);
  };

  const handleToggleDictate = () => {
    const next: DeliveryTargetSelection =
      targetSelectionRef.current.kind === 'dictate' ? { kind: 'primary' } : { kind: 'dictate' };
    targetSelectionRef.current = next;
    setTargetSelection(next);
  };

  const handleSelectVoice = (voice: string) => {
    setActiveVoice(voice);
  };

  const testVoicePlayback = () => {
    const voiceLabel = activeVoice || 'system default';
    localTts.speakQueued({
      requestId: `test_${Date.now()}`,
      text: `Voicy Android speech engine active with ${voiceLabel} voice.`,
      rawText: `Voicy Android speech engine active with ${voiceLabel} voice.`,
      voice: activeVoice,
      volume,
      interrupt: true,
      saveToDataset: false,
    });
  };

  const handleToggleLocalDataset = (enabled: boolean) => {
    setLocalDatasetEnabled(enabled);
    localDataset.setCollectionEnabled(enabled);
    refreshDatasetStats();
  };

  const handleDumpDataset = async () => {
    const target = daemonRef.current;
    if (!target || isDumpingDataset) return;
    setIsDumpingDataset(true);
    setDumpProgress(null);
    setLastDumpSummary(null);
    setLastAction('Dumping local dataset...');
    try {
      const summary = await target.dumpDataset((progress) => {
        setDumpProgress(progress);
      });
      setLastDumpSummary(summary);
      refreshDatasetStats();
      setLastAction(
        `Dump done: ${summary.committed} committed, ${summary.alreadyExisted} existed, ${summary.failed} failed`,
      );
    } finally {
      setIsDumpingDataset(false);
    }
  };

  const handleRefreshStatus = () => {
    const target = daemonRef.current;
    if (!target) return;
    void target.fetchStatusFull();
    void target.fetchTargets();
  };

  const handleTargetToggle = () => {
    const next = !isTargetMenuOpen;
    setIsTargetMenuOpen(next);
    if (next) {
      void daemonRef.current?.fetchTargets();
    }
  };

  const handleSelectDeliveryMode = (mode: DeliveryTargetSelection) => {
    targetSelectionRef.current = mode;
    setTargetSelection(mode);
    setLastAction(
      mode.kind === 'dictate'
        ? 'Dictate'
        : mode.kind === 'slot'
          ? `Slot ${mode.slot}`
          : 'Primary',
    );
  };

  const isSendPopupArmed = dragY <= -65 || isSendingAnim;
  const isDiscardPopupArmed = dragY >= 65 || isDiscarding;
  const showSendPopup = dragY < -SWIPE_ACTIVATE_PX || isSendingAnim;
  const showDiscardPopup = dragY > SWIPE_ACTIVATE_PX || isDiscarding;
  const ttsEngineLabel = localTts.getEngineInfo().label;
  const displayedAction = lastAction;
  const actionIsDelivered =
    displayedAction.startsWith('Delivered') || displayedAction.startsWith('Resent');
  const actionIsError =
    displayedAction.startsWith('Error') ||
    displayedAction.includes('failed') ||
    displayedAction.includes('offline');
  const actionIsLoading =
    displayedAction.startsWith('Dumping') || displayedAction.startsWith('Finishing');
  const actionDotClass = actionIsDelivered
    ? 'bg-emerald-400 shadow-[0_0_6px_rgba(16,185,129,0.7)]'
    : actionIsError
      ? 'bg-red-500'
      : actionIsLoading
        ? 'bg-amber-400 animate-pulse'
        : 'bg-zinc-400';
  const actionTextClass = actionIsDelivered
    ? 'text-emerald-300'
    : actionIsError
      ? 'text-red-400'
      : actionIsLoading
        ? 'text-amber-300'
        : 'text-zinc-300';

  return (
    <div className="relative flex flex-col h-[100dvh] w-screen bg-black text-white select-none overflow-hidden justify-between pt-[max(env(safe-area-inset-top,0px),12px)] pb-[max(env(safe-area-inset-bottom,0px),12px)]">
      {/* Top Header */}
      <header className="relative pt-2.5 pb-2.5 px-4 border-b border-white/[0.06] bg-black/95 backdrop-blur-md z-30 shrink-0">
        <div className="flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-2.5">
            {!showSettings && (
              <div
                className={`w-2.5 h-2.5 shrink-0 rounded-full transition-colors ${
                  connected
                    ? 'bg-emerald-500 shadow-[0_0_8px_rgba(16,185,129,0.7)]'
                    : 'bg-red-500 shadow-[0_0_8px_rgba(239,68,68,0.7)]'
                }`}
              />
            )}

            {showSettings ? (
              <>
                <button
                  onClick={() => {
                    setShowSettings(false);
                    setIsTargetMenuOpen(false);
                    setIsDrawerOpen(false);
                  }}
                  className="flex min-w-[40px] min-h-[40px] shrink-0 items-center justify-center rounded-2xl border border-white/[0.08] bg-zinc-950 voicy-control text-zinc-300 hover:border-red-500/40 hover:text-red-400 active:scale-95 transition"
                  aria-label="Back to main screen"
                >
                  <ArrowLeft size={18} />
                </button>
                <span className="truncate text-sm font-semibold tracking-wide text-white">
                  Settings
                </span>
              </>
            ) : (
              <span className="shrink-0 font-black tracking-wider text-xs uppercase text-red-500">
                VOICY
              </span>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-2">
            <TargetDropdown
              isOpen={isTargetMenuOpen}
              onToggleOpen={handleTargetToggle}
              onClose={() => setIsTargetMenuOpen(false)}
              selection={targetSelection}
              onSelectDeliveryMode={handleSelectDeliveryMode}
              primaryTarget={primaryTarget}
              slots={slots}
              paneNames={paneNames}
              onRain={() => daemonRef.current?.sendKey({ key: 'rain' })}
            />

            {!showSettings && (
              <button
                onClick={() => {
                  setShowSettings(true);
                  setIsTargetMenuOpen(false);
                  setIsDrawerOpen(false);
                  refreshAndroidVoices();
                  refreshDatasetStats();
                }}
                className="flex min-w-[40px] min-h-[40px] items-center justify-center rounded-2xl border border-white/[0.08] bg-zinc-950 voicy-control text-zinc-300 hover:border-red-500/40 hover:text-red-400 active:scale-95 transition"
                aria-label="Settings"
              >
                <Settings size={18} />
              </button>
            )}
          </div>
        </div>

      </header>

      {!showSettings ? (
        <>
          <main className="relative z-10 flex-1 min-h-0 flex flex-col">
            <TranscriptComposer
              text={draftText}
              onChange={(value) => {
                setDraftText(value);
                draftTextRef.current = value;
              }}
              onClear={() => {
                setDraftText('');
                draftTextRef.current = '';
                lastSttSampleIdsRef.current = [];
              }}
              isRecording={isRecording}
            />

            {/* Record button zone (hidden when onscreen keyboard is active) */}
            {!isKeyboardOpen && (
            <div className="shrink-0 flex flex-col items-center justify-end pt-2 pb-4 relative">
              {/* Send paper rocket popup floating directly above button */}
              <div
                className={`pointer-events-none absolute -top-16 z-20 flex flex-col items-center gap-1 transition-all duration-200 ${
                  showSendPopup
                    ? 'opacity-100 scale-100 translate-y-0'
                    : 'opacity-0 scale-75 translate-y-2'
                }`}
              >
                <div
                  className={`p-3 rounded-full transition-all ${
                    showSendPopup
                      ? isSendPopupArmed
                        ? 'border-2 border-dotted border-red-400 text-red-400 shadow-[0_0_20px_rgba(239,68,68,0.45)] animate-bounce'
                        : 'border-2 border-dotted border-red-400/60 text-zinc-300'
                      : 'text-zinc-400'
                  }`}
                >
                  <Send size={22} />
                </div>
              </div>

              <div
                onPointerDown={handlePointerDown}
                onPointerMove={handlePointerMove}
                onPointerUp={handlePointerUp}
                onPointerCancel={handlePointerCancel}
                onClick={handleRecordClick}
                className="relative flex touch-none items-center justify-center"
              >
                {isRecording && !isDiscarding ? (
                  <div className="pointer-events-none absolute h-44 w-44 rounded-full bg-red-600/20 animate-ping" />
                ) : isTtsSpeaking || activeState === 'response' ? (
                  <div className="pointer-events-none absolute h-48 w-48 rounded-full border border-red-500/40 animate-pulse" />
                ) : null}

                <button
                  type="button"
                  aria-disabled={!clientEnabled || isDiscarding}
                  style={{
                    transform: isDiscarding
                      ? 'translateY(120px) scale(0.15)'
                      : isSendingAnim
                        ? 'translateY(-95px) scale(0.75)'
                        : dragY !== 0
                          ? `translateY(${dragY}px) scale(${Math.max(0.72, 1 - Math.abs(dragY) / 220)})`
                          : undefined,
                    opacity: isDiscarding ? 0 : isSendingAnim ? 0.2 : 1,
                    transition:
                      isDiscarding || isSendingAnim
                        ? 'transform 240ms cubic-bezier(0.4, 0, 0.2, 1), opacity 220ms ease-out'
                        : dragY !== 0
                          ? 'none'
                          : 'transform 150ms ease-out',
                  }}
                  className={`relative z-10 flex h-40 w-40 cursor-pointer items-center justify-center overflow-hidden rounded-full border shadow-2xl active:scale-95 ${
                    !clientEnabled
                      ? 'bg-black border-zinc-800/30 opacity-50 cursor-not-allowed'
                      : isRecording
                        ? 'voicy-orb-rim bg-black border-red-500/40 shadow-[0_0_35px_rgba(239,68,68,0.55)] ring-4 ring-red-950/60'
                        : 'voicy-orb-rim bg-black border-zinc-800/40 hover:border-red-900/40'
                  }`}
                  aria-label="Record voice"
                >
                  <VectorOrb
                    state={activeState}
                    audioLevelRef={audioLevelRef}
                    dragOffsetYRef={dragOffsetYRef}
                    isDraggingRef={isDraggingRef}
                    scaleMode="button"
                    className="pointer-events-none"
                  />
                </button>
              </div>

              {/* Action status bubble below the orb */}
              <div className="mt-4 flex h-7 w-full items-center justify-center px-4">
                {displayedAction && (
                  <div
                    key={actionIsDelivered ? displayedAction : undefined}
                    className={`inline-flex min-h-[26px] max-w-full items-center gap-2 rounded-full border border-white/[0.08] bg-zinc-950/95 px-3 py-0.5 font-mono text-[11px] tabular-nums shadow-lg ${actionTextClass} ${
                      actionIsDelivered ? 'animate-peak-confirm' : ''
                    }`}
                  >
                    <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${actionDotClass}`} />
                    <span className="min-w-0 truncate">{displayedAction}</span>
                  </div>
                )}
              </div>

              {/* Trash can drop popup floating directly below button */}
              <div
                className={`pointer-events-none absolute bottom-0 z-20 flex flex-col items-center gap-1 transition-all duration-200 ${
                  showDiscardPopup
                    ? 'opacity-100 scale-100 translate-y-0'
                    : 'opacity-0 scale-75 -translate-y-2'
                }`}
              >
                <div
                  className={`p-3 rounded-full transition-all ${
                    showDiscardPopup
                      ? isDiscardPopupArmed
                        ? 'border-2 border-dotted border-red-400 text-red-400 shadow-[0_0_20px_rgba(239,68,68,0.45)] animate-bounce'
                        : 'border-2 border-dotted border-red-400/60 text-zinc-300'
                      : 'text-zinc-400'
                  }`}
                >
                  <Trash2 size={22} />
                </div>
              </div>
            </div>
            )}
          </main>

          {(!isKeyboardOpen || isDrawerOpen) && (
          <ActionDrawer
            isOpen={isDrawerOpen}
            onOpen={() => setIsDrawerOpen(true)}
            onClose={() => setIsDrawerOpen(false)}
            lastAction={displayedAction}
            connected={connected}
            clientEnabled={clientEnabled}
            isTtsSpeaking={isTtsSpeaking}
            activeState={activeState}
            isBtwMode={isBtwMode}
            onToggleBtw={handleToggleBtw}
            isDictateMode={targetSelection.kind === 'dictate'}
            onToggleDictate={handleToggleDictate}
            onStopTts={handleStopTts}
            onQueueFree={handleQueueFree}
            onResend={handleResend}
            onSendKey={sendRemoteKey}
            onSpeakDesktop={handleSpeakDesktop}
            daemonStatus={daemonStatusFull}
            onRefreshStatus={handleRefreshStatus}
            onOpenSettings={() => {
              setIsDrawerOpen(false);
              setShowSettings(true);
              refreshAndroidVoices();
              refreshDatasetStats();
            }}
          />
          )}
        </>
      ) : (
        /* Settings screen with safe areas */
        <div className="relative z-10 flex-1 flex flex-col justify-between px-4 py-5 space-y-6 overflow-y-auto">
          <div className="space-y-5">
            {/* Daemon Host Settings (Topmost) */}
            <div className="space-y-3">
              <div className="flex items-center justify-between pb-2 border-b border-white/[0.06]">
                <h2 className="text-xs font-semibold tracking-wider text-zinc-400 uppercase flex items-center gap-2">
                  <Server size={15} /> Daemon
                </h2>
              </div>

              <div className="voicy-surface rounded-2xl p-4 space-y-3">
                <div className="grid grid-cols-3 gap-3">
                  <div className="col-span-2">
                    <label className="text-xs font-medium text-zinc-400">
                      Daemon Host
                    </label>
                    <input
                      type="text"
                      value={daemonHost}
                      onChange={(e) => saveHostSettings(e.target.value, daemonPort)}
                      className="w-full mt-1.5 min-h-[44px] px-3 bg-black border border-white/[0.08] rounded-xl text-xs font-mono text-zinc-100 placeholder:text-zinc-500 focus:outline-none focus:border-red-500"
                      placeholder="192.168.1.50"
                    />
                  </div>

                  <div>
                    <label className="text-xs font-medium text-zinc-400">
                      Port
                    </label>
                    <input
                      type="text"
                      value={daemonPort}
                      onChange={(e) => saveHostSettings(daemonHost, e.target.value)}
                      className="w-full mt-1.5 min-h-[44px] px-3 bg-black border border-white/[0.08] rounded-xl text-xs font-mono text-zinc-100 placeholder:text-zinc-500 focus:outline-none focus:border-red-500"
                      placeholder="9099"
                    />
                  </div>
                </div>

                <div>
                  <label className="text-xs font-medium text-zinc-400">
                    Auth Token (optional)
                  </label>
                  <input
                    type="password"
                    value={authToken}
                    onChange={(e) => saveAuthToken(e.target.value)}
                    className="w-full mt-1.5 min-h-[44px] px-3 bg-black border border-white/[0.08] rounded-xl text-xs font-mono text-zinc-100 placeholder:text-zinc-500 focus:outline-none focus:border-red-500"
                    placeholder="Leave empty if disabled on daemon"
                  />
                </div>
              </div>
            </div>

            {/* Audio & Headset */}
            <div className="space-y-3">
              <h2 className="text-xs font-semibold tracking-wider text-zinc-400 uppercase flex items-center gap-2">
                <SlidersHorizontal size={15} /> Audio &amp; Headset
              </h2>
              <div className="voicy-surface rounded-2xl p-4 space-y-3">
                <div className="flex items-center justify-between gap-3">
                  <span className="text-xs font-medium text-zinc-200">Phone TTS</span>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={phoneTtsEnabled}
                    onClick={() => {
                      const nextVal = !phoneTtsEnabled;
                      setPhoneTtsEnabled(nextVal);
                      localStorage.setItem(STORAGE_KEYS.phoneTts, String(nextVal));
                      daemonRef.current?.setTtsRouting(nextVal);
                    }}
                    className={`relative inline-flex h-7 w-12 shrink-0 items-center rounded-full border transition-colors ${
                      phoneTtsEnabled
                        ? 'border-red-500/60 bg-red-600'
                        : 'border-white/[0.12] bg-zinc-800'
                    }`}
                  >
                    <span
                      className={`inline-block h-5 w-5 transform rounded-full bg-white shadow transition-transform ${
                        phoneTtsEnabled ? 'translate-x-6' : 'translate-x-1'
                      }`}
                    />
                  </button>
                </div>

                <div className="flex items-center justify-between gap-3 pt-3 border-t border-white/[0.06]">
                  <span className="text-xs font-medium text-zinc-200">
                    Headset ({headsetMode === 'toggle' ? 'Toggle' : 'Hold'})
                  </span>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={headsetMode === 'ptt'}
                    onClick={() => {
                      const nextMode = headsetMode === 'toggle' ? 'ptt' : 'toggle';
                      setHeadsetMode(nextMode);
                      localStorage.setItem(STORAGE_KEYS.headsetMode, nextMode);
                    }}
                    className={`relative inline-flex h-7 w-12 shrink-0 items-center rounded-full border transition-colors ${
                      headsetMode === 'ptt'
                        ? 'border-red-500/60 bg-red-600'
                        : 'border-white/[0.12] bg-zinc-800'
                    }`}
                  >
                    <span
                      className={`inline-block h-5 w-5 transform rounded-full bg-white shadow transition-transform ${
                        headsetMode === 'ptt' ? 'translate-x-6' : 'translate-x-1'
                      }`}
                    />
                  </button>
                </div>
              </div>
            </div>

            {/* Volume */}
            <div className="space-y-3">
              <h3 className="text-xs font-semibold tracking-wider text-zinc-400 uppercase flex items-center gap-2">
                <Volume2 size={15} /> Volume
              </h3>
              <div className="voicy-surface rounded-2xl p-4 space-y-3">
                <div className="flex items-center justify-between gap-3">
                  <input
                    type="range"
                    min="0"
                    max="100"
                    value={volume}
                    onChange={(e) => setVolume(Number(e.target.value))}
                    aria-label="Volume"
                    className="w-full accent-red-600 cursor-pointer"
                  />
                  <span className="w-11 shrink-0 text-right text-xs font-mono tabular-nums text-zinc-300">
                    {volume}%
                  </span>
                </div>
              </div>
            </div>

            {/* Daemon telemetry, local dataset, Android TTS voices */}
            <div className="pb-6">
              <DaemonSettingsSection
                connected={connected}
                statusFull={daemonStatusFull}
                voices={androidVoices}
                activeVoice={activeVoice}
                onSelectVoice={handleSelectVoice}
                onRefreshVoices={refreshAndroidVoices}
                onTestVoice={testVoicePlayback}
                onRefreshStatus={handleRefreshStatus}
                sttAvailable={sttAvailable}
                ttsEngineLabel={ttsEngineLabel}
                localDatasetEnabled={localDatasetEnabled}
                onToggleLocalDataset={handleToggleLocalDataset}
                datasetStats={datasetStats}
                onRefreshDatasetStats={refreshDatasetStats}
                onDumpDataset={() => {
                  void handleDumpDataset();
                }}
                isDumping={isDumpingDataset}
                dumpProgress={dumpProgress}
                lastDumpSummary={lastDumpSummary}
              />
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
