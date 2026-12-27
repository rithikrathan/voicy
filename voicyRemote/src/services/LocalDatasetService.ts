import type { DatasetAckVerifiedEntry } from '../types/voicy';

export interface DatasetStats {
  stt_count: number;
  tts_count: number;
  total_count: number;
  total_bytes: number;
  collection_enabled: boolean;
}

export interface PendingDatasetSample {
  sample_id: string;
  source: 'stt' | 'tts';
  filename: string;
  size_bytes: number;
  file_sha256: string;
  sample_rate: number;
  duration_ms: number;
  created_at: string;
}

export interface DatasetDumpProgress {
  batchIndex: number;
  batchCount: number;
  completedFiles: number;
  totalFiles: number;
  sentBytes: number;
  totalBytes: number;
  currentFilename: string;
}

export interface DatasetDumpSummary {
  committed: number;
  alreadyExisted: number;
  failed: number;
  errors: string[];
}

const EMPTY_STATS: DatasetStats = {
  stt_count: 0,
  tts_count: 0,
  total_count: 0,
  total_bytes: 0,
  collection_enabled: true,
};

function base64ToUint8Array(base64: string): Uint8Array {
  if (!base64) return new Uint8Array(0);
  const binary = atob(base64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}

export class LocalDatasetService {
  private listeners = new Set<() => void>();

  constructor() {
    if (typeof window !== 'undefined') {
      window.onVoicyDatasetChanged = () => {
        this.listeners.forEach((listener) => {
          try {
            listener();
          } catch {
            // Listener errors must not break bridge callbacks.
          }
        });
      };
    }
  }

  public isAvailable(): boolean {
    return typeof window !== 'undefined' && Boolean(window.AndroidVoicy?.getDatasetStats);
  }

  public isCollectionEnabled(): boolean {
    if (typeof window !== 'undefined' && window.AndroidVoicy?.isDatasetCollectionEnabled) {
      return window.AndroidVoicy.isDatasetCollectionEnabled();
    }
    return true;
  }

  public setCollectionEnabled(enabled: boolean): void {
    if (typeof window !== 'undefined' && window.AndroidVoicy?.setDatasetCollectionEnabled) {
      window.AndroidVoicy.setDatasetCollectionEnabled(enabled);
    }
  }

  public getStats(): DatasetStats {
    if (typeof window === 'undefined' || !window.AndroidVoicy?.getDatasetStats) {
      return { ...EMPTY_STATS };
    }
    try {
      const parsed = JSON.parse(window.AndroidVoicy.getDatasetStats()) as Partial<DatasetStats>;
      return {
        stt_count: typeof parsed.stt_count === 'number' ? parsed.stt_count : 0,
        tts_count: typeof parsed.tts_count === 'number' ? parsed.tts_count : 0,
        total_count: typeof parsed.total_count === 'number' ? parsed.total_count : 0,
        total_bytes: typeof parsed.total_bytes === 'number' ? parsed.total_bytes : 0,
        collection_enabled: parsed.collection_enabled !== false,
      };
    } catch {
      return { ...EMPTY_STATS };
    }
  }

  public listPendingSamples(): PendingDatasetSample[] {
    if (typeof window === 'undefined' || !window.AndroidVoicy?.listPendingSamples) {
      return [];
    }
    try {
      const parsed = JSON.parse(window.AndroidVoicy.listPendingSamples());
      if (!Array.isArray(parsed)) return [];
      const out: PendingDatasetSample[] = [];
      for (const item of parsed) {
        if (!item || typeof item !== 'object') continue;
        const rec = item as Record<string, unknown>;
        const source = rec.source === 'tts' ? 'tts' : rec.source === 'stt' ? 'stt' : null;
        if (typeof rec.sample_id !== 'string' || !source || typeof rec.filename !== 'string') continue;
        out.push({
          sample_id: rec.sample_id,
          source,
          filename: rec.filename,
          size_bytes: typeof rec.size_bytes === 'number' ? rec.size_bytes : 0,
          file_sha256: typeof rec.file_sha256 === 'string' ? rec.file_sha256 : '',
          sample_rate: typeof rec.sample_rate === 'number' ? rec.sample_rate : 16000,
          duration_ms: typeof rec.duration_ms === 'number' ? rec.duration_ms : 0,
          created_at: typeof rec.created_at === 'string' ? rec.created_at : '',
        });
      }
      return out;
    } catch {
      return [];
    }
  }

  public readSampleChunkBytes(sampleId: string, offsetBytes: number, maxBytes: number): Uint8Array {
    if (typeof window === 'undefined' || !window.AndroidVoicy?.readSampleChunkBase64) {
      return new Uint8Array(0);
    }
    try {
      const base64 = window.AndroidVoicy.readSampleChunkBase64(sampleId, offsetBytes, maxBytes);
      return base64ToUint8Array(base64);
    } catch {
      return new Uint8Array(0);
    }
  }

  public updateSttSampleMetadata(sampleId: string, finalText: string, target: string): boolean {
    if (typeof window === 'undefined' || !window.AndroidVoicy?.updateSttSampleMetadata) {
      return false;
    }
    try {
      return window.AndroidVoicy.updateSttSampleMetadata(sampleId, finalText, target);
    } catch {
      return false;
    }
  }

  public markDumpSamplesActive(sampleIds: string[]): void {
    if (typeof window === 'undefined' || !window.AndroidVoicy?.markDumpSamplesActive) return;
    try {
      window.AndroidVoicy.markDumpSamplesActive(JSON.stringify(sampleIds));
    } catch {
      // Ignore bridge error.
    }
  }

  public clearDumpSamplesActive(): void {
    if (typeof window === 'undefined' || !window.AndroidVoicy?.clearDumpSamplesActive) return;
    try {
      window.AndroidVoicy.clearDumpSamplesActive();
    } catch {
      // Ignore bridge error.
    }
  }

  public verifyAndDeleteSamples(
    verified: DatasetAckVerifiedEntry[],
  ): { deleted_count: number; skipped_count: number } {
    if (typeof window === 'undefined' || !window.AndroidVoicy?.verifyAndDeleteSamples) {
      return { deleted_count: 0, skipped_count: verified.length };
    }
    try {
      const parsed = JSON.parse(
        window.AndroidVoicy.verifyAndDeleteSamples(JSON.stringify(verified)),
      ) as { deleted_count?: number; skipped_count?: number };
      return {
        deleted_count: typeof parsed.deleted_count === 'number' ? parsed.deleted_count : 0,
        skipped_count: typeof parsed.skipped_count === 'number' ? parsed.skipped_count : 0,
      };
    } catch {
      return { deleted_count: 0, skipped_count: verified.length };
    }
  }

  public onDatasetChanged(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }
}

export const localDataset = new LocalDatasetService();
