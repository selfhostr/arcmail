// L'administration sur le faux serveur : la page Clients, ses accès et ses états, et la première installation.
import { expect, type Page, test } from '@playwright/test';
import { APPS, shot, signIn, THEMES, useTheme } from './helpers.ts';

const CABINET = 'b1f0c2a4-0000-4000-8000-000000000001';
const ATELIER = 'b1f0c2a4-0000-4000-8000-000000000002';

/** Le menu « … » d'une ligne, puis une de ses actions. */
async function menu(page: Page, name: string, item: string) {
  await page.getByRole('button', { name: `Actions : ${name}`, exact: true }).click();
  await page.getByRole('menuitem', { name: item }).click();
}

const close = (page: Page, button = 'Annuler') => page.getByRole('button', { name: button }).click();
const table = (page: Page) => page.getByRole('table', { name: 'Boîtes de Cabinet Exemple' });

for (const theme of THEMES) {
  test(`page Clients, ${theme}`, async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await useTheme(page, theme);
    await signIn(page, 'admin');
    await expect(table(page).getByText('julien.morel').first()).toBeVisible();
    await page.getByRole('button', { name: 'Déplier Camille Aubert' }).click();
    await expect(page.getByRole('button', { name: 'Import Thunderbird', exact: true })).toBeVisible();
    await shot(page, 'admin-client', theme);

    // L'adresse porte le client : recharger et revenir en arrière le gardent.
    await page.getByRole('link', { name: /Atelier Démonstration/ }).click();
    await expect(page).toHaveURL(new RegExp(ATELIER));
    await page.goBack();
    await expect(page).toHaveURL(new RegExp(CABINET));
    await page.reload();
    await expect(table(page)).toBeVisible();

    await page.getByRole('button', { name: /^julien\.morel/ }).click();
    await page.getByRole('checkbox', { name: 'julien.morel peut lire Comptabilité' }).check();
    await expect(page.getByRole('checkbox', { name: 'julien.morel peut lire Comptabilité' })).toBeChecked();
    await shot(page, 'admin-acces', theme);
    await page.getByRole('button', { name: 'Fermer les accès' }).click();

    await menu(page, 'Camille Aubert', 'Ajouter une archive');
    await shot(page, 'admin-archive-ajout', theme);
    await close(page);
    await page.getByRole('button', { name: 'Ajouter une boîte' }).click();
    await shot(page, 'admin-boite-ajout', theme);
    await close(page);

    await page.getByRole('button', { name: 'Déplier Camille Aubert' }).click();
    await menu(page, 'Camille Aubert, Messagerie actuelle', 'Supprimer l’archive…');
    await expect(page.getByRole('dialog', { name: 'Suppression impossible' })).toBeVisible();
    await shot(page, 'admin-suppression-bloquee', theme);
    await close(page, 'Fermer');

    await page.getByRole('button', { name: 'Import Thunderbird', exact: true }).click();
    await expect(page.getByRole('heading', { name: 'Import Thunderbird' })).toBeVisible();
    await shot(page, 'admin-copie', theme);
    await page.goBack();

    await page.getByRole('button', { name: 'Accès pour d’autres logiciels' }).click();
    await expect(page.getByText('Sauvegarde externe')).toBeVisible();
    await shot(page, 'admin-jetons', theme);
    await page.keyboard.press('Escape');

    await page.getByRole('button', { name: 'Autres actions du client' }).click();
    await page.getByRole('menuitem', { name: 'Journal et intégrité' }).click();
    await expect(page.getByRole('heading', { name: 'Journal et intégrité' })).toBeVisible();
    await shot(page, 'admin-integrite', theme);
    await page.locator('label', { hasText: 'Journal' }).click();
    await expect(page.getByRole('table')).toBeVisible();
    await shot(page, 'admin-journal', theme);
    expect(errors).toEqual([]);
  });

  test(`client refusé, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    await signIn(page, 'admin');
    await page.goto(`${APPS.admin}/clients?mock=refused`);
    await page.getByRole('link', { name: /Régie des Tilleuls/ }).click();
    await shot(page, 'admin-client-refuse', theme);
    await page.getByRole('button', { name: /^Remettre Régie/ }).click();
    await page.getByRole('dialog').getByRole('button', { name: 'Remettre' }).click();
    await expect(page.getByText(/revenue/)).toBeVisible();
    await close(page, 'Fermer');
    await page.getByRole('button', { name: /^Confirmer les règles de/ }).click();
    await expect(page.getByRole('dialog').getByRole('textbox')).toBeVisible();
    await shot(page, 'admin-client-regles', theme);
  });

  test(`rôles, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    await signIn(page, 'admin', '/', 'camille.aubert');
    await expect(table(page)).toBeVisible();
    await expect(page.getByRole('link', { name: 'Serveur' })).toHaveCount(0);
    await shot(page, 'admin-un-client', theme);
    await page.getByRole('button', { name: /Profil$/ }).click();
    await page.getByRole('menuitem', { name: 'Se déconnecter' }).click();
    await signIn(page, 'admin', '/', 'controle');
    await expect(table(page)).toBeVisible();
    await expect(page.getByRole('button', { name: 'Ajouter une boîte' })).toHaveCount(0);
    await shot(page, 'admin-auditeur', theme);
  });

  test(`première installation, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    await page.goto(`${APPS.admin}/?mock=fresh`);
    await expect(page.getByRole('heading', { name: 'Première installation' })).toBeVisible();
    await shot(page, 'installation', theme);
    await page.getByLabel('Jeton', { exact: true }).fill('arcb_essai');
    await page.getByLabel('Identifiant').fill('noe');
    await page.getByLabel('Mot de passe', { exact: true }).fill('un-mot-de-passe-long');
    await page.getByLabel('Mot de passe, encore').fill('un-mot-de-passe-long');
    await page.getByLabel('Premier client').fill('Fiduciaire Exemple');
    await page.getByRole('button', { name: 'Installer' }).click();
    await expect(page.getByRole('alertdialog')).toBeVisible();
    await shot(page, 'installation-cle', theme);
  });

  test(`états, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    await signIn(page, 'admin');
    for (const state of ['slow', 'empty', 'error']) {
      await page.goto(`${APPS.admin}/clients?mock=${state}`);
      await expect(page.getByRole('banner')).toBeVisible();
      if (state === 'empty') await expect(page.getByRole('button', { name: /premier/ })).toBeVisible();
      await shot(page, `admin-etat-${state}`, theme);
    }
  });
}
