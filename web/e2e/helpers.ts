// Ce que les essais partagent : la connexion au faux serveur, et les captures dans les deux thèmes et les deux
// tailles d'écran.
import { expect, type Page } from '@playwright/test';

// La VM est partagée : `pnpm shots` donne à chaque copie de travail sa paire de ports.
export const BASE_PORT = Number(process.env.ARCMAIL_SHOTS_PORT ?? 21488);
export const PORTS = { mail: BASE_PORT, admin: BASE_PORT + 1 } as const;
export const APPS = {
  mail: `http://127.0.0.1:${PORTS.mail}`,
  admin: `http://127.0.0.1:${PORTS.admin}`,
} as const;
export const THEMES = ['dark', 'light'] as const;
export const SIZES = [
  { width: 1440, height: 900 },
  { width: 1920, height: 1080 },
] as const;

/** Le thème choisi avant le premier affichage, comme un réglage déjà enregistré. */
export async function useTheme(page: Page, theme: (typeof THEMES)[number]) {
  await page.emulateMedia({ colorScheme: theme });
  await page.addInitScript((value) => localStorage.setItem('arcmail.theme', value), theme);
}

export async function signIn(page: Page, app: keyof typeof APPS, path = '/', user = 'admin') {
  await page.goto(`${APPS[app]}${path}`);
  await page.getByLabel('Identifiant').fill(user);
  await page.getByLabel('Mot de passe', { exact: true }).fill('arcmail-demo');
  await page.getByRole('button', { name: 'Se connecter' }).click();
  // La consultation a sa colonne de gauche, l'administration sa barre en haut.
  await expect(page.getByRole(app === 'mail' ? 'complementary' : 'banner')).toBeVisible();
}

/** `shots/<nom>-<thème>-<largeur>.png`, la page courante aux deux tailles. */
export async function shot(page: Page, name: string, theme: string) {
  for (const size of SIZES) {
    await page.setViewportSize(size);
    await page.evaluate(() => document.fonts.ready);
    await page.screenshot({ path: `shots/${name}-${theme}-${size.width}.png` });
  }
  await page.setViewportSize(SIZES[0]);
}
