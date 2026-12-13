<script setup lang="ts">
import { ref, onMounted } from 'vue';
import { apiService } from '@/services/api';
import type { HealthResponse, DataRecord, ProcessingResponse } from '@/types';

const health = ref<HealthResponse | null>(null);
const records = ref<DataRecord[]>([]);
const result = ref<ProcessingResponse | null>(null);
const loading = ref(false);
const error = ref<string | null>(null);
const newRecordSource = ref('');
const newRecordPayload = ref('{}');

async function checkHealth() {
  try {
    health.value = await apiService.healthCheck();
    error.value = null;
  } catch (e) {
    error.value = `Health check failed: ${e}`;
    health.value = null;
  }
}

async function processRecords() {
  if (records.value.length === 0) {
    error.value = 'No records to process';
    return;
  }

  loading.value = true;
  error.value = null;

  try {
    const request = apiService.createProcessingRequest(records.value);
    result.value = await apiService.processRecords(request);
  } catch (e) {
    error.value = `Processing failed: ${e}`;
    result.value = null;
  } finally {
    loading.value = false;
  }
}

function addRecord() {
  try {
    const payload = JSON.parse(newRecordPayload.value);
    records.value.push({
      id: `rec-${Date.now()}`,
      source: newRecordSource.value || 'manual',
      payload,
      metadata: {},
      timestamp: Date.now(),
    });
    newRecordSource.value = '';
    newRecordPayload.value = '{}';
  } catch {
    error.value = 'Invalid JSON payload';
  }
}

function removeRecord(index: number) {
  records.value.splice(index, 1);
}

function clearRecords() {
  records.value = [];
}

onMounted(() => {
  checkHealth();
});
</script>

<template>
  <div class="container">
    <h1>Mixed-Language Project Dashboard</h1>

    <div class="card">
      <h2>System Health</h2>
      <button @click="checkHealth" :disabled="loading">Check Health</button>
      <div v-if="health" class="health-status" :class="health.status">
        Status: {{ health.status }} (v{{ health.version }})
        <ul>
          <li v-for="(value, key) in health.components" :key="key">
            {{ key }}: {{ value }}
          </li>
        </ul>
      </div>
      <div v-else-if="error" class="error">{{ error }}</div>
    </div>

    <div class="card">
      <h2>Records to Process</h2>
      <div class="record-form">
        <input
          v-model="newRecordSource"
          placeholder="Source (e.g., rust, python, js)"
          style="width: 200px"
        />
        <textarea
          v-model="newRecordPayload"
          placeholder='JSON payload (e.g., {"key": "value"})'
          style="width: 300px; height: 60px"
        />
        <button @click="addRecord">Add Record</button>
        <button @click="clearRecords" v-if="records.length > 0">Clear All</button>
      </div>

      <table v-if="records.length > 0">
        <thead>
          <tr>
            <th>ID</th>
            <th>Source</th>
            <th>Payload</th>
            <th>Actions</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="(record, index) in records" :key="record.id">
            <td>{{ record.id }}</td>
            <td>{{ record.source }}</td>
            <td><pre>{{ JSON.stringify(record.payload, null, 2) }}</pre></td>
            <td><button @click="removeRecord(index)">Remove</button></td>
          </tr>
        </tbody>
      </table>
      <p v-else>No records added yet</p>

      <button @click="processRecords" :disabled="loading || records.length === 0" class="primary">
        {{ loading ? 'Processing...' : 'Process Records' }}
      </button>
    </div>

    <div class="card" v-if="result">
      <h2>Processing Result</h2>
      <div class="stats">
        <span class="success">Processed: {{ result.processedCount }}</span>
        <span class="error">Failed: {{ result.failedCount }}</span>
        <span>Duration: {{ result.durationMs }}ms</span>
        <span>Success Rate: {{ (result.processedCount / (result.processedCount + result.failedCount) * 100).toFixed(1) }}%</span>
      </div>

      <div v-if="result.errors.length > 0" class="errors">
        <h3>Errors:</h3>
        <ul>
          <li v-for="(err, i) in result.errors" :key="i">{{ err }}</li>
        </ul>
      </div>

      <details>
        <summary>Output Records ({{ result.outputRecords.length }})</summary>
        <table>
          <thead>
            <tr>
              <th>ID</th>
              <th>Source</th>
              <th>Processed</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="record in result.outputRecords" :key="record.id">
              <td>{{ record.id }}</td>
              <td>{{ record.source }}</td>
              <td>{{ record.metadata.processed || 'no' }}</td>
            </tr>
          </tbody>
        </table>
      </details>
    </div>
  </div>
</template>

<style scoped>
.container {
  max-width: 1000px;
  margin: 0 auto;
  padding: 20px;
  font-family: system-ui, sans-serif;
}

.card {
  background: #fafafa;
  border: 1px solid #ddd;
  border-radius: 8px;
  padding: 20px;
  margin-bottom: 20px;
}

.card h2 {
  margin-top: 0;
  color: #333;
}

.health-status {
  padding: 10px;
  border-radius: 4px;
  margin-top: 10px;
}

.health-status.healthy {
  background: #d4edda;
  color: #155724;
  border: 1px solid #c3e6cb;
}

.error {
  color: #721c24;
  background: #f8d7da;
  border: 1px solid #f5c6cb;
  padding: 10px;
  border-radius: 4px;
  margin-top: 10px;
}

.record-form {
  display: flex;
  gap: 10px;
  flex-wrap: wrap;
  margin-bottom: 20px;
  align-items: flex-end;
}

.record-form input,
.record-form textarea {
  padding: 8px;
  border: 1px solid #ccc;
  border-radius: 4px;
}

button {
  padding: 8px 16px;
  border: 1px solid #ccc;
  background: #fff;
  border-radius: 4px;
  cursor: pointer;
}

button:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

button.primary {
  background: #007bff;
  color: white;
  border-color: #007bff;
}

button.primary:hover:not(:disabled) {
  background: #0056b3;
}

table {
  width: 100%;
  border-collapse: collapse;
  margin-top: 10px;
}

th, td {
  padding: 8px;
  text-align: left;
  border-bottom: 1px solid #ddd;
}

th {
  background: #f5f5f5;
}

pre {
  margin: 0;
  font-size: 12px;
  background: #f5f5f5;
  padding: 4px;
  border-radius: 3px;
  max-height: 100px;
  overflow: auto;
}

.stats {
  display: flex;
  gap: 20px;
  margin: 10px 0;
  padding: 10px;
  background: #f0f0f0;
  border-radius: 4px;
}

.stats .success {
  color: #28a745;
  font-weight: bold;
}

.stats .error {
  color: #dc3545;
  font-weight: bold;
}

.errors {
  color: #dc3545;
  margin-top: 10px;
}

details {
  margin-top: 20px;
}

summary {
  cursor: pointer;
  font-weight: bold;
  color: #007bff;
}
</style>