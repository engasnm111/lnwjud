import { defineConfig } from '@playwright/test';

export default defineConfig({
  testDir: './e2e',
  testMatch: '**/*.e2e.ts',
  timeout: 30_000,
  globalSetup: './e2e/fixture-ports.ts',
  workers: 1,
});
