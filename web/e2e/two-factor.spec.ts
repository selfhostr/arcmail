// La double authentification sur le faux serveur : la seconde étape, l'activation depuis le profil, et
// l'administration.
import { expect, type Page, test } from '@playwright/test';
import { APPS, shot, signIn, THEMES, useTheme } from './helpers.ts';

async function password(page: Page, login: string) {
  await page.getByLabel('Identifiant').fill(login);
  await page.getByLabel('Mot de passe', { exact: true }).fill('arcmail-demo');
  await page.getByRole('button', { name: 'Se connecter' }).click();
}

for (const theme of THEMES) {
  test(`connexion en deux étapes, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    await page.goto(APPS.mail);
    await password(page, 'julien.morel');
    await expect(page.getByLabel('Code', { exact: true })).toBeFocused();
    await shot(page, 'double-auth-code', theme);
    await page.getByLabel('Code', { exact: true }).fill('000000');
    await expect(page.getByRole('alert')).toContainText('Code incorrect.');
    await shot(page, 'double-auth-code-faux', theme);
    await page.getByLabel('Code', { exact: true }).fill('123456');
    await expect(page.getByRole('complementary')).toBeVisible();
  });

  test(`activation depuis le profil, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    // La consultation d'abord : connexion, profil et codes de secours y sont les mêmes.
    await signIn(page, 'mail');
    await page.getByRole('button', { name: /Profil$/ }).click();
    await page.getByRole('menuitem', { name: 'Réglages' }).click();
    await shot(page, 'double-auth-reglages', theme);
    await page.getByRole('button', { name: 'Activer' }).click();
    await page.getByLabel('Mot de passe actuel').fill('arcmail-demo');
    await page.getByRole('button', { name: 'Continuer' }).click();
    await expect(page.getByRole('img', { name: 'Code QR à scanner' })).toBeVisible();
    await shot(page, 'double-auth-activation', theme);
    await page.getByLabel('Code', { exact: true }).fill('123456');
    await expect(page.getByRole('list', { name: 'Codes de secours' })).toBeVisible();
    await shot(page, 'double-auth-codes', theme);
    await page.getByRole('button', { name: 'Terminé' }).click();
    await expect(page.getByRole('button', { name: 'Actions de la double authentification' })).toBeFocused();
    await shot(page, 'double-auth-activee', theme);
    // Les fenêtres fermées, la page répond de nouveau.
    await page.getByRole('button', { name: 'Fermer' }).click();
    await page.getByRole('button', { name: /Profil$/ }).click({ timeout: 5000 });
    await expect(page.getByRole('menuitem', { name: 'Réglages' })).toBeVisible();
  });

  test(`administration, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    await signIn(page, 'admin');
    const julien = page.getByRole('button', { name: /^julien\.morel/ });
    await expect(julien).toContainText('Double authentification activée');
    await julien.click();
    await page.getByRole('button', { name: 'Actions : julien.morel' }).click();
    await expect(page.getByRole('menuitem', { name: 'Retirer la double authentification…' })).toBeVisible();
    await shot(page, 'double-auth-utilisateur', theme);
    await page.keyboard.press('Escape');
    await page.goto(`${APPS.admin}/settings`);
    await expect(page.getByRole('combobox', { name: 'Double authentification obligatoire' })).toBeVisible();
    await shot(page, 'double-auth-reglage', theme);
  });
}
