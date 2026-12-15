/** Type definitions for the mixed-language project frontend. */

export interface DataRecord {
  id: string;
  source: string;
  payload: Record<string, unknown>;
  metadata: Record<string, string>;
  timestamp: number;
}

export interface ProcessingConfig {
  batchSize: number;
  parallelWorkers: number;
  enableCompression: boolean;
  customOptions: Record<string, string>;
}

export interface ProcessingResult {
  processedCount: number;
  failedCount: number;
  durationMs: number;
  errors: string[];
  outputRecords: DataRecord[];
}

export interface APIConfig {
  host: string;
  port: number;
  workers: number;
  debug: boolean;
  corsOrigins: string[];
}

export interface HealthResponse {
  status: string;
  version: string;
  components: Record<string, string>;
}

export interface ProcessingRequest {
  records: DataRecord[];
  config?: ProcessingConfig;
}

export interface ProcessingResponse {
  processedCount: number;
  failedCount: number;
  durationMs: number;
  errors: string[];
  outputRecords: DataRecord[];
}