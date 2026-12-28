import { STORAGE_KEYS, type AndroidVoiceInfo } from '../types/voicy';

export type TtsLifecycleStatus = 'started' | 'done' | 'cancelled' | 'error';

export type TtsEventListener = (
  requestId: string,
  status: TtsLifecycleStatus,
  message: string,
) => void;

export interface SpeakQueuedParams {
  requestId: string;
  text: string;
  rawText?: string;
  voice?: string;
  volume?: number;
  rate?: number;
  pitch?: number;
  interrupt?: boolean;
  saveToDataset?: boolean;
}

export class LocalTtsService {
  private activeVoiceName = '';
  private eventListener: TtsEventListener | null = null;
  private activeRequestIds = new Set<string>();

  constructor() {
    if (typeof window !== 'undefined') {
      this.activeVoiceName = localStorage.getItem(STORAGE_KEYS.activeVoice) || '';
      window.onVoicyTtsEvent = (requestId: string, status: string, message: string) => {
        const normalized: TtsLifecycleStatus =
          status === 'started' || status === 'done' || status === 'cancelled' || status === 'error'
            ? status
            : 'done';
        if (normalized === 'started') {
          this.activeRequestIds.add(requestId);
        } else {
          this.activeRequestIds.delete(requestId);
        }
        this.eventListener?.(requestId, normalized, message || '');
      };
    }
  }

  public setEventListener(listener: TtsEventListener | null): void {
    this.eventListener = listener;
  }

  public isNativeReady(): boolean {
    if (typeof window !== 'undefined' && window.AndroidVoicy?.isTtsReady) {
      return window.AndroidVoicy.isTtsReady();
    }
    return false;
  }

  public listVoices(): AndroidVoiceInfo[] {
    if (typeof window === 'undefined' || !window.AndroidVoicy?.listAndroidVoices) {
      return [];
    }
    try {
      const parsed = JSON.parse(window.AndroidVoicy.listAndroidVoices());
      if (!Array.isArray(parsed)) return [];
      const out: AndroidVoiceInfo[] = [];
      for (const item of parsed) {
        if (!item || typeof item !== 'object') continue;
        const rec = item as Record<string, unknown>;
        if (typeof rec.name !== 'string' || !rec.name.trim()) continue;
        out.push({
          name: rec.name,
          locale: typeof rec.locale === 'string' ? rec.locale : '',
          description: typeof rec.description === 'string' ? rec.description : '',
          quality: typeof rec.quality === 'number' ? rec.quality : 0,
          network: rec.network === true,
        });
      }
      return out;
    } catch {
      return [];
    }
  }

  public setActiveVoiceName(voiceName: string): void {
    this.activeVoiceName = voiceName;
    if (typeof window !== 'undefined') {
      localStorage.setItem(STORAGE_KEYS.activeVoice, voiceName);
    }
  }

  public getActiveVoiceName(): string {
    if (this.activeVoiceName) return this.activeVoiceName;
    if (typeof window !== 'undefined') {
      return localStorage.getItem(STORAGE_KEYS.activeVoice) || '';
    }
    return '';
  }

  public speakQueued(params: SpeakQueuedParams): void {
    const cleanText = params.text.trim();
    const requestId = params.requestId || `local_${Date.now()}`;
    if (!cleanText) {
      this.eventListener?.(requestId, 'done', '');
      return;
    }

    const voice = params.voice !== undefined ? params.voice : this.getActiveVoiceName();
    const volume = Math.max(0, Math.min(100, Math.round(params.volume ?? 100)));
    const rate = params.rate ?? 1.0;
    const pitch = params.pitch ?? 1.0;
    const interrupt = params.interrupt === true;
    const saveToDataset = params.saveToDataset !== false;

    if (typeof window !== 'undefined' && window.AndroidVoicy?.speakQueued) {
      this.activeRequestIds.add(requestId);
      window.AndroidVoicy.speakQueued(
        requestId,
        cleanText,
        params.rawText?.trim() || cleanText,
        voice,
        volume,
        rate,
        pitch,
        interrupt,
        saveToDataset,
      );
      return;
    }

    // Desktop browser preview fallback only.
    if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
      if (interrupt) {
        window.speechSynthesis.cancel();
      }
      const utterance = new SpeechSynthesisUtterance(cleanText);
      utterance.rate = rate;
      utterance.pitch = pitch;
      utterance.volume = volume / 100;
      utterance.onstart = () => {
        this.activeRequestIds.add(requestId);
        this.eventListener?.(requestId, 'started', '');
      };
      utterance.onend = () => {
        this.activeRequestIds.delete(requestId);
        this.eventListener?.(requestId, 'done', '');
      };
      utterance.onerror = () => {
        this.activeRequestIds.delete(requestId);
        this.eventListener?.(requestId, 'error', 'Browser speechSynthesis error');
      };
      window.speechSynthesis.speak(utterance);
      return;
    }

    this.eventListener?.(requestId, 'done', '');
  }

  public cancel(requestId?: string | null): void {
    const id = requestId ?? '';
    if (typeof window !== 'undefined' && window.AndroidVoicy?.cancelTts) {
      window.AndroidVoicy.cancelTts(id);
      if (id) {
        this.activeRequestIds.delete(id);
      }
      return;
    }
    if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
      window.speechSynthesis.cancel();
      if (id) {
        this.activeRequestIds.delete(id);
        this.eventListener?.(id, 'cancelled', '');
      }
    }
  }

  public clearQueue(): void {
    const pending = Array.from(this.activeRequestIds);
    this.activeRequestIds.clear();
    if (typeof window !== 'undefined' && window.AndroidVoicy?.clearTtsQueue) {
      window.AndroidVoicy.clearTtsQueue();
      return;
    }
    if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
      window.speechSynthesis.cancel();
    }
    for (const id of pending) {
      this.eventListener?.(id, 'cancelled', '');
    }
  }

  public isSpeaking(): boolean {
    return this.activeRequestIds.size > 0;
  }

  public getEngineInfo(): { label: string; isNativeAndroid: boolean } {
    if (typeof window !== 'undefined' && Boolean(window.AndroidVoicy?.speakQueued)) {
      return { label: 'Android TextToSpeech', isNativeAndroid: true };
    }
    if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
      return { label: 'Web SpeechSynthesis (Preview)', isNativeAndroid: false };
    }
    return { label: 'Unavailable', isNativeAndroid: false };
  }
}

export const localTts = new LocalTtsService();
