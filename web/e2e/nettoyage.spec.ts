import { expect, test } from '@playwright/test';
import { shot, signIn, THEMES, useTheme } from './helpers.ts';

for (const theme of THEMES) {
  test(`nettoyage de la boîte : aperçu, confirmation, passage, coupure (${theme})`, async ({ page }) => {
    await useTheme(page, theme);
    await signIn(page, 'admin', '/clients/b1f0c2a4-0000-4000-8000-000000000001');
    await page.getByRole('button', { name: 'Actions : Camille Aubert' }).click();
    await page.getByRole('menuitem', { name: 'Nettoyer le serveur mail…' }).click();
    const dialog = page.getByRole('dialog', { name: /^Nettoyage du serveur mail/ });
    await expect(dialog.getByText('Désactivé')).toBeVisible();
    await dialog.getByRole('button', { name: 'Aperçu…' }).click();
    await page.getByRole('combobox', { name: 'Garder sur le serveur' }).selectOption('3 mois');
    await page.getByRole('button', { name: 'Compter' }).click();
    await expect(dialog.getByRole('button', { name: 'Activer…' })).toBeVisible();
    await shot(page, 'nettoyage-apercu', theme);

    await dialog.getByRole('button', { name: 'Activer…' }).click();
    const confirm = page.getByRole('alertdialog');
    const submit = confirm.getByRole('button', { name: 'Activer le nettoyage' });
    await expect(submit).toBeDisabled();
    await confirm.getByRole('textbox').fill('camille.aubert@cabinet.example.com');
    await submit.click();
    await dialog.getByRole('button', { name: 'Lancer' }).click();
    await expect(dialog.getByText('Terminé')).toBeVisible();
    await shot(page, 'nettoyage-etat', theme);
    // La boîte le dit, sous son adresse.
    await dialog.getByRole('button', { name: 'Fermer' }).click();
    await expect(page.getByText('Nettoyage du serveur mail', { exact: true })).toBeVisible();
    await shot(page, 'nettoyage-boite', theme);
    await page.getByRole('button', { name: 'Actions : Camille Aubert' }).click();
    await page.getByRole('menuitem', { name: 'Nettoyer le serveur mail…' }).click();
    await dialog.getByRole('button', { name: 'Désactiver' }).click();
    await expect(dialog.getByText('Désactivé')).toBeVisible();
  });
}
