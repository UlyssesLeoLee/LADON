/** API service for communicating with the Python backend. */

import axios, { AxiosInstance } from 'axios';
import type { ProcessingRequest, ProcessingResponse, HealthResponse, DataRecord } from '@/types';

class ApiService {
  private client: AxiosInstance;
  private baseUrl: string;

  constructor(baseUrl = '/api') {
    this.baseUrl = baseUrl;
    this.client = axios.create({
      baseURL: this.baseUrl,
      timeout: 30000,
      headers: {
        'Content-Type': 'application/json',
      },
    });
  }

  async healthCheck(): Promise<HealthResponse> {
    const response = await this.client.get<HealthResponse>('/health');
    return response.data;
  }

  async processRecords(request: ProcessingRequest): Promise<ProcessingResponse> {
    const response = await this.client.post<ProcessingResponse>('/process', request);
    return response.data;
  }

  async getConfig(): Promise<Record<string, unknown>> {
    const response = await this.client.get<Record<string, unknown>>('/config');
    return response.data;
  }

  // Helper method to create a processing request from records
  createProcessingRequest(records: DataRecord[], config?: Partial<ProcessingRequest['config']>): ProcessingRequest {
    return {
      records,
      config,
    };
  }
}

// Singleton instance
export const apiService = new ApiService();

// Export class for testing
export { ApiService };