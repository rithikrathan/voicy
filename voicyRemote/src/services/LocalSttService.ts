// Android-native SpeechRecognizer STT Service for Voicy Client
// Delegates speech recognition and optional API 33+ AudioRecord PCM teeing
// to the AndroidVoicy JavascriptInterface bridge.

export interface SttCallbacks {
  onPartial?: (text: string) => void;
  onFinal?: (text: string, sampleId: string | null, hasAudio: boolean) => void;
  onError?: (error: string) => void;
  onStateChange?: (isListening: boolean) => void;
  onAudioLevel?: (level: number) => void;
}

export interface SttEngineInfo {
  name: string;
  isAvailable: boolean;
  language: string;
}

declare global {
  interface Window {
    AndroidVoicy?: {
      requestMediaPause(): void;
      abandonMediaPause(): void;
      setDatasetCollectionEnabled(enabled: boolean): void;
      isDatasetCollectionEnabled(): boolean;
      updateSttSampleMetadata(sampleId: string, finalText: string, target: string): boolean;
      getDatasetStats(): string;
      listPendingSamples(): string;
      readSampleChunkBase64(sampleId: string, offsetBytes: number, maxBytes: number): string;
      setDumpActive(active: boolean): void;
      markDumpSamplesActive(idsJson: string): void;
      clearDumpSamplesActive(): void;
      verifyAndDeleteSamples(verifiedJson: string): string;
      isSttAvailable(): boolean;
      startStt(language: string): void;
      stopStt(): void;
      abortStt(): void;
      isTtsReady(): boolean;
      listAndroidVoices(): string;
      speakQueued(
        requestId: string,
        text: string,
        rawText: string,
        voiceName: string,
        volumePercent: number,
        rate: number,
        pitch: number,
        interrupt: boolean,
        saveToDataset: boolean,
      ): void;
      cancelTts(requestId: string): void;
      clearTtsQueue(): void;
      destroy(): void;
    };
    onVoicySttPartial?: (text: string) => void;
    onVoicySttFinal?: (sampleId: string, text: string, hasAudio: boolean) => void;
    onVoicySttError?: (error: string) => void;
    onVoicySttLevel?: (level: number) => void;
    onVoicyTtsEvent?: (requestId: string, status: string, message: string) => void;
    onVoicyDatasetChanged?: () => void;
  }
}

export class LocalSttService {
  private isListeningActive = false;
  private isAborted = false;
  private callbacks: SttCallbacks = {};
  private language = 'en-US';

  constructor() {
    if (typeof window !== 'undefined') {
      window.onVoicySttPartial = (text: string) => {
        if (!this.isAborted) {
          this.callbacks.onPartial?.(text);
        }
      };

      window.onVoicySttFinal = (sampleId: string, text: string, hasAudio: boolean) => {
        this.isListeningActive = false;
        this.callbacks.onAudioLevel?.(0);
        this.callbacks.onStateChange?.(false);
        if (!this.isAborted) {
          this.callbacks.onFinal?.(text.trim(), sampleId || null, hasAudio === true);
        }
      };

      window.onVoicySttError = (error: string) => {
        this.isListeningActive = false;
        this.callbacks.onAudioLevel?.(0);
        this.callbacks.onStateChange?.(false);
        if (!this.isAborted) {
          this.callbacks.onError?.(error || 'Speech recognition error');
        }
      };

      window.onVoicySttLevel = (level: number) => {
        if (!this.isAborted && this.isListeningActive) {
          const clamped = Number.isFinite(level) ? Math.max(0, Math.min(1, level)) : 0;
          this.callbacks.onAudioLevel?.(clamped);
        }
      };
    }
  }

  public isNativeBridgeAvailable(): boolean {
    return typeof window !== 'undefined' && Boolean(window.AndroidVoicy?.startStt);
  }

  public isAvailable(): boolean {
    if (typeof window !== 'undefined' && window.AndroidVoicy?.isSttAvailable) {
      return window.AndroidVoicy.isSttAvailable();
    }
    return false;
  }

  public start(callbacks: SttCallbacks): void {
    this.callbacks = callbacks;
    this.isAborted = false;

    if (typeof window === 'undefined' || !window.AndroidVoicy?.startStt) {
      callbacks.onError?.('Android SpeechRecognizer bridge unavailable');
      return;
    }

    this.isListeningActive = true;
    callbacks.onStateChange?.(true);
    window.AndroidVoicy.startStt(this.language);
  }

  public stop(): void {
    this.isListeningActive = false;
    if (typeof window !== 'undefined' && window.AndroidVoicy?.stopStt) {
      window.AndroidVoicy.stopStt();
    }
  }

  public abort(): void {
    this.isAborted = true;
    this.isListeningActive = false;
    if (typeof window !== 'undefined' && window.AndroidVoicy?.abortStt) {
      window.AndroidVoicy.abortStt();
    }
    this.callbacks.onAudioLevel?.(0);
    this.callbacks.onStateChange?.(false);
  }

  public isListening(): boolean {
    return this.isListeningActive;
  }

  public setLanguage(lang: string): void {
    this.language = lang;
  }

  public getEngineInfo(): SttEngineInfo {
    return {
      name: 'Android SpeechRecognizer',
      isAvailable: this.isAvailable(),
      language: this.language,
    };
  }
}

export const localStt = new LocalSttService();
