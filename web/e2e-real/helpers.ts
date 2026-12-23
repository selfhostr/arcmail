// Ce que partagent les essais sur le vrai serveur. Chaque page est surveillée : une erreur de console, un refus
// de la CSP ou une requête vers l'extérieur font échouer l'essai, sans qu'il ait à le demander.
import { test as base, expect, type Page } from '@playwright/test';

/** L'instance visée se dit toujours : ces essais ajoutent des comptes et suppriment des archives, et celle des
 * ports par défaut peut contenir de vrais mails. */
function target(name: string): string {
  const url = process.env[name];
  if (!url) throw new Error(`${name} manque : viser une instance jetable (docs/demo.md)`);
  if (/^2149[01]$/.test(new URL(url).port)) throw new Error(`${name} : jamais l'instance principale`);
  return url;
}

export const APPS = {
  mail: target('ARCMAIL_DEMO_URL'),
  admin: target('ARCMAIL_DEMO_ADMIN_URL'),
} as const;
export type App = keyof typeof APPS;

export const PASSWORD = 'arcmail-demo';
export const ADMIN = 'admin@example.com';
export const AUDITOR = 'audit@example.com';
export const READER = 'julien.morel@cabinet.example.com';

type Watch = {
  /** Ce qui n'aurait pas dû arriver. */
  problems: string[];
  /** Un refus attendu du serveur, que le navigateur écrit dans la console : `401 /api/v1/auth/me` (`*` : un segment). */
  expected: string[];
  /** Les hôtes extérieurs que l'essai demande exprès (images distantes) : la requête est alors coupée. */
  outside: string[];
};

const matches = (pattern: string, what: string) =>
  new RegExp(`^${pattern.replaceAll('*', '[^/]+')}$`).test(what);

export const test = base.extend<{ watch: Watch }>({
  watch: [
    async ({ context, browserName }, use) => {
      const watch: Watch = { problems: [], expected: ['401 /api/v1/auth/me'], outside: [] };
      const local = Object.values(APPS).map((url) => new URL(url).origin);
      await context.exposeBinding('__cspRefused', (_source, what: string) => {
        watch.problems.push(`CSP : ${what}`);
      });
      await context.addInitScript(() => {
        document.addEventListener('securitypolicyviolation', (e) => {
          const report = (window as unknown as { __cspRefused?: (what: string) => void }).__cspRefused;
          report?.(`${e.violatedDirective} ${e.blockedURI} sur ${location.href}`);
        });
      });
      context.on('request', (request) => {
        const url = new URL(request.url());
        // Le lecteur de PDF du navigateur est une extension intégrée.
        if (['data:', 'blob:', 'chrome-extension:', 'chrome:'].includes(url.protocol)) return;
        if (!local.includes(url.origin) && !watch.outside.includes(url.hostname))
          watch.problems.push(`requête extérieure : ${request.url()}`);
      });
      context.on('console', (message) => {
        if (message.type() !== 'error') return;
        const from = message.location().url;
        const status = /status of (\d{3})/.exec(message.text())?.[1];
        if (status && from && watch.expected.some((e) => matches(e, `${status} ${new URL(from).pathname}`)))
          return;
        watch.problems.push(`console : ${message.text()} (${from})`);
      });
      context.on('weberror', (e) => {
        const { message } = e.error();
        // WebKit dit ainsi qu'une navigation (`goto` juste après la connexion) a coupé une requête en cours.
        // Pour nos serveurs seulement : une requête vers l'extérieur reste vue plus haut.
        const cut =
          browserName === 'webkit' &&
          message.endsWith('due to access control checks.') &&
          local.some((origin) => message.includes(new URL(origin).host));
        if (!cut) watch.problems.push(`exception : ${message}`);
      });
      await use(watch);
      expect(watch.problems).toEqual([]);
    },
    { auto: true },
  ],
});
export { expect };

export async function signIn(page: Page, app: App, user = ADMIN) {
  await page.goto(APPS[app]);
  await page.getByLabel('Identifiant').fill(user);
  await page.getByLabel('Mot de passe', { exact: true }).fill(PASSWORD);
  await page.getByRole('button', { name: 'Se connecter' }).click();
  // La consultation a sa colonne de gauche, l'administration sa barre en haut.
  await expect(page.getByRole(app === 'mail' ? 'complementary' : 'banner')).toBeVisible();
}

export async function signOut(page: Page) {
  await page.getByRole('button', { name: /Profil$/ }).click();
  await page.getByRole('menuitem', { name: 'Se déconnecter' }).click();
  await expect(page.getByRole('heading', { name: 'Connexion' })).toBeVisible();
}

/** Lecture de l'API avec le cookie de la page : le chemin qu'emprunte l'interface. */
export async function get<T>(page: Page, app: App, path: string): Promise<T> {
  const response = await page.request.get(`${APPS[app]}/api/v1${path}`);
  expect(response.status(), path).toBe(200);
  return (await response.json()) as T;
}

export async function search(page: Page, tenant: string, text: string) {
  const response = await page.request.post(`${APPS.mail}/api/v1/tenants/${tenant}/search`, {
    headers: { 'X-Arcmail-Client': 'web', Origin: APPS.mail },
    data: { text },
  });
  expect(response.status()).toBe(200);
  return (await response.json()) as { complete: boolean; hits: { id: number; subject: string }[] };
}

export type Me = { login: string; tenants: { id: string; name: string }[] };

/** Le client « Cabinet Aubert », celui des messages que les essais cherchent. */
export async function cabinet(page: Page, app: App = 'mail') {
  const me = await get<Me>(page, app, '/auth/me');
  const found = me.tenants.find((t) => t.name === 'Cabinet Aubert');
  expect(found, 'client de démonstration').toBeTruthy();
  return found?.id ?? '';
}

/** `shots/reel-<nom>.png`, 1440x900 ; `reel-<moteur>-<nom>.png` hors de Chromium. */
export async function shot(page: Page, name: string) {
  await page.evaluate(() => document.fonts.ready);
  const engine = test.info().project.name;
  await page.screenshot({ path: `shots/reel-${engine === 'chromium' ? '' : `${engine}-`}${name}.png` });
}
