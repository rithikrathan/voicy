// On-Device Sherpa-ONNX Whisper STT Service for Voicy Client
// Captures mic audio via Web Audio API, forwards the actual capture sample
// rate to the native AndroidVoicy bridge running our on-device Whisper model.

export interface SttCallbacks {
  onPartial?: (text: string) => void;
  onFinal?: (text: string) => void;
  onError?: (error: string) => void;
  onStateChange?: (isListening: boolean) => void;
  onAudioLevel?: (level: number) => void;
}

export interface SttEngineInfo {
  name: string;
  isAvailable: boolean;
  permissionStatus: 'prompt' | 'granted' | 'denied' | 'unknown';
  language: string;
  isContinuous: boolean;
}

declare global {
  interface Window {
    AndroidVoicy?: {
      isModelLoaded(): boolean;
      isModelLoading(): boolean;
      loadModel(): void;
      speak(text: string, voiceName: string, rate: number, pitch: number): void;
      stopSpeak(): void;
      transcribeAudioBase64(base64Pcm: string, sampleRate: number): void;
      requestMediaPause(): void;
      abandonMediaPause(): void;
    };
    onVoicyModelReady?: (model: string) => void;
    onVoicyModelError?: (error: string) => void;
    onVoicyModelProgress?: (percent: number, status: string) => void;
    onVoicyTranscript?: (text: string) => void;
  }
}

export class LocalSttService {
  private isListeningActive: boolean = false;
  private isAborted: boolean = false;
  private callbacks: SttCallbacks = {};
  private language: string = 'en-US';
  private permissionStatus: 'prompt' | 'granted' | 'denied' | 'unknown' = 'unknown';
  private micStream: MediaStream | null = null;
  private animFrameId: number | null = null;
  private scriptProcessor: ScriptProcessorNode | null = null;
  private audioContext: AudioContext | null = null;
  private recordedChunks: Float32Array[] = [];
  private actualSampleRate: number = 16000;
  private mediaPauseActive: boolean = false;
  private modelLoaded: boolean = false;
  private modelLoading: boolean = false;
  private modelReadyListeners: ((loaded: boolean) => void)[] = [];
  private progressListeners: ((percent: number, status: string) => void)[] = [];

  constructor() {
    this.checkPermission();
    if (typeof window !== 'undefined') {
      window.onVoicyModelReady = () => {
        this.modelLoaded = true;
        this.modelLoading = false;
        this.notifyModelListeners(true);
      };
      window.onVoicyModelProgress = (percent: number, status: string) => {
        for (const l of this.progressListeners) {
          l(percent, status);
        }
      };
      window.onVoicyTranscript = (text: string) => {
        this.abandonMediaPauseIfActive();
        if (!this.isAborted) {
          this.callbacks.onFinal?.(text.trim());
        }
      };
      window.onVoicyModelError = (err: string) => {
        this.abandonMediaPauseIfActive();
        this.modelLoading = false;
        if (!this.isAborted) {
          this.callbacks.onError?.(err);
        }
      };
    }
  }

  public onModelStatusChange(listener: (loaded: boolean) => void) {
    this.modelReadyListeners.push(listener);
    listener(this.isModelReady());
  }

  public onModelProgress(listener: (percent: number, status: string) => void) {
    this.progressListeners.push(listener);
  }

  private notifyModelListeners(loaded: boolean) {
    for (const l of this.modelReadyListeners) {
      l(loaded);
    }
  }

  public isNativeBridgeAvailable(): boolean {
    return typeof window !== 'undefined' && Boolean(window.AndroidVoicy);
  }

  private abandonMediaPauseIfActive() {
    if (!this.mediaPauseActive) return;
    this.mediaPauseActive = false;
    if (typeof window !== 'undefined' && window.AndroidVoicy?.abandonMediaPause) {
      window.AndroidVoicy.abandonMediaPause();
    }
  }

  public isModelReady(): boolean {
    if (typeof window !== 'undefined' && window.AndroidVoicy) {
      return window.AndroidVoicy.isModelLoaded();
    }
    return this.modelLoaded;
  }

  public isModelLoading(): boolean {
    if (typeof window !== 'undefined' && window.AndroidVoicy) {
      return window.AndroidVoicy.isModelLoading();
    }
    return this.modelLoading;
  }

  public triggerLoadModel() {
    if (typeof window !== 'undefined' && window.AndroidVoicy) {
      this.modelLoading = true;
      window.AndroidVoicy.loadModel();
    }
  }

  public isSupported(): boolean {
    return true;
  }

  public async checkPermission(): Promise<'prompt' | 'granted' | 'denied' | 'unknown'> {
    if (typeof navigator !== 'undefined' && navigator.permissions?.query) {
      try {
        const res = await navigator.permissions.query({ name: 'microphone' as PermissionName });
        this.permissionStatus = res.state as 'prompt' | 'granted' | 'denied';
      } catch {
        this.permissionStatus = 'unknown';
      }
    }
    return this.permissionStatus;
  }

  public async requestPermission(): Promise<boolean> {
    try {
      if (typeof navigator !== 'undefined' && navigator.mediaDevices?.getUserMedia) {
        const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        stream.getTracks().forEach((t) => t.stop());
        this.permissionStatus = 'granted';
        return true;
      }
    } catch {
      this.permissionStatus = 'denied';
    }
    return false;
  }

  public async start(callbacks: SttCallbacks) {
    this.callbacks = callbacks;
    this.isAborted = false;
    this.recordedChunks = [];

    if (typeof window !== 'undefined' && window.AndroidVoicy?.requestMediaPause) {
      this.mediaPauseActive = true;
      window.AndroidVoicy.requestMediaPause();
    }

    try {
      const stream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true }
      });
      this.micStream = stream;
      this.isListeningActive = true;
      callbacks.onStateChange?.(true);

      const AudioCtx =
        window.AudioContext ||
        (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
      const ctx = new AudioCtx({ sampleRate: 16000 });
      this.audioContext = ctx;
      this.actualSampleRate = ctx.sampleRate || 16000;

      const source = ctx.createMediaStreamSource(stream);
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 64;
      analyser.smoothingTimeConstant = 0.85;

      const processor = ctx.createScriptProcessor(4096, 1, 1);
      this.scriptProcessor = processor;

      processor.onaudioprocess = (e) => {
        if (!this.isListeningActive) return;
        const input = e.inputBuffer.getChannelData(0);
        this.recordedChunks.push(new Float32Array(input));
      };

      source.connect(analyser);
      analyser.connect(processor);
      processor.connect(ctx.destination);

      const dataArray = new Uint8Array(analyser.frequencyBinCount);
      let smoothed = 0.0;

      const tick = () => {
        if (!this.isListeningActive) return;
        analyser.getByteFrequencyData(dataArray);
        let sum = 0;
        for (let i = 0; i < dataArray.length; i++) {
          sum += dataArray[i];
        }
        const raw = sum / (dataArray.length * 255);
        smoothed = smoothed * 0.82 + raw * 0.18;
        callbacks.onAudioLevel?.(smoothed);
        this.animFrameId = requestAnimationFrame(tick);
      };
      this.animFrameId = requestAnimationFrame(tick);
    } catch (e) {
      this.callbacks.onError?.(String(e));
      this.abandonMediaPauseIfActive();
      this.cleanupCapture();
    }
  }

  private cleanupCapture() {
    this.isListeningActive = false;
    if (this.animFrameId !== null) {
      cancelAnimationFrame(this.animFrameId);
      this.animFrameId = null;
    }
    if (this.scriptProcessor) {
      this.scriptProcessor.disconnect();
      this.scriptProcessor = null;
    }
    if (this.micStream) {
      this.micStream.getTracks().forEach((t) => t.stop());
      this.micStream = null;
    }
    if (this.audioContext) {
      this.audioContext.close().catch(() => {});
      this.audioContext = null;
    }
    this.callbacks.onAudioLevel?.(0);
    this.callbacks.onStateChange?.(false);
  }

  public stop() {
    this.cleanupCapture();

    if (this.isAborted) {
      this.recordedChunks = [];
      return;
    }

    // Merge recorded float samples into 16-bit PCM
    const totalSamples = this.recordedChunks.reduce((acc, c) => acc + c.length, 0);
    if (totalSamples === 0) {
      this.callbacks.onFinal?.('');
      return;
    }

    const merged = new Float32Array(totalSamples);
    let offset = 0;
    for (const chunk of this.recordedChunks) {
      merged.set(chunk, offset);
      offset += chunk.length;
    }
    this.recordedChunks = [];

    // Convert Float32 (-1.0 to 1.0) to 16-bit signed PCM
    const buffer = new ArrayBuffer(merged.length * 2);
    const view = new DataView(buffer);
    for (let i = 0; i < merged.length; i++) {
      const s = Math.max(-1, Math.min(1, merged[i]));
      view.setInt16(i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true);
    }

    // Base64 encode
    let binary = '';
    const bytes = new Uint8Array(buffer);
    const chunkSize = 8192;
    for (let i = 0; i < bytes.length; i += chunkSize) {
      binary += String.fromCharCode.apply(null, Array.from(bytes.subarray(i, i + chunkSize)));
    }
    const base64 = btoa(binary);

    if (window.AndroidVoicy) {
      window.AndroidVoicy.transcribeAudioBase64(base64, this.actualSampleRate);
    } else {
      this.callbacks.onError?.('Native AndroidVoicy bridge not available');
    }
  }

  public abort() {
    this.isAborted = true;
    this.recordedChunks = [];
    this.abandonMediaPauseIfActive();
    this.stop();
  }

  public isListening(): boolean {
    return this.isListeningActive;
  }

  public setLanguage(lang: string) {
    this.language = lang;
  }

  public getEngineInfo(): SttEngineInfo {
    return {
      name: 'On-Device Sherpa-ONNX Whisper Engine',
      isAvailable: this.isNativeBridgeAvailable(),
      permissionStatus: this.permissionStatus,
      language: this.language,
      isContinuous: false
    };
  }
}

export const localStt = new LocalSttService();
