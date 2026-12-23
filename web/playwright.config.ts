// Les essais sur le faux serveur : les deux applications en mode `mock`. `pnpm shots` écrit dans shots/.
import { defineConfig, devices } from '@playwright/test';
import { PORTS } from './e2e/helpers.ts';

const app = (name: 'mail' | 'admin') => ({
  command: `pnpm --filter @arcmail/${name} build:mock && pnpm --filter @arcmail/${name} preview --mode mock --port ${PORTS[name]}`,
  url: `http://127.0.0.1:${PORTS[name]}`,
  reuseExistingServer: false,
  timeout: 180_000,
});

export default defineConfig({
  testDir: 'e2e',
  outputDir: 'test-results',
  reporter: 'list',
  workers: 2,
  use: {
    ...devices['Desktop Chrome'],
    viewport: { width: 1440, height: 900 },
    deviceScaleFactor: 1,
    locale: 'fr-CH',
    // Les champs de date natifs suivent la langue du navigateur, pas celle de la page : seul le Chromium complet
    // la prend.
    channel: 'chromium',
    launchOptions: {
      args: ['--lang=fr-CH'],
      env: { ...(process.env as Record<string, string>), LANG: 'fr_CH.UTF-8', LANGUAGE: 'fr_CH' },
    },
    timezoneId: 'Europe/Zurich',
    colorScheme: 'dark',
    reducedMotion: 'reduce',
  },
  webServer: [app('mail'), app('admin')],
});
