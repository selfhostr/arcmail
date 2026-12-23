// La double authentification sur le vrai serveur : activation depuis le profil, les deux ports, le code de
// secours, le retrait par un administrateur puis l'obligation. L'instance doit être neuve.
import { createHmac } from 'node:crypto';
import type { Page } from '@playwright/test';
import { APPS, type App, expect, PASSWORD, READER, shot, signIn, signOut, test } from './helpers.ts';

/** Comme une application d'authentification ; `ahead` : le pas suivant, un code ne servant qu'une fois. */
function totp(key: string, ahead = 0): string {
  const bits = [...key.replace(/\s/g, '')]
    .map((c) => 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'.indexOf(c).toString(2).padStart(5, '0'))
    .join('');
  const secret = Buffer.from((bits.match(/.{8}/g) ?? []).map((b) => Number.parseInt(b, 2)));
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30_000) + ahead));
  const tag = createHmac('sha1', secret).update(counter).digest();
  const value = tag.readUInt32BE((tag[19] as number) & 15) & 0x7fffffff;
  return String(value % 1_000_000).padStart(6, '0');
}

async function password(page: Page, app: App, user: string) {
  await page.goto(APPS[app]);
  await page.getByLabel('Identifiant').fill(user);
  await page.getByLabel('Mot de passe', { exact: true }).fill(PASSWORD);
  await page.getByRole('button', { name: 'Se connecter' }).click();
}

// Un long parcours, avec plusieurs connexions : une action bloquée doit dire laquelle.
test.use({ actionTimeout: 45_000 });

test('activation, connexion en deux étapes, retrait puis obligation', async ({ page, watch }) => {
  test.setTimeout(400_000);
  watch.expected.push('401 /api/v1/auth/second-factor/verify');

  await signIn(page, 'mail', READER);
  await page.getByRole('button', { name: /Profil$/ }).click();
  await page.getByRole('menuitem', { name: 'Réglages' }).click();
  await page.getByRole('button', { name: 'Activer' }).click();
  await page.getByLabel('Mot de passe actuel').fill(PASSWORD);
  await page.getByRole('button', { name: 'Continuer' }).click();
  await expect(page.getByRole('img', { name: 'Code QR à scanner' })).toBeVisible();
  await shot(page, 'double-auth-activation');
  const key = (await page.locator('code[title="Clé à recopier"]').textContent()) ?? '';
  await page.getByLabel('Code', { exact: true }).fill(totp(key));
  const codes = page.getByRole('list', { name: 'Codes de secours' }).getByRole('listitem');
  await expect(codes).toHaveCount(10);
  const recovery = (await codes.first().textContent()) ?? '';
  const download = page.waitForEvent('download');
  await page.getByRole('button', { name: 'Télécharger' }).click();
  expect((await download).suggestedFilename()).toBe('arcmail-codes-de-secours.txt');
  await page.getByRole('button', { name: 'Terminé' }).click();
  await expect(page.getByRole('button', { name: 'Actions de la double authentification' })).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await signOut(page);

  await password(page, 'mail', READER);
  await expect(page.getByLabel('Code', { exact: true })).toBeFocused();
  await shot(page, 'double-auth-connexion');
  // Rien n'est ouvert entre les deux.
  expect((await page.request.get(`${APPS.mail}/api/v1/auth/me`)).status()).toBe(401);
  await page.getByLabel('Code', { exact: true }).fill('000000');
  await expect(page.getByRole('alert')).toContainText('Code incorrect.');
  await page.getByLabel('Code', { exact: true }).fill(totp(key, 1));
  await expect(page.getByRole('complementary')).toBeVisible();
  await signOut(page);

  await password(page, 'mail', READER);
  await page.getByRole('button', { name: 'Utiliser un code de secours' }).click();
  await page.getByLabel('Code de secours').fill(recovery);
  await page.getByRole('button', { name: 'Vérifier' }).click();
  await expect(page.getByRole('complementary')).toBeVisible();

  await signIn(page, 'admin');
  const person = page.getByRole('button', { name: new RegExp(`^${READER}`) });
  await expect(person).toContainText('Double authentification activée');
  await person.click();
  await page.getByRole('button', { name: `Actions : ${READER}` }).click();
  await shot(page, 'double-auth-utilisateur');
  await page.getByRole('menuitem', { name: 'Retirer la double authentification…' }).click();
  await page.getByRole('button', { name: 'Retirer', exact: true }).click();
  await expect(person).not.toContainText('Double authentification activée');
  // La session du lecteur est tombée, et le mot de passe suffit de nouveau.
  expect((await page.request.get(`${APPS.mail}/api/v1/auth/me`)).status()).toBe(401);

  await page.goto(`${APPS.admin}/settings`);
  const obligation = page.getByRole('combobox', { name: 'Double authentification obligatoire' });
  await obligation.selectOption({ label: 'Les administrateurs' });
  await expect(page.getByText('Enregistré')).toBeVisible();
  await shot(page, 'double-auth-reglage');
  await signOut(page);
  await password(page, 'admin', 'admin@example.com');
  await expect(page.getByRole('img', { name: 'Code QR à scanner' })).toBeVisible();
  await shot(page, 'double-auth-imposee');
  const own = (await page.locator('code[title="Clé à recopier"]').textContent()) ?? '';
  await page.getByLabel('Code', { exact: true }).fill(totp(own));
  await page.getByRole('button', { name: 'Continuer' }).click();
  await expect(page.getByRole('complementary')).toBeVisible();
});
