import { FullConfig } from '@playwright/test';
import { spawn, ChildProcess } from 'child_process';
import fs from 'fs';
import path from 'path';
import os from 'os';

let mcpServerProcess: ChildProcess | null = null;
let testWorkspace: string | null = null;

/**
 * Global setup for E2E tests:
 * 1. Creates a temporary workspace with sample projects
 * 2. Builds the ladon binary if not already built
 * 3. Starts the MCP server for file discovery
 */
export default async function globalSetup(config: FullConfig) {
  console.log('[GlobalSetup] Starting E2E test environment setup...');

  // 1. Create temporary workspace with fixtures
  testWorkspace = fs.mkdtempSync(path.join(os.tmpdir(), 'ladon-e2e-'));
  console.log(`[GlobalSetup] Created test workspace: ${testWorkspace}`);

  // Copy fixtures to temp workspace
  const fixturesDir = path.join(__dirname, 'fixtures');
  if (fs.existsSync(fixturesDir)) {
    copyRecursive(fixturesDir, testWorkspace);
    console.log('[GlobalSetup] Copied fixtures to workspace');
  }

  // Set environment variable for tests to use
  process.env.LADON_E2E_WORKSPACE = testWorkspace;
  process.env.LADON_E2E_LADON_BIN = getLadonBinaryPath();

  // 2. Ensure ladon binary is built
  await ensureLadonBuilt();

  // 3. Start MCP server for file discovery
  mcpServerProcess = await startMcpServer(testWorkspace);
  console.log('[GlobalSetup] MCP server started');

  // Give server time to initialize
  await new Promise(resolve => setTimeout(resolve, 2000));

  console.log('[GlobalSetup] Setup complete');
}

function copyRecursive(src: string, dest: string) {
  const entries = fs.readdirSync(src, { withFileTypes: true });
  fs.mkdirSync(dest, { recursive: true });
  for (const entry of entries) {
    const srcPath = path.join(src, entry.name);
    const destPath = path.join(dest, entry.name);
    if (entry.isDirectory()) {
      copyRecursive(srcPath, destPath);
    } else {
      fs.copyFileSync(srcPath, destPath);
    }
  }
}

function getLadonBinaryPath(): string {
  // Try release build first, then debug
  const candidates = [
    path.join(process.cwd(), '..', '..', 'target', 'release', 'ladon.exe'),
    path.join(process.cwd(), '..', '..', 'target', 'debug', 'ladon.exe'),
    path.join(process.cwd(), '..', '..', 'target', 'release', 'ladon'),
    path.join(process.cwd(), '..', '..', 'target', 'debug', 'ladon'),
  ];

  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) {
      return candidate;
    }
  }

  // Fallback - assume it's in PATH
  return 'ladon';
}

async function ensureLadonBuilt(): Promise<void> {
  const binaryPath = getLadonBinaryPath();
  if (fs.existsSync(binaryPath)) {
    console.log(`[GlobalSetup] Using ladon binary at: ${binaryPath}`);
    return;
  }

  console.log('[GlobalSetup] Building ladon binary...');
  await runCommand('cargo', ['build', '--release', '--bin', 'ladon'], {
    cwd: path.join(process.cwd(), '..', '..'),
    timeout: 300000, // 5 minutes
  });
  console.log('[GlobalSetup] Build complete');
}

function startMcpServer(workspace: string): Promise<ChildProcess> {
  return new Promise((resolve, reject) => {
    const ladonBin = getLadonBinaryPath();
    const server = spawn(ladonBin, ['--root', workspace, 'mcp-file-discovery-serve'], {
      stdio: ['pipe', 'pipe', 'pipe'],
      env: { ...process.env, RUST_LOG: 'info' },
    });

    let stderr = '';
    server.stderr?.on('data', (data) => {
      stderr += data.toString();
      if (stderr.includes('mcp-file-discovery tool=') || stderr.includes('Server started')) {
        console.log('[MCP Server]', data.toString().trim());
      }
    });

    server.on('error', (err) => {
      reject(err);
    });

    server.on('exit', (code, signal) => {
      if (code !== 0 && code !== null) {
        console.error(`[MCP Server] Exited with code ${code}, signal ${signal}`);
        console.error(`[MCP Server] Stderr: ${stderr}`);
      }
    });

    // Wait a bit for server to start
    setTimeout(() => {
      if (!server.killed) {
        resolve(server);
      } else {
        reject(new Error('MCP server failed to start'));
      }
    }, 1000);
  });
}

function runCommand(cmd: string, args: string[], options: { cwd?: string; timeout?: number } = {}): Promise<void> {
  return new Promise((resolve, reject) => {
    const proc = spawn(cmd, args, {
      cwd: options.cwd || process.cwd(),
      stdio: 'inherit',
      shell: process.platform === 'win32',
    });

    const timeout = setTimeout(() => {
      proc.kill('SIGTERM');
      reject(new Error(`Command timed out after ${options.timeout}ms`));
    }, options.timeout || 60000);

    proc.on('close', (code) => {
      clearTimeout(timeout);
      if (code === 0) {
        resolve();
      } else {
        reject(new Error(`Command failed with exit code ${code}`));
      }
    });

    proc.on('error', (err) => {
      clearTimeout(timeout);
      reject(err);
    });
  });
}