// La navigation, la liste et la recherche sur le faux serveur, en sombre et en clair, aux deux tailles.
import { expect, type Page, test } from '@playwright/test';
import { APPS, shot, signIn, THEMES, useTheme } from './helpers.ts';

const T = 'b1f0c2a4-0000-4000-8000-000000000001';
const links = (page: Page) => page.getByRole('region', { name: 'Liste des messages' }).getByRole('link');
const picks = (page: Page) =>
  page.getByRole('region', { name: 'Liste des messages' }).getByRole('button', { name: /^Sélectionner/ });

async function go(page: Page, path: string) {
  await page.goto(`${APPS.mail}${path}`);
  await expect(page.getByRole('complementary')).toBeVisible();
}

for (const theme of THEMES) {
  test(`liste, sélection et export, ${theme}`, async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await useTheme(page, theme);
    await signIn(page, 'mail');
    await expect(page).toHaveURL(new RegExp(`/t/${T}/archives/1/folders/1$`));
    await expect(links(page).first()).toBeVisible();
    await expect(page.getByText('Tous les messages')).toHaveCount(0);
    await shot(page, `liste-arrivee-${theme}`, theme);
    await go(page, `/t/${T}/archives/1/folders/1`);
    await expect(links(page).first()).toBeVisible();
    await shot(page, `liste-dossier-${theme}`, theme);
    await picks(page).nth(1).click();
    await picks(page)
      .nth(4)
      .click({ modifiers: ['Shift'] });
    await expect(page.getByRole('toolbar', { name: 'Actions sur la sélection' })).toContainText(
      /\d+ sélectionnés/,
    );
    await page.getByRole('button', { name: 'Exporter', exact: true }).click();
    await shot(page, `liste-selection-${theme}`, theme);
    const download = page.waitForEvent('download');
    await page.getByRole('menuitem', { name: 'Exporter en MBOX' }).click();
    expect((await download).suggestedFilename()).toBe('export-arcmail.zip');
    await expect(page.getByText(/téléchargé/)).toBeVisible();
    await shot(page, `liste-export-${theme}`, theme);
    await page
      .getByRole('link', { name: /^Envoyés/ })
      .first()
      .hover();
    await page.getByRole('button', { name: 'Actions du dossier Envoyés' }).first().click();
    await shot(page, `liste-menu-${theme}`, theme);
    expect(errors).toEqual([]);
  });

  test(`un message ouvert à côté de la liste, ${theme}`, async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await useTheme(page, theme);
    await signIn(page, 'mail');
    await links(page).first().click();
    await expect(page).toHaveURL(/\?m=\d+/);
    await expect(
      page.getByRole('region', { name: 'Lecture' }).getByRole('heading', { level: 2 }),
    ).toBeVisible();
    await expect
      .poll(async () => (await page.locator('iframe[title="Corps du message"]').boundingBox())?.height ?? 0)
      .toBeGreaterThan(20);
    await shot(page, `liste-lecture-${theme}`, theme);
    // Échap referme le message ; la liste reste.
    await page.keyboard.press('Escape');
    await expect(page).not.toHaveURL(/\?m=/);
    expect(errors).toEqual([]);
  });

  test(`recherche, ${theme}`, async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await useTheme(page, theme);
    await signIn(page, 'mail');
    await page.getByRole('complementary').getByRole('button', { name: 'Rechercher', exact: true }).click();
    await expect(page.getByRole('searchbox')).toBeFocused();
    await shot(page, `recherche-vide-${theme}`, theme);
    await page.getByRole('searchbox').fill('facture');
    await expect(page.getByText(/\d résultats?$/)).toBeVisible();
    await shot(page, `recherche-resultats-${theme}`, theme);
    await page.getByRole('button', { name: /^Filtres/ }).click();
    await page.getByRole('checkbox', { name: 'Avec pièce jointe' }).check();
    await expect(page).toHaveURL(/att=1/);
    await shot(page, `recherche-filtres-${theme}`, theme);
    await page.keyboard.press('Escape');
    await go(page, `/t/${T}/search?q=zzzz&volume=retard`);
    await expect(page.getByText(/manquent peut-être/)).toBeVisible();
    await shot(page, `recherche-retard-${theme}`, theme);
    expect(errors).toEqual([]);
  });

  test(`2 000 messages et long arbre, ${theme}`, async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await useTheme(page, theme);
    await signIn(page, 'mail', '/?volume=grand');
    await go(page, `/t/${T}/archives/1/folders/1`);
    await expect(links(page).first()).toBeVisible();
    await shot(page, `volume-${theme}`, theme);
    // Loin dans la liste : les pages se suivent, et seules les lignes visibles sont dans la page.
    const scroller = page.locator('[data-list-scroll]');
    for (let i = 0; i < 30; i += 1) {
      await scroller.evaluate((el) => el.scrollTo(0, el.scrollHeight));
      await page.waitForTimeout(150);
    }
    expect(await scroller.evaluate((el) => el.scrollHeight)).toBeGreaterThan(100_000);
    expect(await links(page).count()).toBeLessThan(60);
    await shot(page, `volume-fin-${theme}`, theme);
    await page.keyboard.press('Control+b');
    await page.screenshot({ path: `shots/liste-repliee-${theme}-1440.png` });
    expect(errors).toEqual([]);
  });
}

test('états : chargement, erreur, vide', async ({ page }) => {
  await signIn(page, 'mail');
  await go(page, `/t/${T}/archives/1/folders/1?mock=slow`);
  await page.waitForTimeout(600);
  await page.screenshot({ path: 'shots/liste-chargement-dark-1440.png' });
  await go(page, `/t/${T}?mock=error`);
  await expect(page.getByRole('alert').first()).toBeVisible({ timeout: 15_000 });
  await page.screenshot({ path: 'shots/liste-erreur-dark-1440.png' });
  await go(page, `/t/${T}/archives/1/folders/1?mock=empty`);
  await expect(page.getByText('Aucun message', { exact: true })).toBeVisible();
  await page.screenshot({ path: 'shots/liste-vide-dark-1440.png' });
  await go(page, `/t/${T}?mock=empty`);
  await expect(page.getByRole('heading', { level: 1, name: 'Aucun compte' })).toBeVisible();
  await page.screenshot({ path: 'shots/liste-sans-compte-dark-1440.png' });
  await go(page, `/t/${T}?mock=`);
});

test('huit mails d’une même conversation donnent huit lignes', async ({ page }) => {
  await signIn(page, 'mail');
  await page.setViewportSize({ width: 1440, height: 2400 });
  const rows = links(page).and(page.getByRole('link', { name: /Calendrier des travaux et facture/ }));
  await expect(rows).toHaveCount(8);
  await expect(page.getByRole('button', { name: /^Conversation de/ })).toHaveCount(0);
  await rows.nth(3).click();
  await expect(page.getByRole('region', { name: 'Lecture' }).getByRole('article')).toHaveCount(1);
  // Fermé, le focus revient à sa ligne.
  await page.getByRole('region', { name: 'Lecture' }).getByRole('button', { name: 'Imprimer' }).focus();
  await page.keyboard.press('u');
  await expect(page).not.toHaveURL(/\?m=/);
  await expect(rows.nth(3)).toBeFocused();
});
