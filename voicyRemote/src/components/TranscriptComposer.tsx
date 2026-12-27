import { useEffect, useRef, useState } from 'react';
import { ChevronDown } from 'lucide-react';

export interface TranscriptComposerProps {
  text: string;
  onChange: (value: string) => void;
  onClear: () => void;
  isRecording: boolean;
  onFocusChange?: (focused: boolean) => void;
}

export function TranscriptComposer({
  text,
  onChange,
  onClear,
  isRecording,
  onFocusChange,
}: TranscriptComposerProps) {
  const hasText = text.length > 0;
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const [isOverflowing, setIsOverflowing] = useState(false);

  useEffect(() => {
    const checkOverflow = () => {
      const el = textareaRef.current;
      if (!el) return;
      setIsOverflowing(el.scrollHeight > el.clientHeight + 2);
    };
    checkOverflow();
    window.addEventListener('resize', checkOverflow);
    return () => window.removeEventListener('resize', checkOverflow);
  }, [text]);

  return (
    <div className="flex-1 min-h-0 flex flex-col px-4 sm:px-6 pt-3 pb-2">
      {hasText && (
        <div className="flex items-center justify-end pb-1.5">
          <button
            type="button"
            onClick={onClear}
            className="min-h-[34px] min-w-[44px] px-3 rounded-xl border border-white/[0.08] bg-zinc-950 voicy-control text-xs font-medium text-zinc-300 hover:border-red-500/40 hover:text-red-400 active:scale-95 transition"
          >
            Clear
          </button>
        </div>
      )}

      <div className="relative flex-1 min-h-0 flex flex-col">
        <textarea
          ref={textareaRef}
          value={text}
          onChange={(e) => onChange(e.target.value)}
          onFocus={() => onFocusChange?.(true)}
          onBlur={() => onFocusChange?.(false)}
          placeholder={isRecording ? '' : 'Speak or type'}
          rows={4}
          spellCheck={false}
          className="relative z-10 w-full flex-1 min-h-0 bg-transparent border-0 outline-none focus:outline-none focus:ring-0 ring-0 resize-none text-zinc-100 placeholder:text-zinc-500 text-[21px] leading-relaxed font-normal overflow-y-auto selection:bg-red-900/40 select-text caret-red-500"
        />
        {isOverflowing && (
          <div className="pointer-events-none absolute bottom-1 right-1 z-20 text-zinc-500/75 animate-pulse">
            <ChevronDown size={16} />
          </div>
        )}
      </div>
    </div>
  );
}
