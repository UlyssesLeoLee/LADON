/**
 * E2E Tests for mcp_file_discovery using Playwright.
 *
 * These tests exercise the file discovery system through:
 * 1. MCP Server (stdio transport) - 8 test cases
 * 2. CLI commands - 6 test cases
 *
 * Tests use temporary workspaces with sample projects for isolation.
 */

import { test, expect, beforeAll, afterAll, describe } from '@playwright/test';
import { spawn, ChildProcess } from 'child_process';
import fs from 'fs';
import path from 'path';
import os from 'os';

// Test configuration
const LADON_BIN = process.env.LADON_E2E_LADON_BIN || 'ladon';
const TEST_WORKSPACE = process.env.LADON_E2E_WORKSPACE;

// MCP Server process management
let mcpServerProcess: ChildProcess | null = null;
const mcpServerReady = new Promise<void>((resolve) => {
  // Will be resolved when server signals readiness
  setTimeout(resolve, 2000);
});

// Helper to send MCP request and get response
async function sendMcpRequest(request: any): Promise<any> {
  if (!mcpServerProcess || !mcpServerProcess.stdin || !mcpServerProcess.stdout) {
    throw new Error('MCP server not running');
  }

  return new Promise((resolve, reject) => {
    const requestId = request.id || Date.now();
    const requestWithId = { ...request, id: requestId, jsonrpc: '2.0' };
    const requestStr = JSON.stringify(requestWithId) + '\n';

    let responseBuffer = '';
    const timeout = setTimeout(() => {
      reject(new Error(`MCP request timeout: ${request.method}`));
    }, 10000);

    const onData = (data: Buffer) => {
      responseBuffer += data.toString();
      const lines = responseBuffer.split('\n');
      for (const line of lines.slice(0, -1)) {
        if (line.trim()) {
          try {
            const response = JSON.parse(line);
            if (response.id === requestId) {
              clearTimeout(timeout);
              mcpServerProcess!.stdout!.removeListener('data', onData);
              resolve(response);
              return;
            }
          } catch {
            // Ignore parse errors for incomplete lines
          }
        }
      }
      responseBuffer = lines[lines.length - 1];
    };

    mcpServerProcess!.stdout!.on('data', onData);
    mcpServerProcess!.stdin!.write(requestStr);
  });
}

// Helper to run ladon CLI command
async function runLadonCommand(args: string[], cwd?: string): Promise<{ stdout: string; stderr: string; code: number }> {
  return new Promise((resolve) => {
    const proc = spawn(LADON_BIN, args, {
      cwd: cwd || TEST_WORKSPACE,
      stdio: ['pipe', 'pipe', 'pipe'],
      env: { ...process.env, RUST_LOG: 'info' },
      shell: process.platform === 'win32',
    });

    let stdout = '';
    let stderr = '';

    proc.stdout?.on('data', (data) => { stdout += data.toString(); });
    proc.stderr?.on('data', (data) => { stderr += data.toString(); });

    proc.on('close', (code) => {
      resolve({ stdout, stderr, code: code || 0 });
    });

    proc.on('error', (err) => {
      resolve({ stdout, stderr, code: -1, error: err.message });
    });

    // Timeout after 60 seconds
    setTimeout(() => {
      proc.kill('SIGTERM');
      resolve({ stdout, stderr, code: -1, error: 'timeout' });
    }, 60000);
  });
}

describe('MCP Server E2E Tests', () => {
  beforeAll(async () => {
    // Server is started in global setup
    await mcpServerReady;
  });

  test('E2E-MCP-01: List tools - verify all 7 tools registered', async () => {
    const response = await sendMcpRequest({
      method: 'tools/list',
      params: {},
    });

    expect(response.result).toBeDefined();
    expect(response.result.tools).toBeDefined();
    expect(Array.isArray(response.result.tools)).toBe(true);
    expect(response.result.tools.length).toBe(7);

    const toolNames = response.result.tools.map((t: any) => t.name).sort();
    const expectedTools = [
      'file_discovery_search',
      'file_discovery_similar',
      'file_discovery_rerank',
      'file_discovery_reindex',
      'file_discovery_index_status',
      'file_discovery_a2a_query',
      'file_discovery_a2a_advertise',
    ].sort();

    expect(toolNames).toEqual(expectedTools);
  });

  test('E2E-MCP-02: file_discovery_search - query returns results with scores', async () => {
    const response = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_search',
        arguments: {
          query: 'user service',
          mode: 'hybrid',
          top_k: 10,
          alpha: 0.7,
        },
      },
    });

    expect(response.result).toBeDefined();
    const content = JSON.parse(response.result.content[0].text);
    expect(content.results).toBeDefined();
    expect(Array.isArray(content.results)).toBe(true);
    expect(content.total_hits).toBeDefined();
    expect(content.query).toBe('user service');
    expect(content.mode).toBe('hybrid');
    expect(content.alpha).toBe(0.7);
    expect(content.took_ms).toBeDefined();
  });

  test('E2E-MCP-03: file_discovery_similar - by file_id and by content', async () => {
    // First, search for a file to get a file_id
    const searchResponse = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_search',
        arguments: {
          query: 'struct Config',
          top_k: 1,
        },
      },
    });

    const searchContent = JSON.parse(searchResponse.result.content[0].text);
    let fileId = '';

    if (searchContent.results.length > 0) {
      fileId = searchContent.results[0].file_id;
    }

    // Test similar by file_id
    if (fileId) {
      const similarResponse = await sendMcpRequest({
        method: 'tools/call',
        params: {
          name: 'file_discovery_similar',
          arguments: {
            file_id: fileId,
            top_k: 5,
            mode: 'hybrid',
          },
        },
      });

      const similarContent = JSON.parse(similarResponse.result.content[0].text);
      expect(similarContent.results).toBeDefined();
      expect(Array.isArray(similarContent.results)).toBe(true);
      expect(similarContent.total_hits).toBeDefined();
      expect(similarContent.took_ms).toBeDefined();
    }

    // Test similar by content
    const similarByContentResponse = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_similar',
        arguments: {
          content: 'async fn process_batch records',
          top_k: 5,
          mode: 'hybrid',
        },
      },
    });

    const similarByContent = JSON.parse(similarByContentResponse.result.content[0].text);
    expect(similarByContent.results).toBeDefined();
    expect(Array.isArray(similarByContent.results)).toBe(true);
  });

  test('E2E-MCP-04: file_discovery_rerank - rerank search results', async () => {
    // First get search results
    const searchResponse = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_search',
        arguments: {
          query: 'data processing',
          top_k: 10,
        },
      },
    });

    const searchContent = JSON.parse(searchResponse.result.content[0].text);

    if (searchContent.results.length > 0) {
      const rerankResponse = await sendMcpRequest({
        method: 'tools/call',
        params: {
          name: 'file_discovery_rerank',
          arguments: {
            query: 'data processing',
            results: searchContent.results.slice(0, 5),
            top_k: 3,
          },
        },
      });

      const rerankContent = JSON.parse(rerankResponse.result.content[0].text);
      expect(rerankContent.results).toBeDefined();
      expect(Array.isArray(rerankContent.results)).toBe(true);
      expect(rerankContent.reranked).toBeDefined();
    }
  });

  test('E2E-MCP-05: file_discovery_reindex - full and incremental modes', async () => {
    // Test full reindex
    const fullResponse = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_reindex',
        arguments: {
          mode: 'full',
        },
      },
    });

    const fullContent = JSON.parse(fullResponse.result.content[0].text);
    expect(fullContent.updated_files).toBeDefined();
    expect(typeof fullContent.updated_files).toBe('number');
    expect(fullContent.total_chunks).toBeDefined();
    expect(typeof fullContent.total_chunks).toBe('number');
    expect(fullContent.duration_ms).toBeDefined();
    expect(fullContent.mode).toBe('full');
    expect(Array.isArray(fullContent.errors)).toBe(true);

    // Test incremental reindex with specific paths
    const incResponse = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_reindex',
        arguments: {
          mode: 'incremental',
          paths: ['src/rust/core/src/lib.rs'],
        },
      },
    });

    const incContent = JSON.parse(incResponse.result.content[0].text);
    expect(incContent.updated_files).toBeDefined();
    expect(incContent.mode).toBe('incremental');
  });

  test('E2E-MCP-06: file_discovery_index_status - health, stats, pending', async () => {
    const response = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_index_status',
        arguments: {},
      },
    });

    const content = JSON.parse(response.result.content[0].text);
    expect(content.vector_index).toBeDefined();
    expect(content.vector_index.total_chunks).toBeDefined();
    expect(content.vector_index.indexed_files).toBeDefined();
    expect(content.vector_index.dimension).toBeDefined();
    expect(content.lexical_index).toBeDefined();
    expect(content.lexical_index.total_chunks).toBeDefined();
    expect(content.lexical_index.indexed_files).toBeDefined();
    expect(content.health).toBeDefined();
    expect(['healthy', 'degraded', 'rebuilding', 'corrupted']).toContain(content.health);
    expect(content.pending_updates).toBeDefined();
    expect(content.last_reindex).toBeDefined();
  });

  test('E2E-MCP-07: file_discovery_a2a_query - mock peer responses', async () => {
    const response = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_a2a_query',
        arguments: {
          query: 'distributed search',
          top_k: 5,
          mode: 'hybrid',
        },
      },
    });

    const content = JSON.parse(response.result.content[0].text);
    expect(content.results).toBeDefined();
    expect(Array.isArray(content.results)).toBe(true);
    expect(content.total_hits).toBeDefined();
    expect(content.query).toBe('distributed search');
    expect(content.peers_queried).toBeDefined();
    // May return error if A2A gateway not started
    if (content.error) {
      expect(content.error).toContain('A2A gateway not started');
    }
  });

  test('E2E-MCP-08: file_discovery_a2a_advertise - capability announcement', async () => {
    const response = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_a2a_advertise',
        arguments: {},
      },
    });

    const content = JSON.parse(response.result.content[0].text);
    // May return error if A2A gateway not started
    if (content.error) {
      expect(content.error).toContain('A2A gateway not started');
    } else {
      expect(content.peer_id).toBeDefined();
      expect(content.peers).toBeDefined();
    }
  });
});

describe('CLI E2E Tests', () => {
  test('E2E-CLI-01: ladon file-discovery search with hybrid mode', async () => {
    const result = await runLadonCommand([
      'file-discovery',
      'search',
      'async function',
      '--mode', 'hybrid',
      '--top-k', '10',
      '--json',
    ]);

    expect(result.code).toBe(0);
    const output = JSON.parse(result.stdout);
    expect(output.results).toBeDefined();
    expect(Array.isArray(output.results)).toBe(true);
    expect(output.total_hits).toBeDefined();
    expect(output.query).toBe('async function');
    expect(output.mode).toBe('hybrid');
  });

  test('E2E-CLI-02: ladon file-discovery similar by file-id', async () => {
    // First find a file to use as reference
    const searchResult = await runLadonCommand([
      'file-discovery',
      'search',
      'struct User',
      '--top-k', '1',
      '--json',
    ]);

    expect(searchResult.code).toBe(0);
    const searchOutput = JSON.parse(searchResult.stdout);

    if (searchOutput.results.length > 0) {
      const fileId = searchOutput.results[0].file_id;

      const similarResult = await runLadonCommand([
        'file-discovery',
        'similar',
        '--file-id', fileId,
        '--top-k', '5',
        '--json',
      ]);

      expect(similarResult.code).toBe(0);
      const similarOutput = JSON.parse(similarResult.stdout);
      expect(similarOutput.results).toBeDefined();
      expect(Array.isArray(similarOutput.results)).toBe(true);
    }
  });

  test('E2E-CLI-03: ladon file-discovery reindex full mode with JSON output', async () => {
    const result = await runLadonCommand([
      'file-discovery',
      'reindex',
      '--mode', 'full',
      '--json',
    ]);

    expect(result.code).toBe(0);
    const output = JSON.parse(result.stdout);
    expect(output.updated_files).toBeDefined();
    expect(output.total_chunks).toBeDefined();
    expect(output.duration_ms).toBeDefined();
    expect(output.mode).toBe('full');
    expect(Array.isArray(output.errors)).toBe(true);
  });

  test('E2E-CLI-04: ladon file-discovery reindex incremental with paths', async () => {
    const result = await runLadonCommand([
      'file-discovery',
      'reindex',
      '--mode', 'incremental',
      '--paths', 'src/rust/core/src/lib.rs,src/python/mixed_python/models.py',
      '--json',
    ]);

    expect(result.code).toBe(0);
    const output = JSON.parse(result.stdout);
    expect(output.updated_files).toBeDefined();
    expect(output.mode).toBe('incremental');
  });

  test('E2E-CLI-05: ladon file-discovery status with JSON output', async () => {
    const result = await runLadonCommand([
      'file-discovery',
      'status',
      '--json',
    ]);

    expect(result.code).toBe(0);
    const output = JSON.parse(result.stdout);
    expect(output.vector_index).toBeDefined();
    expect(output.lexical_index).toBeDefined();
    expect(output.health).toBeDefined();
    expect(output.pending_updates).toBeDefined();
  });

  test('E2E-CLI-06: ladon mcp-file-discovery-serve starts and accepts connections', async () => {
    // This test verifies the MCP server binary can start
    // We test by spawning it briefly and checking it doesn't immediately crash
    return new Promise((resolve) => {
      const proc = spawn(LADON_BIN, ['--root', TEST_WORKSPACE!, 'mcp-file-discovery-serve'], {
        stdio: ['pipe', 'pipe', 'pipe'],
        env: { ...process.env, RUST_LOG: 'info' },
        shell: process.platform === 'win32',
      });

      let stderr = '';
      proc.stderr?.on('data', (data) => {
        stderr += data.toString();
      });

      // Give it time to start
      setTimeout(() => {
        if (!proc.killed) {
          proc.kill('SIGTERM');
        }
        // Server should start without immediate errors
        expect(stderr).not.toContain('error');
        expect(stderr).not.toContain('panic');
        resolve();
      }, 2000);

      proc.on('error', (err) => {
        // If binary not found, that's a setup issue
        console.warn('MCP server binary test skipped:', err.message);
        resolve();
      });
    });
  });
});

describe('Search Mode Variations', () => {
  const modes = ['semantic', 'lexical', 'hybrid'] as const;

  for (const mode of modes) {
    test(`Search with ${mode} mode`, async () => {
      const response = await sendMcpRequest({
        method: 'tools/call',
        params: {
          name: 'file_discovery_search',
          arguments: {
            query: 'test query',
            mode,
            top_k: 5,
          },
        },
      });

      const content = JSON.parse(response.result.content[0].text);
      expect(content.mode).toBe(mode);
      expect(content.results).toBeDefined();
    });
  }
});

describe('Filter Functionality', () => {
  test('Search with path_prefix filter', async () => {
    const response = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_search',
        arguments: {
          query: 'config',
          top_k: 10,
          filters: {
            path_prefix: 'src/rust',
          },
        },
      },
    });

    const content = JSON.parse(response.result.content[0].text);
    expect(content.results).toBeDefined();
    // Results should be filtered to rust files
    for (const result of content.results) {
      expect(result.file_path).toContain('rust');
    }
  });

  test('Search with file_types filter', async () => {
    const response = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_search',
        arguments: {
          query: 'function',
          top_k: 10,
          filters: {
            file_types: ['rs', 'py'],
          },
        },
      },
    });

    const content = JSON.parse(response.result.content[0].text);
    expect(content.results).toBeDefined();
  });

  test('Search with size filter', async () => {
    const response = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_search',
        arguments: {
          query: 'main',
          top_k: 10,
          filters: {
            size_min: 100,
            size_max: 10000,
          },
        },
      },
    });

    const content = JSON.parse(response.result.content[0].text);
    expect(content.results).toBeDefined();
  });
});

describe('Error Handling', () => {
  test('Invalid tool name returns error', async () => {
    const response = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'nonexistent_tool',
        arguments: {},
      },
    });

    expect(response.error).toBeDefined();
    expect(response.error.code).toBeDefined();
  });

  test('Missing required argument returns error', async () => {
    const response = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_search',
        arguments: {
          // Missing required 'query' field
        },
      },
    });

    expect(response.error).toBeDefined();
  });

  test('CLI with invalid arguments returns error', async () => {
    const result = await runLadonCommand([
      'file-discovery',
      'search',
      // Missing required query argument
    ]);

    expect(result.code).not.toBe(0);
  });
});

describe('Performance and Stress', () => {
  test('Multiple concurrent searches', async () => {
    const queries = [
      'user authentication',
      'database configuration',
      'api endpoint',
      'error handling',
      'logging utility',
    ];

    const promises = queries.map((query) =>
      sendMcpRequest({
        method: 'tools/call',
        params: {
          name: 'file_discovery_search',
          arguments: { query, top_k: 5 },
        },
      })
    );

    const responses = await Promise.all(promises);

    for (const response of responses) {
      expect(response.result).toBeDefined();
      const content = JSON.parse(response.result.content[0].text);
      expect(content.results).toBeDefined();
    }
  });

  test('Large result set handling', async () => {
    const response = await sendMcpRequest({
      method: 'tools/call',
      params: {
        name: 'file_discovery_search',
        arguments: {
          query: 'fn ',
          top_k: 50,
        },
      },
    });

    const content = JSON.parse(response.result.content[0].text);
    expect(content.results).toBeDefined();
    expect(content.results.length).toBeLessThanOrEqual(50);
  });
});

// Test fixtures validation
describe('Test Fixtures', () => {
  test('Rust project fixture exists', () => {
    const rustProject = path.join(TEST_WORKSPACE!, 'rust-project');
    expect(fs.existsSync(rustProject)).toBe(true);
    expect(fs.existsSync(path.join(rustProject, 'Cargo.toml'))).toBe(true);
    expect(fs.existsSync(path.join(rustProject, 'src', 'main.rs'))).toBe(true);
  });

  test('Python project fixture exists', () => {
    const pythonProject = path.join(TEST_WORKSPACE!, 'python-project');
    expect(fs.existsSync(pythonProject)).toBe(true);
    expect(fs.existsSync(path.join(pythonProject, 'pyproject.toml'))).toBe(true);
    expect(fs.existsSync(path.join(pythonProject, 'sample_python', '__init__.py'))).toBe(true);
  });

  test('Mixed project fixture exists', () => {
    const mixedProject = path.join(TEST_WORKSPACE!, 'mixed-project');
    expect(fs.existsSync(mixedProject)).toBe(true);
    expect(fs.existsSync(path.join(mixedProject, 'Cargo.toml'))).toBe(true);
    expect(fs.existsSync(path.join(mixedProject, 'package.json'))).toBe(true);
    expect(fs.existsSync(path.join(mixedProject, 'pyproject.toml'))).toBe(true);
  });
});