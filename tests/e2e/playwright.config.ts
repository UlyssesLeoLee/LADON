import { defineConfig, devices } from '@playwright/test';
import path from 'path';

/**
 * Playwright configuration for mcp_file_discovery E2E tests.
 * Tests exercise the MCP server (stdio transport) and ladon CLI.
 */
export default defineConfig({
  testDir: './',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 2 : 0,
  workers: process.env.CI ? 1 : undefined,
  reporter: [
    ['html', { outputFolder: 'playwright-report', open: 'never' }],
    ['json', { outputFile: 'test-results.json' }],
    ['junit', { outputFile: 'test-results.xml' }],
  ],
  timeout: 10 * 60 * 1000, // 10 minutes per test
  expect: {
    timeout: 30 * 1000,
  },
  use: {
    trace: 'on-first-retry',
    screenshot: 'only-on-failure',
    video: 'retain-on-failure',
  },
  projects: [
    {
      name: 'chromium',
      use: { ...devices['Desktop Chrome'] },
    },
    {
      name: 'firefox',
      use: { ...devices['Desktop Firefox'] },
    },
    {
      name: 'webkit',
      use: { ...devices['Desktop Safari'] },
    },
    // Windows-specific browsers
    {
      name: 'edge',
      use: { ...devices['Desktop Edge'] },
    },
  ],
  // Global setup/teardown for MCP server and CLI
  globalSetup: require.resolve('./global-setup.ts'),
  globalTeardown: require.resolve('./global-teardown.ts'),
  // Test fixtures for isolated workspaces
  snapshotDir: './__snapshots__',
  outputDir: './test-output',
});