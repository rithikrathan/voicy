import React, { useEffect, useRef, useState } from 'react';
import {
  ArrowLeft,
  Cpu,
  Send,
  Server,
  Settings,
  SlidersHorizontal,
  Trash2,
  Volume2,
} from 'lucide-react';
import { FAVORITE_VOICES, STORAGE_KEYS } from './types/voicy';
import type {
  DaemonStatusFull,
  DeliveryTargetSelection,
  ModelsSnapshot,
  OrbState,
  TmuxPaneInfo,
  VoiceCatalogEntry,
} from './types/voicy';
import { useDaemonSocket } from './services/DaemonClient';
import type { DaemonClientApi } from './services/DaemonClient';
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

export default function App() {
  // Connection and settings
  const [daemonHost, setDaemonHost] = useState(
    () => localStorage.getItem(STORAGE_KEYS.host) || '192.168.1.100',
  );
  const [daemonPort, setDaemonPort] = useState(
    () => localStorage.getItem(STORAGE_KEYS.port) || '9099',
  );
  const [showSettings, setShowSettings] = useState(false);
  const [connected, setConnected] = useState(false);
  const [isModelLoaded, setIsModelLoaded] = useState(() => localStt.isModelReady());
  const [isModelLoading, setIsModelLoading] = useState(() => localStt.isModelLoading());
  const [modelProgressPercent, setModelProgressPercent] = useState(0);
  const [, setModelProgressStatus] = useState('');

  // Client / delivery state
  const [clientEnabled, setClientEnabled] = useState(true);
  const [isBtwMode, setIsBtwMode] = useState(
    () => localStorage.getItem(STORAGE_KEYS.isBtw) === 'true',
  );
  const [targetSelection, setTargetSelection] =
    useState<DeliveryTargetSelection>(readStoredTargetSelection);
  const [primaryTarget, setPrimaryTarget] = useState<string | null>(null);
  const [slots, setSlots] = useState<Record<string, string>>({});

  // UI / orb state
  const [activeState, setActiveState] = useState<OrbState>('idle');
  const [lastAction, setLastAction] = useState('');
  const [activeVoice, setActiveVoice] = useState(
    () => localStorage.getItem(STORAGE_KEYS.activeVoice) || 'Alba',
  );
  const [useAndroidTts, setUseAndroidTts] = useState(() => localStorage.getItem('voicy_use_android_tts') === 'true');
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
  const [sttAvailable, setSttAvailable] = useState(true);
  const [isTtsSpeaking, setIsTtsSpeaking] = useState(false);

  // Daemon telemetry / catalog
  const [daemonStatusFull, setDaemonStatusFull] = useState<DaemonStatusFull | null>(null);
  const [modelsSnapshot, setModelsSnapshot] = useState<ModelsSnapshot | null>(null);
  const [voicesCatalog, setVoicesCatalog] = useState<VoiceCatalogEntry[]>(() =>
    FAVORITE_VOICES.map((name) => ({ name, description: 'Bundled default voice' })),
  );
  const [, setTmuxPanes] = useState<TmuxPaneInfo[]>([]);
  const [isSwitchingModel, setIsSwitchingModel] = useState(false);

  // Recording / gesture state
  const [isRecording, setIsRecording] = useState(false);
  const [dragY, setDragY] = useState(0);
  const [isSendingAnim, setIsSendingAnim] = useState(false);
  const [isDiscarding, setIsDiscarding] = useState(false);
  const [isDrawerOpen, setIsDrawerOpen] = useState(false);
  const [isTargetMenuOpen, setIsTargetMenuOpen] = useState(false);
  const [draftText, setDraftText] = useState(
    () => localStorage.getItem(STORAGE_KEYS.draftText) || '',
  );

  // Refs
  const phoneTtsEnabledRef = useRef(phoneTtsEnabled);
  const activeVoiceRef = useRef(activeVoice);
  const volumeRef = useRef(volume);
  const isBtwRef = useRef(isBtwMode);
  const isRecordingRef = useRef(false);
  const activeStateRef = useRef<OrbState>(activeState);
  const isTtsSpeakingRef = useRef(isTtsSpeaking);
  const targetSelectionRef = useRef(targetSelection);
  const draftTextRef = useRef(draftText);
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
    draftTextRef.current = draftText;
    localStorage.setItem(STORAGE_KEYS.draftText, draftText);
  }, [draftText]);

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

  // Auto-load the on-device Whisper model on launch and on resume.
  useEffect(() => {
    localStt.onModelStatusChange((loaded) => {
      setIsModelLoaded(loaded);
      setIsModelLoading(localStt.isModelLoading());
    });
    localStt.onModelProgress((percent, status) => {
      setModelProgressPercent(percent);
      setModelProgressStatus(status);
    });

    if (!localStt.isModelReady() && !localStt.isModelLoading()) {
      setIsModelLoading(true);
      localStt.triggerLoadModel();
    }

    const handleVisibilityChange = () => {
      if (document.visibilityState === 'visible') {
        if (!localStt.isModelReady() && !localStt.isModelLoading()) {
          setIsModelLoading(true);
          localStt.triggerLoadModel();
        }
      }
    };

    document.addEventListener('visibilitychange', handleVisibilityChange);
    window.addEventListener('focus', handleVisibilityChange);

    return () => {
      document.removeEventListener('visibilitychange', handleVisibilityChange);
      window.removeEventListener('focus', handleVisibilityChange);
    };
  }, []);

  useEffect(() => {
    setSttAvailable(localStt.isNativeBridgeAvailable());
  }, []);

  // Android hardware back button: close overlays in priority order.
  useEffect(() => {
    (window as any).handleHardwareBack = () => {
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
      delete (window as any).handleHardwareBack;
    };
  }, [isTargetMenuOpen, isDrawerOpen, showSettings]);

  // Headset button routing.
  useEffect(() => {
    (window as any).onHeadsetEvent = (evt: 'down' | 'up' | 'toggle') => {
      if (!clientEnabled) return;
      if (evt === 'toggle') {
        toggleRecordingRef.current();
      } else if (headsetMode === 'ptt') {
        if (evt === 'down') {
          if (!isRecordingRef.current) startRecordingRef.current();
        } else if (evt === 'up') {
          if (isRecordingRef.current) stopRecordingRef.current();
        }
      } else if (evt === 'down') {
        toggleRecordingRef.current();
      }
    };

    return () => {
      delete (window as any).onHeadsetEvent;
    };
  }, [clientEnabled, headsetMode]);

  const daemon = useDaemonSocket({
    host: daemonHost,
    port: daemonPort,
    phoneTtsEnabled,
    onClientStatus: (enabled) => {
      setClientEnabled(enabled);
      if (!enabled) setLastAction('Client disabled by daemon');
    },
    onStatusUpdate: (target) => {
      setPrimaryTarget(target);
      // TARGETS_UPDATE only follows ws target actions / connect, so refresh.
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
    },
    onTtsPrompt: (text) => {
      playSound('/sounds/tts_start.wav');
      if (!phoneTtsEnabledRef.current) return;
      setActiveState('response');
      setIsTtsSpeaking(true);
      setLastAction(`Phone TTS: "${text.slice(0, 20)}..."`);
      localTts
        .speak(text, { voice: activeVoiceRef.current, volume: volumeRef.current })
        .finally(() => {
          setIsTtsSpeaking(false);
          setActiveState('idle');
        });
    },
    onActionError: (message) => {
      setLastAction(`Error: ${message}`);
    },
    onStatusFull: (status) => {
      setDaemonStatusFull(status);
      setPrimaryTarget(status.target);
      setSlots(status.slots);
    },
    onVoicesLoaded: (voices) => {
      if (voices.length > 0) setVoicesCatalog(voices);
    },
    onModelsLoaded: (models) => {
      setModelsSnapshot(models);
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

  const handleTriggerLoadModel = () => {
    setIsModelLoading(true);
    localStt.triggerLoadModel();
  };

  const deliverCurrentText = (textToSend: string) => {
    const clean = textToSend.trim();
    if (!clean) {
      setActiveState('idle');
      daemonRef.current?.sendClientState('IDLE');
      return;
    }

    const options = buildDeliveryOptions(targetSelectionRef.current);
    const delivered = daemonRef.current?.deliverText({
      text: clean,
      isBtw: isBtwRef.current,
      isDictate: options.isDictate,
      slot: options.slot,
      pressEnter: true,
    });

    if (!delivered) {
      setLastAction('Daemon offline — draft kept');
      setActiveState('idle');
      return;
    }

    setDraftText('');
    draftTextRef.current = '';
    setActiveState('idle');
    daemonRef.current?.sendClientState('IDLE');
    setLastAction(`Delivered: "${clean.slice(0, 24)}..."`);
    playSound('/sounds/delivered.mp3');
  };

  const startRecording = () => {
    if (activeStateRef.current === 'transcribing') return;
    if (!isModelLoaded && !localStt.isModelReady()) {
      setLastAction('Model is loading...');
      return;
    }
    if (!clientEnabled) {
      setLastAction('Client disabled by daemon');
      return;
    }

    playSound('/sounds/agentPop.mp3');
    setIsRecording(true);
    isRecordingRef.current = true;
    setActiveState('listening');
    setLastAction('Listening (on-device)');
    daemonRef.current?.sendClientState('LISTENING');

    void localStt.start({
      onPartial: () => {},
      onFinal: (text) => {
        const incoming = text.trim();
        const base = draftTextRef.current;
        const nextText = !incoming
          ? base
          : !base.trim()
            ? incoming
            : `${base}${/\s$/.test(base) ? '' : ' '}${incoming}`;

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
            setLastAction('Nothing captured');
          }
        } else {
          setActiveState('idle');
          daemonRef.current?.sendClientState('IDLE');
          setLastAction(
            incoming ? 'Transcript added — edit or swipe up to send' : 'No speech detected',
          );
        }
      },
      onError: (err) => {
        autoSendAfterStopRef.current = false;
        setIsRecording(false);
        isRecordingRef.current = false;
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
    setLastAction('Transcribing...');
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
      setLastAction('Discarded');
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

  // Keep effect-driven headset handlers pointing at the latest closures.
  startRecordingRef.current = startRecording;
  stopRecordingRef.current = stopRecording;
  toggleRecordingRef.current = toggleRecording;

  // Unified pointer gestures: swipe up sends, swipe down discards.
  const handlePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (
      !clientEnabled ||
      isDiscarding ||
      isModelLoading ||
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
    if (!clientEnabled || isDiscarding || isModelLoading) return;
    toggleRecording();
  };

  const handleStopTts = () => {
    localTts.stop();
    setIsTtsSpeaking(false);
    setActiveState('idle');
    setLastAction('TTS playback stopped');
    void daemonRef.current?.stopDaemonTts();
  };

  const handleQueueFree = () => {
    localTts.stop();
    setIsTtsSpeaking(false);
    setActiveState('idle');
    setLastAction('TTS queue cleared');
    void daemonRef.current?.queueFreeDaemonTts();
  };

  const handleResend = () => {
    const options = buildDeliveryOptions(targetSelectionRef.current);
    const sent =
      daemonRef.current?.resend({
        isDictate: options.isDictate,
        slot: options.slot,
      }) ?? false;
    setLastAction(sent ? 'Resent last delivery' : 'Resend unavailable');
  };

  const sendRemoteKey = (key: string, label: string) => {
    if (!clientEnabled) return;
    const options = buildDeliveryOptions(targetSelectionRef.current);
    const sent =
      daemonRef.current?.sendKey({
        key,
        isDictate: options.isDictate,
        slot: options.slot,
      }) ?? false;
    setLastAction(sent ? `Key: ${label}` : 'Daemon offline — key not sent');
  };

  const handleSpeakDesktop = (text: string) => {
    const target = daemonRef.current;
    if (!target) return;
    setLastAction(`Desktop SPEAK: "${text.slice(0, 20)}..."`);
    void target.speakDesktop(text, activeVoiceRef.current, volumeRef.current).then((result) => {
      if (!result.success) setLastAction(`Speak failed: ${result.message}`);
    });
  };

  const handleToggleBtw = () => {
    const next = !isBtwRef.current;
    isBtwRef.current = next;
    setIsBtwMode(next);
    setLastAction(`/btw Mode: ${next ? 'ON' : 'OFF'}`);
  };

  const handleToggleDictate = () => {
    const next: DeliveryTargetSelection =
      targetSelectionRef.current.kind === 'dictate' ? { kind: 'primary' } : { kind: 'dictate' };
    targetSelectionRef.current = next;
    setTargetSelection(next);
    setLastAction(next.kind === 'dictate' ? 'Delivery: --dictate' : 'Delivery: primary target');
  };

  const handleSelectVoice = (voice: string) => {
    setActiveVoice(voice);
    setLastAction(`Voice: ${voice}`);
  };

  const testVoicePlayback = () => {
    setActiveState('response');
    setIsTtsSpeaking(true);
    setLastAction(`Testing voice: ${activeVoice}`);
    localTts
      .speak(`Voicy on-device speech engine active with ${activeVoice} voice.`, {
        voice: activeVoice,
        volume,
      })
      .finally(() => {
        setIsTtsSpeaking(false);
        setActiveState('idle');
      });
  };

  const handleSelectModel = (name: string) => {
    const target = daemonRef.current;
    if (!target) return;
    setIsSwitchingModel(true);
    setLastAction(`Switching model to ${name}...`);
    void target
      .setModel(name)
      .then((result) => {
        setLastAction(result.success ? `Model: ${name}` : `Model switch failed: ${result.message}`);
        if (result.success) void target.fetchStatusFull();
      })
      .finally(() => setIsSwitchingModel(false));
  };

  const handleToggleDatasetAudio = (enabled: boolean) => {
    const target = daemonRef.current;
    if (!target) return;
    setLastAction(`Dataset audio: ${enabled ? 'ON' : 'OFF'}`);
    void target.setDatasetAudio(enabled).then((result) => {
      if (!result.success) setLastAction(`Dataset audio failed: ${result.message}`);
    });
  };

  const handleToggleDatasetText = (enabled: boolean) => {
    const target = daemonRef.current;
    if (!target) return;
    setLastAction(`Dataset text: ${enabled ? 'ON' : 'OFF'}`);
    void target.setDatasetText(enabled).then((result) => {
      if (!result.success) setLastAction(`Dataset text failed: ${result.message}`);
    });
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
  const displayedAction = isModelLoading
    ? `Loading Whisper · ${modelProgressPercent}%`
    : lastAction;
  const actionIsDelivered =
    displayedAction.startsWith('Delivered') || displayedAction.startsWith('Resent');
  const actionIsError =
    displayedAction.startsWith('Error') ||
    displayedAction.includes('failed') ||
    displayedAction.includes('offline');
  const actionIsLoading =
    displayedAction.startsWith('Loading') || displayedAction.startsWith('Transcribing');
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
              onRain={() => daemonRef.current?.sendKey({ key: 'rain' })}
            />

            {!showSettings && (
              <button
                onClick={() => {
                  setShowSettings(true);
                  setIsTargetMenuOpen(false);
                  setIsDrawerOpen(false);
                }}
                className="flex min-w-[40px] min-h-[40px] items-center justify-center rounded-2xl border border-white/[0.08] bg-zinc-950 voicy-control text-zinc-300 hover:border-red-500/40 hover:text-red-400 active:scale-95 transition"
                aria-label="Settings"
              >
                <Settings size={18} />
              </button>
            )}
          </div>
        </div>

        {!showSettings && displayedAction && (
          <div className="pointer-events-none absolute inset-x-0 -bottom-8 flex justify-center px-4">
            <div
              key={actionIsDelivered ? displayedAction : undefined}
              className={`inline-flex min-h-[26px] max-w-full items-center gap-2 rounded-full border border-white/[0.08] bg-zinc-950/95 px-3 py-0.5 font-mono text-[11px] tabular-nums shadow-lg ${actionTextClass} ${
                actionIsDelivered ? 'animate-peak-confirm' : ''
              }`}
            >
              <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${actionDotClass}`} />
              <span className="min-w-0 truncate">{displayedAction}</span>
            </div>
          </div>
        )}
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
              }}
              isRecording={isRecording}
            />

            {/* Record button zone positioned lower with floating z-20 popups & discard clearance */}
            <div className="shrink-0 flex flex-col items-center justify-end pt-2 pb-12 relative">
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
                {isModelLoading ? (
                  <div className="pointer-events-none absolute h-44 w-44 rounded-full border-2 border-red-500/20 border-t-red-500 animate-spin" />
                ) : isRecording && !isDiscarding ? (
                  <div className="pointer-events-none absolute h-44 w-44 rounded-full bg-red-600/20 animate-ping" />
                ) : (isTtsSpeaking || activeState === 'response') ? (
                  <div className="pointer-events-none absolute h-48 w-48 rounded-full border border-red-500/40 animate-pulse" />
                ) : null}

                <button
                  type="button"
                  aria-disabled={!clientEnabled || isDiscarding || isModelLoading}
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
                    !clientEnabled || isModelLoading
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

              {/* Trash can drop popup floating directly below button inside pb-16 discard zone */}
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
          </main>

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
            }}
          />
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

              <div className="voicy-surface rounded-2xl p-4">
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
              </div>
            </div>

            {/* Phone Whisper */}
            <div className="space-y-3">
              <h2 className="text-xs font-semibold tracking-wider text-zinc-400 uppercase flex items-center gap-2">
                <Cpu size={15} /> Phone Whisper
              </h2>
              <div className="voicy-surface rounded-2xl p-4 space-y-3">
                <div className="flex items-center justify-between gap-3 text-xs">
                  <span className="text-zinc-300">Status</span>
                  <span
                    className={
                      'truncate text-right font-mono text-[11px] ' +
                      (isModelLoaded
                        ? 'text-emerald-400 font-semibold'
                        : isModelLoading
                          ? 'text-amber-400'
                          : 'text-zinc-500')
                    }
                  >
                    {isModelLoaded
                      ? 'Ready'
                      : isModelLoading
                        ? `${modelProgressPercent}%`
                        : 'Not loaded'}
                  </span>
                </div>
                {isModelLoading && (
                  <div className="h-2 w-full rounded-full bg-black border border-white/[0.08] overflow-hidden">
                    <div
                      className="bg-red-600 h-full transition-all duration-300"
                      style={{ width: `${modelProgressPercent}%` }}
                    />
                  </div>
                )}
                <button
                  onClick={handleTriggerLoadModel}
                  disabled={isModelLoaded || isModelLoading}
                  className={
                    'w-full min-h-[42px] px-4 rounded-xl text-xs font-semibold flex items-center justify-center gap-2 transition ' +
                    (isModelLoaded
                      ? 'bg-zinc-900 text-zinc-500 cursor-default'
                      : isModelLoading
                        ? 'bg-amber-600/30 text-amber-300 border border-amber-600/50'
                        : 'bg-red-600 hover:bg-red-500 text-white shadow-lg shadow-red-950/50 active:scale-95')
                  }
                >
                  <Cpu size={14} />
                  <span>
                    {isModelLoaded ? 'Ready' : isModelLoading ? 'Loading…' : 'Load'}
                  </span>
                </button>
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
                  <span className="text-xs font-medium text-zinc-200">Android TTS</span>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={useAndroidTts}
                    onClick={() => {
                      const next = !useAndroidTts;
                      setUseAndroidTts(next);
                      localStorage.setItem('voicy_use_android_tts', String(next));
                    }}
                    className={`relative inline-flex h-7 w-12 shrink-0 items-center rounded-full border transition-colors ${
                      useAndroidTts
                        ? 'border-red-500/60 bg-red-600'
                        : 'border-white/[0.12] bg-zinc-800'
                    }`}
                  >
                    <span
                      className={`inline-block h-5 w-5 transform rounded-full bg-white shadow transition-transform ${
                        useAndroidTts ? 'translate-x-6' : 'translate-x-1'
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

            {/* Daemon telemetry, voices, datasets (Info at bottom) */}
            <div className="pb-6">
              <DaemonSettingsSection
                connected={connected}
                statusFull={daemonStatusFull}
                modelsSnapshot={modelsSnapshot}
                isSwitchingModel={isSwitchingModel}
                voices={voicesCatalog}
                activeVoice={activeVoice}
                onSelectVoice={handleSelectVoice}
                onTestVoice={testVoicePlayback}
                onRefreshStatus={handleRefreshStatus}
                onSelectModel={handleSelectModel}
                onToggleDatasetAudio={handleToggleDatasetAudio}
                onToggleDatasetText={handleToggleDatasetText}
                sttAvailable={sttAvailable}
                ttsEngineLabel={ttsEngineLabel}
                useAndroidTts={useAndroidTts}
              />
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
