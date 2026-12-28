import { useMemo, useState, type ReactNode } from 'react';
import {
  Activity,
  Check,
  Database,
  Play,
  RefreshCw,
  Search,
  Star,
  UploadCloud,
  Volume2,
} from 'lucide-react';
import {
  STORAGE_KEYS,
  type AndroidVoiceInfo,
  type DaemonStatusFull,
} from '../types/voicy';
import type {
  DatasetDumpProgress,
  DatasetDumpSummary,
  DatasetStats,
} from '../services/LocalDatasetService';

export interface DaemonSettingsSectionProps {
  connected: boolean;
  statusFull: DaemonStatusFull | null;
  voices: AndroidVoiceInfo[];
  activeVoice: string;
  onSelectVoice: (voice: string) => void;
  onRefreshVoices: () => void;
  onTestVoice: () => void;
  onRefreshStatus: () => void;
  sttAvailable: boolean;
  ttsEngineLabel: string;
  localDatasetEnabled: boolean;
  onToggleLocalDataset: (enabled: boolean) => void;
  datasetStats: DatasetStats;
  onRefreshDatasetStats: () => void;
  onDumpDataset: () => void;
  isDumping: boolean;
  dumpProgress: DatasetDumpProgress | null;
  lastDumpSummary: DatasetDumpSummary | null;
}

const formatMb = (value?: number): string =>
  typeof value === 'number' && Number.isFinite(value) ? `${value.toFixed(1)} MB` : '—';

const formatBytes = (bytes: number): string => {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 KB';
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${(bytes / 1024).toFixed(1)} KB`;
};

const formatState = (state: string): string => {
  if (!state) return 'unknown';
  return state.replace(/_/g, ' ');
};

function SectionHeader({
  icon,
  title,
  aside,
}: {
  icon: ReactNode;
  title: string;
  aside?: ReactNode;
}) {
  return (
    <div className="flex items-center justify-between gap-3">
      <h2 className="flex items-center gap-2 text-xs font-semibold uppercase tracking-wider text-zinc-400">
        {icon}
        <span>{title}</span>
      </h2>
      {aside}
    </div>
  );
}

function TelemetryRow({
  label,
  value,
  mono = true,
  tone,
}: {
  label: string;
  value: string;
  mono?: boolean;
  tone?: string;
}) {
  return (
    <div className="flex items-start justify-between gap-3">
      <span className="shrink-0 text-xs text-zinc-400">{label}</span>
      <span
        className={`break-words text-right text-xs leading-relaxed ${
          mono ? 'font-mono tabular-nums' : 'font-medium'
        } ${tone ?? 'text-zinc-100'}`}
      >
        {value}
      </span>
    </div>
  );
}

export function DaemonSettingsSection({
  connected,
  statusFull,
  voices,
  activeVoice,
  onSelectVoice,
  onRefreshVoices,
  onTestVoice,
  onRefreshStatus,
  sttAvailable,
  ttsEngineLabel,
  localDatasetEnabled,
  onToggleLocalDataset,
  datasetStats,
  onRefreshDatasetStats,
  onDumpDataset,
  isDumping,
  dumpProgress,
  lastDumpSummary,
}: DaemonSettingsSectionProps) {
  const [voiceQuery, setVoiceQuery] = useState('');
  const [showAllVoices, setShowAllVoices] = useState(false);
  const [isVoicePickerOpen, setIsVoicePickerOpen] = useState(false);
  const [favoriteNames, setFavoriteNames] = useState<string[]>(() => {
    try {
      const saved = localStorage.getItem(STORAGE_KEYS.favAndroidVoices);
      if (saved) {
        const parsed = JSON.parse(saved);
        if (Array.isArray(parsed)) return parsed.filter((v): v is string => typeof v === 'string');
      }
    } catch {
      // ignore storage errors
    }
    return [];
  });

  const favoriteSet = useMemo(() => {
    const set = new Set(favoriteNames);
    if (activeVoice) set.add(activeVoice);
    return set;
  }, [favoriteNames, activeVoice]);

  const toggleFavorite = (name: string) => {
    setFavoriteNames((prev) => {
      const next = prev.includes(name) ? prev.filter((v) => v !== name) : [...prev, name];
      try {
        localStorage.setItem(STORAGE_KEYS.favAndroidVoices, JSON.stringify(next));
      } catch {
        // ignore storage errors
      }
      return next;
    });
  };

  const query = voiceQuery.trim().toLowerCase();
  const matchingVoices = useMemo(() => {
    if (!query) return null;
    return voices.filter(
      (voice) =>
        voice.name.toLowerCase().includes(query) ||
        voice.locale.toLowerCase().includes(query) ||
        voice.description.toLowerCase().includes(query),
    );
  }, [voices, query]);

  const favoriteVoices = useMemo(() => {
    const favs = voices.filter((voice) => favoriteSet.has(voice.name));
    return favs.length > 0 ? favs : voices;
  }, [voices, favoriteSet]);

  const visibleVoices = matchingVoices ?? (showAllVoices ? voices : favoriteVoices);

  const memory = statusFull?.memory;
  const favoritesSelected = !showAllVoices && !query;
  const allSelected = showAllVoices || Boolean(query);
  const progressPct =
    dumpProgress && dumpProgress.totalBytes > 0
      ? Math.min(100, Math.round((dumpProgress.sentBytes / dumpProgress.totalBytes) * 100))
      : 0;

  return (
    <div className="space-y-6">
      {/* Daemon & Engines */}
      <section className="space-y-3">
        <SectionHeader
          icon={<Activity size={15} />}
          title="Daemon & Engines"
          aside={
            <button
              type="button"
              onClick={onRefreshStatus}
              aria-label="Refresh daemon status"
              className="inline-flex min-h-[36px] items-center gap-1.5 rounded-xl border border-white/[0.08] bg-black px-3 text-xs font-medium text-zinc-300 transition voicy-control hover:border-zinc-600 hover:text-white active:scale-95"
            >
              <RefreshCw size={13} />
              <span>Refresh</span>
            </button>
          }
        />

        <div className="voicy-surface space-y-2.5 rounded-2xl p-4">
          <TelemetryRow
            label="Status"
            value={formatState(statusFull?.state ?? (connected ? 'connected' : 'offline'))}
            tone={
              statusFull?.state === 'speaking'
                ? 'text-red-300'
                : statusFull?.state || connected
                  ? 'text-emerald-400'
                  : 'text-zinc-500'
            }
          />
          <TelemetryRow
            label="Client"
            value={statusFull ? (statusFull.client_mode_enabled ? 'On' : 'Off') : '—'}
            tone={statusFull?.client_mode_enabled ? 'text-emerald-400' : 'text-zinc-500'}
          />
          <TelemetryRow
            label="Target"
            value={statusFull?.target || 'dictate'}
            tone={statusFull?.target ? 'text-zinc-100' : 'text-amber-400'}
          />
          <TelemetryRow
            label="Phone STT"
            value={sttAvailable ? 'Android SpeechRecognizer' : 'Unavailable'}
            tone={sttAvailable ? 'text-emerald-400' : 'text-amber-400'}
          />
          <TelemetryRow
            label="Phone TTS"
            value={`${ttsEngineLabel} · ${activeVoice || 'System default'}`}
            tone="text-emerald-400"
          />
          <TelemetryRow
            label="Daemon TTS"
            value={
              statusFull
                ? `${statusFull.tts_model} · ${
                    statusFull.tts_speaking
                      ? 'speaking'
                      : statusFull.tts_enabled
                        ? 'ready'
                        : 'off'
                  }`
                : '—'
            }
            tone={
              statusFull?.tts_speaking ? 'text-red-300' : statusFull ? 'text-zinc-100' : 'text-zinc-500'
            }
          />
          {memory && (
            <TelemetryRow
              label="Memory"
              value={`RSS ${formatMb(memory.process_rss_mb)}`}
              tone="text-zinc-400"
            />
          )}
        </div>
      </section>

      {/* Local Dataset */}
      <section className="space-y-3">
        <SectionHeader
          icon={<Database size={15} />}
          title="Local Dataset"
          aside={
            <button
              type="button"
              onClick={onRefreshDatasetStats}
              aria-label="Refresh dataset stats"
              className="inline-flex min-h-[36px] items-center gap-1.5 rounded-xl border border-white/[0.08] bg-black px-3 text-xs font-medium text-zinc-300 transition voicy-control hover:border-zinc-600 hover:text-white active:scale-95"
            >
              <RefreshCw size={13} />
              <span>Refresh</span>
            </button>
          }
        />

        <div className="voicy-surface space-y-3 rounded-2xl p-4">
          <div className="flex items-center justify-between gap-3">
            <span className="text-xs font-medium text-zinc-200">Collect Locally</span>
            <button
              type="button"
              role="switch"
              aria-checked={localDatasetEnabled}
              aria-label="Toggle local dataset collection"
              onClick={() => onToggleLocalDataset(!localDatasetEnabled)}
              className={`relative inline-flex h-7 w-12 shrink-0 items-center rounded-full border transition-colors ${
                localDatasetEnabled
                  ? 'border-red-500/60 bg-red-600'
                  : 'border-white/[0.12] bg-zinc-800'
              }`}
            >
              <span
                className={`inline-block h-5 w-5 transform rounded-full bg-white shadow transition-transform ${
                  localDatasetEnabled ? 'translate-x-6' : 'translate-x-1'
                }`}
              />
            </button>
          </div>

          <div className="space-y-2 border-t border-white/[0.06] pt-3">
            <TelemetryRow label="Pending STT" value={String(datasetStats.stt_count)} />
            <TelemetryRow label="Pending TTS" value={String(datasetStats.tts_count)} />
            <TelemetryRow label="Total Size" value={formatBytes(datasetStats.total_bytes)} tone="text-zinc-300" />
          </div>

          {isDumping && dumpProgress && (
            <div className="space-y-1.5 border-t border-white/[0.06] pt-3">
              <div className="flex items-center justify-between text-[11px] font-mono text-zinc-400">
                <span className="truncate">
                  Batch {dumpProgress.batchIndex}/{dumpProgress.batchCount} ·{' '}
                  {dumpProgress.completedFiles}/{dumpProgress.totalFiles}
                </span>
                <span className="shrink-0">{progressPct}%</span>
              </div>
              <div className="h-2 w-full overflow-hidden rounded-full border border-white/[0.08] bg-black">
                <div
                  className="h-full bg-red-600 transition-all duration-150"
                  style={{ width: `${progressPct}%` }}
                />
              </div>
            </div>
          )}

          <button
            type="button"
            disabled={!connected || isDumping || datasetStats.total_count === 0}
            onClick={onDumpDataset}
            className={`flex min-h-[42px] w-full items-center justify-center gap-2 rounded-xl px-4 text-xs font-semibold transition ${
              !connected || isDumping || datasetStats.total_count === 0
                ? 'cursor-not-allowed bg-zinc-900 text-zinc-500'
                : 'bg-red-600 text-white shadow-lg shadow-red-950/50 hover:bg-red-500 active:scale-95'
            }`}
          >
            <UploadCloud size={14} />
            <span>{isDumping ? 'Dumping…' : 'Dump Dataset'}</span>
          </button>

          {lastDumpSummary && (
            <div className="space-y-1 border-t border-white/[0.06] pt-3 text-[11px] font-mono">
              <div className="text-zinc-300">
                Committed {lastDumpSummary.committed} · Already existed{' '}
                {lastDumpSummary.alreadyExisted} · Failed {lastDumpSummary.failed}
              </div>
              {lastDumpSummary.errors.length > 0 && (
                <ul className="max-h-24 space-y-0.5 overflow-y-auto text-red-400">
                  {lastDumpSummary.errors.map((err, idx) => (
                    <li key={`${idx}_${err}`} className="break-words">
                      • {err}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </div>
      </section>

      {/* Android TTS Voice */}
      <section className="space-y-3">
        <SectionHeader
          icon={<Volume2 size={15} />}
          title="TTS Voice"
          aside={
            <button
              type="button"
              onClick={onRefreshVoices}
              aria-label="Refresh Android voices"
              className="inline-flex min-h-[36px] items-center gap-1.5 rounded-xl border border-white/[0.08] bg-black px-3 text-xs font-medium text-zinc-300 transition voicy-control hover:border-zinc-600 hover:text-white active:scale-95"
            >
              <RefreshCw size={13} />
              <span>Refresh</span>
            </button>
          }
        />
        <div className="voicy-surface flex items-center justify-between gap-3 rounded-2xl p-4">
          <div className="min-w-0">
            <div className="truncate text-xs font-semibold font-mono text-zinc-100">
              {activeVoice || 'System default'}
            </div>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              onClick={onTestVoice}
              className="inline-flex min-h-[36px] items-center gap-1.5 rounded-xl border border-white/[0.08] bg-black px-3 text-xs font-medium text-zinc-300 transition voicy-control hover:border-zinc-600 hover:text-white active:scale-95"
            >
              <Play size={13} />
              <span>Test</span>
            </button>
            <button
              type="button"
              onClick={() => {
                onRefreshVoices();
                setIsVoicePickerOpen(true);
              }}
              className="inline-flex min-h-[36px] items-center rounded-xl border border-white/[0.08] bg-black px-3 text-xs font-semibold text-zinc-200 transition voicy-control hover:border-red-500/40 hover:text-white active:scale-95"
            >
              Change
            </button>
          </div>
        </div>
      </section>

      {isVoicePickerOpen && (
        <div className="fixed inset-0 z-50 flex items-center justify-center p-4">
          <div
            className="absolute inset-0 bg-black/75 backdrop-blur-sm"
            onClick={() => setIsVoicePickerOpen(false)}
          />
          <div
            role="dialog"
            aria-label="Android TTS Voices"
            className="relative z-10 flex max-h-[80dvh] w-full max-w-md flex-col space-y-3 rounded-3xl border border-white/[0.1] bg-zinc-950/95 p-4 shadow-[0_20px_56px_rgba(0,0,0,0.9)] backdrop-blur-xl animate-menu-pop-in"
          >
            <div className="text-xs font-semibold uppercase tracking-wider text-zinc-400">
              Android TTS Voices
            </div>

            <div className="relative">
              <Search
                size={15}
                className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-zinc-500"
              />
              <input
                type="text"
                value={voiceQuery}
                onChange={(e) => setVoiceQuery(e.target.value)}
                placeholder="Search voices..."
                aria-label="Search Android voices"
                className="min-h-[42px] w-full rounded-xl border border-white/[0.08] bg-black py-2 pl-9 pr-3 text-xs font-mono text-zinc-100 placeholder:text-zinc-500 focus:border-red-500 focus:outline-none"
              />
            </div>

            <div className="grid grid-cols-2 gap-1.5 rounded-xl border border-white/[0.06] bg-black p-1">
              <button
                type="button"
                onClick={() => setShowAllVoices(false)}
                aria-pressed={favoritesSelected}
                className={`inline-flex min-h-[38px] items-center justify-center gap-1.5 rounded-lg text-xs font-medium transition active:scale-[0.98] ${
                  favoritesSelected
                    ? 'bg-red-500/10 text-red-200 shadow-[inset_0_0_0_1px_rgba(239,68,68,0.4)]'
                    : 'text-zinc-400 hover:text-zinc-200'
                }`}
              >
                <Star
                  size={13}
                  className={favoritesSelected ? 'text-red-400' : 'text-zinc-500'}
                />
                <span>Fav</span>
              </button>
              <button
                type="button"
                onClick={() => setShowAllVoices(true)}
                aria-pressed={allSelected}
                className={`inline-flex min-h-[38px] items-center justify-center rounded-lg text-xs font-medium transition active:scale-[0.98] ${
                  allSelected
                    ? 'bg-red-500/10 text-red-200 shadow-[inset_0_0_0_1px_rgba(239,68,68,0.4)]'
                    : 'text-zinc-400 hover:text-zinc-200'
                }`}
              >
                All ({voices.length})
              </button>
            </div>

            <div className="min-h-0 flex-1 space-y-2 overflow-y-auto pr-0.5">
              <div
                className={`flex min-h-[46px] w-full items-center gap-2 rounded-xl border px-3 py-2 transition ${
                  activeVoice === ''
                    ? 'border-red-500/50 bg-red-500/10'
                    : 'border-white/[0.06] bg-black hover:border-zinc-700'
                }`}
              >
                <button
                  type="button"
                  onClick={() => {
                    onSelectVoice('');
                    setIsVoicePickerOpen(false);
                  }}
                  aria-pressed={activeVoice === ''}
                  className="min-w-0 flex-1 text-left"
                >
                  <span
                    className={`block truncate text-xs font-semibold ${
                      activeVoice === '' ? 'text-red-200' : 'text-zinc-100'
                    }`}
                  >
                    System default
                  </span>
                </button>
                {activeVoice === '' && <Check size={14} className="shrink-0 text-red-400" />}
              </div>

              {visibleVoices.length === 0 ? (
                <p className="py-4 text-center text-xs text-zinc-500">
                  {voices.length === 0 ? 'No Android voices available yet' : 'No matches'}
                </p>
              ) : (
                visibleVoices.map((voice) => {
                  const isActive = voice.name === activeVoice;
                  const isFav = favoriteSet.has(voice.name);
                  return (
                    <div
                      key={voice.name}
                      className={`flex min-h-[50px] w-full items-center gap-2 rounded-xl border px-3 py-2 transition ${
                        isActive
                          ? 'border-red-500/50 bg-red-500/10'
                          : 'border-white/[0.06] bg-black hover:border-zinc-700'
                      }`}
                    >
                      <button
                        type="button"
                        onClick={() => {
                          onSelectVoice(voice.name);
                          setIsVoicePickerOpen(false);
                        }}
                        aria-pressed={isActive}
                        className="min-w-0 flex-1 text-left"
                      >
                        <span
                          className={`block truncate text-xs font-semibold ${
                            isActive ? 'text-red-200' : 'text-zinc-100'
                          }`}
                        >
                          {voice.name}
                        </span>
                        <span className="mt-0.5 block line-clamp-1 text-[11px] leading-snug text-zinc-400">
                          {voice.description}
                        </span>
                      </button>

                      {isActive && <Check size={14} className="shrink-0 text-red-400" />}

                      <button
                        type="button"
                        onClick={() => toggleFavorite(voice.name)}
                        aria-label={isFav ? `Unfavorite ${voice.name}` : `Favorite ${voice.name}`}
                        className="flex min-h-[34px] min-w-[34px] shrink-0 items-center justify-center rounded-lg text-zinc-400 transition hover:text-amber-300 active:scale-90"
                      >
                        <Star
                          size={14}
                          className={isFav ? 'fill-amber-400 text-amber-400' : 'text-zinc-600'}
                        />
                      </button>
                    </div>
                  );
                })
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

export default DaemonSettingsSection;
