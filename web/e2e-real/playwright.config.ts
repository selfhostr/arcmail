// Les essais sur le vrai serveur : une instance jetable de `dev/demo`, sans msw (docs/demo.md). `… pnpm
// e2e:real` les lance sur la machine de build, captures dans shots/reel-*.png.
import { defineConfig, devices } from '@playwright/test';

const common = {
  viewport: { width: 1440, height: 900 },
  deviceScaleFactor: 1,
  locale: 'fr-CH',
  timezoneId: 'Europe/Zurich',
  colorScheme: 'dark',
  reducedMotion: 'reduce',
} as const;

const engines = [
  // Le navigateur complet : le mode sans écran réduit n'a pas de lecteur de PDF.
  { name: 'chromium', use: { ...devices['Desktop Chrome'], channel: 'chromium', ...common } },
  { name: 'webkit', use: { ...devices['Desktop Safari'], ...common } },
  {
    name: 'firefox',
    use: {
      ...devices['Desktop Firefox'],
      ...common,
      // Comme un Firefox installé : son lecteur de PDF, éteint par Playwright. Sans les icônes de page, qu'il
      // demande aussi pour le corps d'un mail ouvert seul, où la CSP les refuse en erreur de console.
      launchOptions: { firefoxUserPrefs: { 'pdfjs.disabled': false, 'browser.chrome.site_icons': false } },
    },
  },
];

// Les essais modifient les données : un seul moteur à la fois, sauf demande expresse (`all`).
const asked = process.env.ARCMAIL_BROWSER ?? 'chromium';
const projects = engines.filter((e) => asked === 'all' || e.name === asked);
if (projects.length === 0) throw new Error(`ARCMAIL_BROWSER inconnu : ${asked}`);

export default defineConfig({
  testDir: '.',
  outputDir: '../test-results/reel',
  reporter: 'list',
  workers: 1,
  // La machine de build est partagée : pendant qu'elle compile, la connexion (argon2) dépasse les 5 s par défaut.
  // Seule l'attente change, pas ce qui est attendu.
  timeout: 90_000,
  expect: { timeout: 20_000 },
  projects,
});
