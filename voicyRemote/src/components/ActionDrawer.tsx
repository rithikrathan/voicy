import { useRef, useState } from 'react';
import type { FormEvent, PointerEvent as ReactPointerEvent, ReactNode } from 'react';
import {
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  ChevronRight,
  CornerDownLeft,
  Delete,
  Keyboard,
  Play,
  RotateCcw,
  Square,
  VolumeX,
  XOctagon,
} from 'lucide-react';
import type { DaemonStatusFull, OrbState } from '../types/voicy';

export interface ActionDrawerProps {
  isOpen: boolean;
  onOpen: () => void;
  onClose: () => void;
  lastAction: string;
  connected: boolean;
  clientEnabled: boolean;
  isTtsSpeaking: boolean;
  activeState: OrbState;
  isBtwMode: boolean;
  onToggleBtw: () => void;
  isDictateMode: boolean;
  onToggleDictate: () => void;
  onStopTts: () => void;
  onQueueFree: () => void;
  onResend: () => void;
  onSendKey: (key: string, label: string) => void;
  onSpeakDesktop: (text: string) => void;
  daemonStatus: DaemonStatusFull | null;
  onRefreshStatus: () => void;
  onOpenSettings: () => void;
}

interface KeyDef {
  key: string;
  label: string;
  icon?: ReactNode;
  iconClass?: string;
}

const PRIMARY_KEYS: KeyDef[] = [
  { key: 'Enter', label: 'Enter', icon: <CornerDownLeft size={15} /> },
  { key: 'Escape', label: 'ESC', icon: <span className="text-[11px] font-bold">ESC</span> },
  { key: 'C-c', label: 'Ctrl+C', icon: <XOctagon size={15} />, iconClass: 'text-red-400' },
  { key: 'Tab', label: 'Tab', icon: <Keyboard size={15} /> },
];

const EXTENDED_KEYS: KeyDef[] = [
  { key: 'Space', label: 'Space', icon: <span className="text-[10px] font-bold">SPC</span> },
  { key: 'Backspace', label: 'Bksp', icon: <Delete size={14} /> },
  { key: 'Up', label: '↑', icon: <ArrowUp size={14} /> },
  { key: 'Down', label: '↓', icon: <ArrowDown size={14} /> },
  { key: 'Left', label: '←', icon: <ArrowLeft size={14} /> },
  { key: 'Right', label: '→', icon: <ArrowRight size={14} /> },
  { key: 'C-d', label: 'Ctrl+D', icon: <span className="text-[11px] font-bold">^D</span> },
  { key: 'C-z', label: 'Ctrl+Z', icon: <span className="text-[11px] font-bold">^Z</span> },
  { key: 'C-l', label: 'Ctrl+L', icon: <span className="text-[11px] font-bold">^L</span> },
  { key: 'C-u', label: 'Ctrl+U', icon: <span className="text-[11px] font-bold">^U</span> },
  { key: 'Home', label: 'Home', icon: <span className="text-[10px] font-bold">HOME</span> },
  { key: 'End', label: 'End', icon: <span className="text-[10px] font-bold">END</span> },
];

export function ActionDrawer({
  isOpen,
  onOpen,
  onClose,
  connected,
  clientEnabled,
  isTtsSpeaking,
  activeState,
  isBtwMode,
  onToggleBtw,
  onStopTts,
  onQueueFree,
  onResend,
  onSendKey,
  onSpeakDesktop,
}: ActionDrawerProps) {
  const [showMoreKeys, setShowMoreKeys] = useState(false);
  const triggerStartY = useRef<number | null>(null);
  const handleStartY = useRef<number | null>(null);
  const [speakInput, setSpeakInput] = useState('');

  const speechActive = isTtsSpeaking || activeState === 'response';
  const keysDisabled = !clientEnabled || !connected;

  const handleTriggerPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    triggerStartY.current = e.clientY;
  };

  const handleTriggerPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (triggerStartY.current === null) return;
    if (e.clientY - triggerStartY.current < -30) {
      triggerStartY.current = null;
      onOpen();
    }
  };

  const handleTriggerPointerUp = () => {
    triggerStartY.current = null;
  };

  const handleSheetPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    handleStartY.current = e.clientY;
  };

  const handleSheetPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (handleStartY.current === null) return;
    if (e.clientY - handleStartY.current > 55) {
      handleStartY.current = null;
      onClose();
    }
  };

  const handleSheetPointerUp = () => {
    handleStartY.current = null;
  };

  const handleSpeakSubmit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const text = speakInput.trim();
    if (!text) return;
    onSpeakDesktop(text);
    setSpeakInput('');
  };

  const controlStateClass = keysDisabled
    ? 'cursor-not-allowed border-white/[0.06] bg-black text-zinc-600 opacity-50'
    : 'border-white/[0.08] bg-black text-zinc-200 hover:border-zinc-700 hover:text-white';

  const speakDisabled = !speakInput.trim();

  const renderKey = (def: KeyDef, primary: boolean) => (
    <button
      key={def.key}
      type="button"
      disabled={keysDisabled}
      onClick={() => onSendKey(def.key, def.label)}
      className={`voicy-control flex flex-col items-center justify-center gap-1 border font-mono transition active:scale-95 ${
        primary ? 'min-h-[48px] rounded-2xl text-xs font-medium' : 'min-h-[44px] rounded-xl text-xs'
      } ${controlStateClass}`}
      title={def.label}
    >
      <span className={def.iconClass ?? 'text-zinc-400'}>{def.icon}</span>
      <span className="text-[11px] tracking-wide">{def.label}</span>
    </button>
  );

  return (
    <>
      {/* Closed trigger strip pinned to the bottom edge */}
      <div className="flex w-full shrink-0 select-none flex-col items-center">
        <div
          role="button"
          tabIndex={0}
          aria-label="Open action drawer"
          onPointerDown={handleTriggerPointerDown}
          onPointerMove={handleTriggerPointerMove}
          onPointerUp={handleTriggerPointerUp}
          onPointerCancel={handleTriggerPointerUp}
          onClick={onOpen}
          onKeyDown={(e) => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              onOpen();
            }
          }}
          className="flex min-h-[44px] w-full touch-none cursor-pointer flex-col items-center justify-end pt-1 pb-12 transition active:opacity-70"
        >
          <div className="flex flex-col items-center -space-y-2.5" aria-hidden="true">
            <ChevronRight size={15} className="-rotate-90 text-zinc-400 animate-drawer-wave-3" />
            <ChevronRight size={15} className="-rotate-90 text-zinc-400 animate-drawer-wave-2" />
            <ChevronRight size={15} className="-rotate-90 text-zinc-400 animate-drawer-wave-1" />
          </div>
        </div>
      </div>

      {isOpen && (
        <div className="fixed inset-0 z-50 flex flex-col justify-end">
          <div className="absolute inset-0 bg-black/80 backdrop-blur-sm" onClick={onClose} />

          <div className="relative max-h-[calc(100dvh_-_max(env(safe-area-inset-top,0px),24px)_-_16px)] overflow-y-auto rounded-t-3xl border-t border-white/[0.08] bg-zinc-950/95 px-4 pt-3 pb-[max(env(safe-area-inset-bottom,0px),16px)] shadow-[0_-16px_48px_rgba(0,0,0,0.9)] backdrop-blur-xl animate-action-drawer-up">
            {/* Swipe-down handle */}
            <div
              onPointerDown={handleSheetPointerDown}
              onPointerMove={handleSheetPointerMove}
              onPointerUp={handleSheetPointerUp}
              onPointerCancel={handleSheetPointerUp}
              className="flex min-h-[28px] touch-none cursor-grab flex-col items-center justify-center pb-2 active:cursor-grabbing"
            >
              <div className="h-1.5 w-12 rounded-full bg-zinc-700" />
            </div>

            {/* Header */}
            <div className="flex items-center justify-between gap-3 pb-3">
              <h2 className="text-sm font-semibold text-zinc-200">Actions</h2>
            </div>

            <div className="space-y-4">
              {/* Section A — Speech & Delivery Modes */}
              <section>
                <div className="grid grid-cols-2 gap-2">
                  <button
                    type="button"
                    onClick={onStopTts}
                    className={`voicy-control flex min-h-[40px] items-center justify-center gap-2 rounded-xl border text-xs font-semibold transition active:scale-95 ${
                      speechActive
                        ? 'border-red-500/45 bg-red-500/10 text-red-400'
                        : 'border-white/[0.08] bg-black text-zinc-200 hover:border-zinc-700'
                    }`}
                  >
                    <Square
                      size={14}
                      className={speechActive ? 'fill-red-400 text-red-400' : 'text-zinc-400'}
                    />
                    Stop
                  </button>
                  <button
                    type="button"
                    onClick={onQueueFree}
                    className={`voicy-control flex min-h-[40px] items-center justify-center gap-2 rounded-xl border text-xs font-semibold transition active:scale-95 ${
                      speechActive
                        ? 'border-red-500/45 bg-red-500/10 text-red-400'
                        : 'border-white/[0.08] bg-black text-zinc-200 hover:border-zinc-700'
                    }`}
                  >
                    <VolumeX
                      size={14}
                      className={speechActive ? 'text-red-400' : 'text-zinc-400'}
                    />
                    Queue Free
                  </button>
                </div>

                <div className="grid grid-cols-2 gap-2 pt-2">
                  <button
                    type="button"
                    onClick={onToggleBtw}
                    className={`voicy-control flex min-h-[44px] items-center justify-center rounded-xl border text-xs font-mono font-semibold transition active:scale-95 ${
                      isBtwMode
                        ? 'border-red-500/50 bg-red-500/10 text-red-400'
                        : 'border-white/[0.08] bg-black text-zinc-300 hover:border-zinc-700'
                    }`}
                  >
                    /btw
                  </button>
                  <button
                    type="button"
                    onClick={onResend}
                    disabled={keysDisabled}
                    className={`voicy-control flex min-h-[44px] items-center justify-center gap-1.5 rounded-xl border text-xs font-medium transition active:scale-95 ${
                      keysDisabled
                        ? 'cursor-not-allowed border-white/[0.06] bg-black text-zinc-600 opacity-50'
                        : 'border-white/[0.08] bg-black text-zinc-200 hover:border-zinc-700'
                    }`}
                  >
                    <RotateCcw size={14} className="text-zinc-400" />
                    <span>Resend</span>
                  </button>
                </div>
              </section>

              {/* Section B — Terminal Keys */}
              <section>
                <div className="flex items-center justify-between pb-2">
                  <h3 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                    Keys
                  </h3>
                  <button
                    type="button"
                    onClick={() => setShowMoreKeys((prev) => !prev)}
                    className="text-[11px] font-medium text-zinc-400 hover:text-zinc-200 transition"
                  >
                    {showMoreKeys ? 'Fewer keys' : 'More keys'}
                  </button>
                </div>

                {connected && !clientEnabled && (
                  <div className="mb-2 rounded-xl border border-amber-500/25 bg-amber-500/10 px-3 py-2 text-xs text-amber-300">
                    Client disabled
                  </div>
                )}

                <div className="grid grid-cols-4 gap-2">{PRIMARY_KEYS.map((d) => renderKey(d, true))}</div>

                {showMoreKeys && (
                  <div className="mt-2 grid grid-cols-4 gap-2">
                    {EXTENDED_KEYS.map((d) => renderKey(d, false))}
                  </div>
                )}
              </section>

              {/* Section C — Speak */}
              <section>
                <h3 className="pb-2 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                  Speak
                </h3>
                <form onSubmit={handleSpeakSubmit} className="flex items-center gap-2">
                  <input
                    type="text"
                    inputMode="text"
                    enterKeyHint="send"
                    value={speakInput}
                    onChange={(e) => setSpeakInput(e.target.value)}
                    placeholder="Speak text..."
                    className="min-h-[42px] min-w-0 flex-1 rounded-xl border border-white/[0.08] bg-black px-3 text-xs text-zinc-100 outline-none placeholder:text-zinc-500 focus:border-red-500/60 select-text"
                  />
                  <button
                    type="submit"
                    disabled={speakDisabled}
                    className={`flex min-h-[42px] shrink-0 items-center gap-1.5 rounded-xl px-4 text-xs font-semibold transition active:scale-95 ${
                      speakDisabled
                        ? 'cursor-not-allowed bg-zinc-900 text-zinc-500'
                        : 'bg-red-600 text-white shadow-[0_6px_18px_rgba(239,68,68,0.28)] hover:bg-red-500'
                    }`}
                  >
                    <Play size={14} />
                    Speak
                  </button>
                </form>
              </section>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
