import React, { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ChevronDown, CloudRain, Keyboard } from 'lucide-react';
import type { DeliveryTargetSelection } from '../types/voicy';
import { LotusIcon } from './LotusIcon';

export interface TargetDropdownProps {
  isOpen: boolean;
  onToggleOpen: () => void;
  onClose: () => void;
  selection: DeliveryTargetSelection;
  onSelectDeliveryMode: (mode: DeliveryTargetSelection) => void;
  primaryTarget: string | null;
  slots: Record<string, string>;
  paneNames?: Record<string, string>;
  onRain?: () => void;
}

const QUICK_SLOTS = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9] as const;

const extractWindowName = (dest?: string): string => {
  if (!dest) return '—';
  const afterColon = dest.includes(':') ? dest.split(':').slice(1).join(':') : dest;
  const beforeDot = afterColon.includes('.') ? afterColon.split('.')[0] : afterColon;
  return beforeDot || dest;
};

export const TargetDropdown: React.FC<TargetDropdownProps> = ({
  isOpen,
  onToggleOpen,
  onClose,
  selection,
  onSelectDeliveryMode,
  primaryTarget,
  slots,
  paneNames,
  onRain,
}) => {
  const triggerRef = useRef<HTMLButtonElement>(null);
  const onCloseRef = useRef(onClose);
  const swipeStartY = useRef<number | null>(null);
  const [position, setPosition] = useState<{ top: number; right: number; maxHeight: number } | null>(null);

  useEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);

  useEffect(() => {
    if (!isOpen) {
      setPosition(null);
      return;
    }

    const update = () => {
      const rect = triggerRef.current?.getBoundingClientRect();
      if (!rect) return;
      const width = Math.min(340, window.innerWidth - 24);
      const right = Math.min(
        Math.max(12, window.innerWidth - rect.right),
        Math.max(12, window.innerWidth - width - 12),
      );
      const top = Math.max(12, rect.bottom + 8);
      const maxHeight = Math.max(240, Math.min(520, window.innerHeight - (rect.bottom + 8) - 24));
      const next = { top, right, maxHeight };
      setPosition((prev) =>
        prev && prev.top === next.top && prev.right === next.right && prev.maxHeight === next.maxHeight ? prev : next,
      );
    };

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onCloseRef.current();
    };

    update();
    window.addEventListener('resize', update);
    window.addEventListener('scroll', update, true);
    window.addEventListener('orientationchange', update);
    window.addEventListener('keydown', handleKeyDown);
    return () => {
      window.removeEventListener('resize', update);
      window.removeEventListener('scroll', update, true);
      window.removeEventListener('orientationchange', update);
      window.removeEventListener('keydown', handleKeyDown);
    };
  }, [isOpen]);

  const formatTargetName = (dest?: string | null): string => {
    if (!dest) return '—';
    return paneNames?.[dest] || extractWindowName(dest);
  };

  const primaryLabel = primaryTarget && primaryTarget !== 'none' ? (paneNames?.[primaryTarget] || primaryTarget) : 'dictate';

  const handleSelect = (mode: DeliveryTargetSelection) => {
    onSelectDeliveryMode(mode);
    onClose();
  };

  return (
    <div className="relative">
      <button
        ref={triggerRef}
        type="button"
        onClick={onToggleOpen}
        aria-haspopup="dialog"
        aria-expanded={isOpen}
        aria-label="Target"
        className="inline-flex min-h-[38px] max-w-[48vw] min-w-0 items-center gap-2 rounded-2xl border border-white/[0.08] bg-zinc-950 voicy-control px-3 text-xs font-mono text-zinc-200 transition hover:border-red-500/35 active:scale-95"
      >
        {selection.kind === 'primary' && (
          <>
            <LotusIcon size={13} className="shrink-0 text-red-400" />
            <span className="min-w-0 truncate">{primaryLabel}</span>
          </>
        )}
        {selection.kind === 'slot' && (
          <span className="min-w-0 truncate text-red-400 font-medium">
            {paneNames?.[slots[String(selection.slot)]] || slots[String(selection.slot)] || `Slot ${selection.slot}`}
          </span>
        )}
        {selection.kind === 'dictate' && (
          <>
            <Keyboard size={13} className="shrink-0 text-amber-400" />
            <span>dictate</span>
          </>
        )}
        <ChevronDown
          size={14}
          className={`shrink-0 text-zinc-400 transition-transform duration-200 ${isOpen ? 'rotate-180' : ''}`}
        />
      </button>

      {isOpen &&
        position &&
        createPortal(
          <>
            <div className="fixed inset-0 z-40 bg-black/60 backdrop-blur-xs" onClick={onClose} aria-hidden="true" />
            <div
              role="dialog"
              aria-label="Target"
              onPointerDown={(e) => {
                swipeStartY.current = e.clientY;
              }}
              onPointerMove={(e) => {
                if (swipeStartY.current !== null && e.clientY - swipeStartY.current < -32) {
                  swipeStartY.current = null;
                  onClose();
                }
              }}
              onPointerUp={() => {
                swipeStartY.current = null;
              }}
              onPointerCancel={() => {
                swipeStartY.current = null;
              }}
              style={{
                top: position.top,
                maxHeight: position.maxHeight,
              }}
              className="fixed inset-x-3 mx-auto z-50 w-[min(360px,calc(100vw-24px))] space-y-3 overflow-y-auto rounded-3xl border border-white/[0.1] bg-zinc-950/95 backdrop-blur-xl p-4 text-left shadow-[0_20px_56px_rgba(0,0,0,0.9)] animate-menu-pop-in"
            >
              <div className="text-xs font-semibold uppercase tracking-wider text-zinc-400">Target</div>

              <div className="space-y-1.5">
                <button
                  type="button"
                  onClick={() => handleSelect({ kind: 'primary' })}
                  className={`flex min-h-[46px] w-full items-center gap-2 rounded-2xl border px-3 text-left transition active:scale-95 ${
                    selection.kind === 'primary'
                      ? 'border-red-500/45 bg-red-500/10'
                      : 'border-white/[0.08] bg-black voicy-control hover:border-red-500/30'
                  }`}
                >
                  <LotusIcon
                    size={15}
                    className={selection.kind === 'primary' ? 'shrink-0 text-red-400' : 'shrink-0 text-zinc-500'}
                  />
                  <span className="shrink-0 text-xs font-semibold text-white">Primary</span>
                  <span className="ml-auto min-w-0 truncate text-[11px] font-mono text-zinc-400">{primaryLabel}</span>
                </button>

                <div className="grid grid-cols-2 gap-1.5">
                  <button
                    type="button"
                    onClick={() => handleSelect({ kind: 'dictate' })}
                    className={`flex min-h-[44px] items-center gap-2 rounded-2xl border px-3 text-left transition active:scale-95 ${
                      selection.kind === 'dictate'
                        ? 'border-red-500/45 bg-red-500/10'
                        : 'border-white/[0.08] bg-black voicy-control hover:border-red-500/30'
                    }`}
                  >
                    <Keyboard
                      size={15}
                      className={selection.kind === 'dictate' ? 'shrink-0 text-amber-400' : 'shrink-0 text-zinc-500'}
                    />
                    <span className="text-xs font-semibold text-white">Dictate</span>
                  </button>

                  <button
                    type="button"
                    onClick={() => {
                      onRain?.();
                      onClose();
                    }}
                    className="flex min-h-[44px] items-center gap-2 rounded-2xl border border-white/[0.08] bg-black voicy-control px-3 text-left transition hover:border-red-500/30 active:scale-95"
                  >
                    <CloudRain size={15} className="shrink-0 text-zinc-400" />
                    <span className="text-xs font-semibold text-white">Rain</span>
                  </button>
                </div>
              </div>

              <div className="grid grid-cols-5 gap-1.5">
                  {QUICK_SLOTS.map((slot) => {
                    const dest = slots[String(slot)];
                    const isAssigned = Boolean(dest);
                    const isSelected = selection.kind === 'slot' && selection.slot === slot;
                    return (
                      <button
                        key={slot}
                        type="button"
                        onClick={() => handleSelect({ kind: 'slot', slot })}
                        className={`flex min-h-[46px] flex-col items-center justify-center gap-0.5 rounded-xl border px-1.5 py-1.5 transition active:scale-95 ${
                          isSelected
                            ? 'border-red-500/50 bg-red-500/10 text-red-300'
                            : isAssigned
                              ? 'border-white/[0.12] bg-black voicy-control text-zinc-200 hover:border-red-500/35'
                              : 'border-white/[0.06] bg-black voicy-control text-zinc-500 hover:border-zinc-600 hover:text-zinc-300'
                        }`}
                      >
                        <span className="text-xs font-semibold font-mono tabular-nums">{slot}</span>
                        <span className={`max-w-full truncate text-[11px] font-mono ${isAssigned ? 'text-zinc-300' : 'text-zinc-600'}`}>
                          {formatTargetName(dest)}
                        </span>
                      </button>
                    );
                  })}
              </div>
            </div>
          </>,
          document.body,
        )}
    </div>
  );
};
