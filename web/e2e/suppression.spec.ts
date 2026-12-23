// Ce qui supprime : une suppression bloquée puis levée, et les vieux mails de l'archive d'un client.
import { expect, type Page, test } from '@playwright/test';
import { shot, signIn, THEMES, useTheme } from './helpers.ts';

async function menu(page: Page, name: string, item: string) {
  await page.getByRole('button', { name: `Actions : ${name}`, exact: true }).click();
  await page.getByRole('menuitem', { name: item }).click();
}

for (const theme of THEMES) {
  test(`suppression levée, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    await signIn(page, 'admin');
    await page.getByRole('button', { name: 'Déplier Camille Aubert' }).click();
    await menu(page, 'Camille Aubert, Messagerie actuelle', 'Supprimer l’archive…');
    const blocked = page.getByRole('dialog', { name: 'Suppression impossible' });
    await expect(blocked.getByText('Conservation de 10 ans')).toBeVisible();
    await shot(page, 'admin-suppression-conservation', theme);
    await blocked.getByRole('button', { name: 'Lever la conservation' }).click();
    const confirm = page.getByRole('alertdialog');
    await expect(confirm.getByRole('textbox')).toBeVisible();
    await shot(page, 'admin-suppression-levee', theme);
    await confirm.getByRole('button', { name: 'Annuler' }).click();

    await page.getByRole('button', { name: 'Autres actions du client' }).click();
    await page.getByRole('menuitem', { name: 'Supprimer le client…' }).click();
    await expect(page.getByText('Gel juridique')).toBeVisible();
    await shot(page, 'admin-suppression-client', theme);
  });

  test(`vieux mails, ${theme}`, async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await useTheme(page, theme);
    await signIn(page, 'admin');
    await page.getByRole('button', { name: 'Autres actions du client' }).click();
    await page.getByRole('menuitem', { name: 'Vieux mails de l’archive…' }).click();
    const panel = page.getByRole('dialog', { name: 'Vieux mails de l’archive' });
    await panel.getByRole('textbox', { name: 'Supprimer après' }).fill('10');
    await panel.getByRole('button', { name: 'Aperçu' }).click();
    await expect(panel.getByText('Aperçu à 10 ans')).toBeVisible();
    await shot(page, 'admin-vieux-apercu', theme);
    await panel.getByRole('button', { name: 'Activer' }).click();
    const confirm = page.getByRole('alertdialog');
    await confirm.getByRole('textbox').fill('Cabinet Exemple');
    await shot(page, 'admin-vieux-confirmer', theme);
    await confirm.getByRole('button', { name: 'Activer' }).click();
    await expect(panel.getByText('Plus de 10 ans')).toBeVisible();
    await shot(page, 'admin-vieux-actif', theme);
    await panel.getByRole('button', { name: 'Fermer' }).click();
    await expect(page.getByRole('button', { name: 'Mails de plus de 10 ans supprimés' })).toBeVisible();
    await shot(page, 'admin-vieux-repere', theme);
    expect(errors).toEqual([]);
  });
}
