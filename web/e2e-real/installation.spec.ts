// La première installation, sur un serveur au volume vide : `ARCMAIL_INSTALL_URL` (administration) et
// `ARCMAIL_INSTALL_TOKEN` (le contenu de /data/setup-token). Sans eux, l'essai est sauté.
import { expect, PASSWORD, shot, test } from './helpers.ts';

const url = process.env.ARCMAIL_INSTALL_URL;
const token = process.env.ARCMAIL_INSTALL_TOKEN;

test('première installation sur un volume vide', async ({ page, watch }) => {
  test.skip(!url || !token, 'pas de serveur vierge');
  // Le serveur vierge n'est pas l'une des deux adresses surveillées.
  watch.outside.push(new URL(url ?? 'http://x').hostname);
  await page.goto(`${url}/setup`);
  await expect(page.getByRole('heading', { name: 'Première installation' })).toBeVisible();
  await shot(page, 'installation');
  await page.getByRole('textbox', { name: 'Jeton' }).fill(token ?? '');
  await page.getByLabel('Identifiant').fill('admin@example.com');
  await page.getByLabel(/^Mot de passe(?!, encore)/).fill(PASSWORD);
  await page.getByLabel('Mot de passe, encore').fill(PASSWORD);
  await page.getByLabel('Premier client').fill('Cabinet d’essai');
  await page.getByRole('button', { name: 'Installer' }).click();
  const reminder = page.getByRole('alertdialog');
  await expect(reminder).toContainText('clé de secours');
  await shot(page, 'installation-cle');
  await reminder.getByRole('button', { name: 'C’est fait' }).click();
  await expect(page.getByRole('complementary')).toBeVisible();
  await page.goto(`${url}/tenants`);
  await expect(page.getByRole('list', { name: 'Clients' })).toContainText('Cabinet d’essai');
});
