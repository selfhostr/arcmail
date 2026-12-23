// Intégrité, sauvegardes et réglages sur le vrai serveur ; chaque essai remet ce qu'il a changé.
import type { Page } from '@playwright/test';
import { APPS, AUDITOR, expect, get, type Me, shot, signIn, test } from './helpers.ts';

async function client(page: Page, name: string) {
  const me = await get<Me>(page, 'admin', '/auth/me');
  return me.tenants.find((t) => t.name === name)?.id ?? '';
}

const main = (page: Page) => page.getByRole('main');

test('preuve : vérification du journal, de la base et des fichiers', async ({ page }) => {
  test.setTimeout(120_000);
  await signIn(page, 'admin');
  const tenant = await client(page, 'Cabinet Aubert');
  await page.goto(`${APPS.admin}/clients/${tenant}?view=checks`);
  await page.getByRole('button', { name: 'Vérifier : Journal' }).click();
  await expect(main(page)).toContainText(/Intact : .* entrées/, { timeout: 60_000 });
  await page.getByRole('button', { name: 'Vérifier : Base' }).click();
  await expect(main(page)).toContainText('Cohérente', { timeout: 60_000 });
  await page.getByRole('button', { name: 'Vérifier : Fichiers' }).click();
  await expect(main(page)).toContainText('Dernier passage le', { timeout: 90_000 });
  await expect(main(page)).toContainText('Aucun fichier abîmé.');
  await shot(page, 'admin-preuve');
});

test('sauvegarde lancée puis finie', async ({ page }) => {
  test.setTimeout(120_000);
  await signIn(page, 'admin');
  await page.goto(`${APPS.admin}/server`);
  const status = () => get<{ last_success_at: string | null }>(page, 'admin', '/backup');
  const before = (await status()).last_success_at;
  await page.getByRole('button', { name: 'Sauvegarder maintenant' }).click();
  await expect.poll(async () => (await status()).last_success_at, { timeout: 90_000 }).not.toBe(before);
  await expect(page.getByRole('table', { name: 'Sauvegardes' })).toContainText('Réussie', {
    timeout: 40_000,
  });
  await shot(page, 'admin-sauvegardes');
});

test('réglages changés sur place puis relus', async ({ page }) => {
  await signIn(page, 'admin');
  await page.goto(`${APPS.admin}/settings`);
  const settings = () => get<{ session_lifetime_hours: number }>(page, 'admin', '/settings');
  const before = (await settings()).session_lifetime_hours;
  const session = async (hours: number) => {
    await page.getByRole('combobox', { name: 'Se reconnecter après' }).selectOption(String(hours));
    await expect(page.getByText('Enregistré')).toBeVisible();
    await page.reload();
    await expect(page.getByRole('combobox', { name: 'Se reconnecter après' })).toHaveValue(String(hours));
    expect((await settings()).session_lifetime_hours).toBe(hours);
  };
  await session(before === 24 ? 8 : 24);
  await shot(page, 'admin-reglages');
  await page.getByRole('combobox', { name: 'Se reconnecter après' }).selectOption('other');
  await page.getByRole('textbox', { name: 'Se reconnecter après (heures)' }).fill(String(before));
  await page.keyboard.press('Enter');
  await expect.poll(async () => (await settings()).session_lifetime_hours).toBe(before);
  await page.getByText('Avancé').click();
  await shot(page, 'admin-reglages-avance');
});

test('auditeur : lit les boîtes et le journal, ne change rien', async ({ page }) => {
  await signIn(page, 'admin', AUDITOR);
  const tenant = await client(page, 'Cabinet Aubert');
  await page.goto(`${APPS.admin}/clients/${tenant}`);
  await expect(page.getByRole('table', { name: 'Boîtes de Cabinet Aubert' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Ajouter une boîte' })).toHaveCount(0);
  await expect(page.getByRole('link', { name: 'Serveur' })).toHaveCount(0);
  await shot(page, 'admin-auditeur');
  await page.getByRole('button', { name: 'Journal et intégrité' }).click();
  await page.locator('label', { hasText: 'Journal' }).click();
  await expect(page.getByRole('table')).toBeVisible();
  await shot(page, 'admin-auditeur-journal');
});
