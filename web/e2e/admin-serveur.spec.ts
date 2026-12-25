// Les pages Serveur et Réglages sur le faux serveur.
import { expect, test } from '@playwright/test';
import { APPS, shot, signIn, THEMES, useTheme } from './helpers.ts';

for (const theme of THEMES) {
  test(`serveur et réglages, ${theme}`, async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await useTheme(page, theme);
    await signIn(page, 'admin', '/server');
    await expect(page.getByRole('list', { name: 'À traiter' })).toContainText('Mot de passe refusé');
    await expect(page.getByRole('table', { name: 'Sauvegardes' })).toBeVisible();
    await expect(page.getByRole('link', { name: /à traiter/ })).toBeVisible();
    await shot(page, 'admin-serveur', theme);
    await page.getByRole('button', { name: 'Restaurer' }).click();
    await shot(page, 'admin-restaurer', theme);
    await page.keyboard.press('Escape');

    await page.goto(`${APPS.admin}/settings`);
    await expect(page.getByRole('heading', { name: 'Copie des mails' })).toBeVisible();
    await expect(page.getByRole('link', { name: /à traiter/ })).toBeVisible();
    await shot(page, 'admin-reglages', theme);
    await page.getByText('Avancé').click();
    await page
      .getByRole('combobox', { name: 'Copier les boîtes toutes les' })
      .selectOption({ label: '1 heure' });
    await expect(page.getByText('Enregistré')).toBeVisible();
    await shot(page, 'admin-reglages-avance', theme);

    await page.goto(`${APPS.admin}/server?mock=restored`);
    const list = page.getByRole('list', { name: 'À traiter' });
    await expect(list).toContainText('Sauvegardes arrêtées');
    await shot(page, 'admin-serveur-restaure', theme);
    await page.getByRole('button', { name: /^Décider/ }).click();
    await expect(page.getByRole('alertdialog')).toContainText('/sauvegardes/arcmail');
    await shot(page, 'admin-dossier-sauvegarde', theme);
    await page.keyboard.press('Escape');
    await page.getByRole('button', { name: /^Vérifier : Accès/ }).click();
    await expect(page.getByRole('checkbox').first()).toBeVisible();
    await shot(page, 'admin-acces-restaures', theme);
    await page.keyboard.press('Escape');
    expect(errors).toEqual([]);
  });
}
