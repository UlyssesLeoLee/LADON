import { FullConfig } from '@playwright/test';
import fs from 'fs';
import path from 'path';
import os from 'os';

let mcpServerProcess: any = null;

/**
 * Global teardown for E2E tests:
 * 1. Stops the MCP server
 * 2. Cleans up temporary workspace
 */
export default async function globalTeardown(config: FullConfig) {
  console.log('[GlobalTeardown] Cleaning up E2E test environment...');

  // 1. Stop MCP server
  if (mcpServerProcess && !mcpServerProcess.killed) {
    console.log('[GlobalTeardown] Stopping MCP server...');
    mcpServerProcess.kill('SIGTERM');

    // Wait for graceful shutdown
    await new Promise(resolve => setTimeout(resolve, 1000));

    if (!mcpServerProcess.killed) {
      mcpServerProcess.kill('SIGKILL');
    }
    console.log('[GlobalTeardown] MCP server stopped');
  }

  // 2. Clean up temporary workspace
  const testWorkspace = process.env.LADON_E2E_WORKSPACE;
  if (testWorkspace && fs.existsSync(testWorkspace)) {
    try {
      fs.rmSync(testWorkspace, { recursive: true, force: true });
      console.log(`[GlobalTeardown] Removed test workspace: ${testWorkspace}`);
    } catch (err) {
      console.warn(`[GlobalTeardown] Failed to remove workspace: ${err}`);
    }
  }

  console.log('[GlobalTeardown] Cleanup complete');
}