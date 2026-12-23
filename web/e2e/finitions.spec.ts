// La consultation à 1920x1080 et à 1280x800 : rien ne dépasse. Et les retours de session : mot de passe changé,
// déconnexion en échec, nom du profil.
import { expect, type Page, test } from '@playwright/test';
import { APPS, signIn, THEMES, useTheme } from './helpers.ts';

const SIZES = [
  { width: 1920, height: 1080 },
  { width: 1280, height: 800 },
];

/** Les éléments visibles qui sortent de la fenêtre, et la page qui défilerait. */
const overflow = (page: Page) =>
  page.evaluate(() => {
    const out: string[] = [];
    const root = document.documentElement;
    if (root.scrollWidth > innerWidth || root.scrollHeight > innerHeight) out.push('page');
    for (const el of document.querySelectorAll('button, a, input, h1, h2, [role="toolbar"], aside, main')) {
      const r = el.getBoundingClientRect();
      // Ce qui est hors d'une zone défilante ou replié ne se voit pas.
      if (!r.width || !r.height || r.top >= innerHeight || r.bottom <= 0) continue;
      if (getComputedStyle(el).visibility === 'hidden') continue;
      if (r.right > innerWidth + 1 || r.left < -1) out.push(`${el.tagName} ${el.textContent?.slice(0, 30)}`);
    }
    return out;
  });

for (const theme of THEMES) {
  test(`consultation aux deux tailles, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    await signIn(page, 'mail');
    const list = page.getByRole('region', { name: 'Liste des messages' });
    // Un mail court, douze pièces jointes, un objet très long : les cas qui débordent.
    const cases = [
      ['lecture', /Salle et devis de mardi/],
      ['pieces', /Dossier complet de la rénovation/],
      ['long', /Procès-verbal détaillé/],
    ] as const;
    for (const [name, subject] of cases) {
      await list.getByRole('link', { name: subject }).first().click();
      await expect(
        page.getByRole('region', { name: 'Lecture' }).getByRole('heading', { level: 2 }),
      ).toHaveText(subject);
      for (const size of SIZES) {
        await page.setViewportSize(size);
        await page.evaluate(() => document.fonts.ready);
        await page.screenshot({ path: `shots/finitions-${name}-${theme}-${size.width}.png` });
        expect(await overflow(page)).toEqual([]);
      }
    }
  });

  test(`déconnexion en échec, puis mot de passe changé, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    await signIn(page, 'admin');
    await expect(page.getByRole('button', { name: /admin.*Profil$/ })).toBeVisible();
    await page.goto(`${APPS.admin}/settings`);
    await expect(page.getByRole('heading', { name: 'Copie des mails' })).toBeVisible();
    await page.screenshot({ path: `shots/finitions-reglages-${theme}.png` });
    await page.goto(`${APPS.admin}/?mock=error`);
    await page.getByRole('button', { name: /Profil$/ }).click();
    await page.getByRole('menuitem', { name: 'Se déconnecter' }).click();
    await expect(page.getByText('Déconnexion impossible.', { exact: false })).toBeVisible();
    await page.screenshot({ path: `shots/finitions-deconnexion-${theme}.png` });
    await page.goto(`${APPS.admin}/?mock=`);
    await page.getByRole('button', { name: /Profil$/ }).click();
    await page.getByRole('menuitem', { name: 'Mon compte' }).click();
    await page.getByRole('button', { name: 'Changer' }).click();
    await page.getByLabel('Mot de passe actuel').fill('faux');
    await page.getByLabel('Nouveau mot de passe').fill('un-nouveau-mot-de-passe');
    await page.getByLabel('Confirmation').fill('un-nouveau-mot-de-passe');
    await page.getByRole('button', { name: 'Changer' }).last().click();
    await expect(page.getByText('Mot de passe actuel incorrect.')).toBeVisible();
    await page.getByLabel('Mot de passe actuel').fill('arcmail-demo');
    await page.getByRole('button', { name: 'Changer' }).last().click();
    await expect(page.getByText('Mot de passe changé. Reconnectez-vous.')).toBeVisible();
    await page.screenshot({ path: `shots/finitions-mot-de-passe-${theme}.png` });
  });
}
