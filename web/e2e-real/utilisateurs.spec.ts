// Clients, utilisateurs et jetons sur le vrai serveur : ce que l'on crée se connecte, ce que l'on retire ne
// passe plus.
import type { Browser, Page } from '@playwright/test';
import { APPS, expect, PASSWORD, shot, signIn, test } from './helpers.ts';

const run = Date.now().toString(36);
const LOGIN = `lecteur-${run}@example.com`;
const TENANT = `Atelier d'essai ${run}`;
const NEW_PASSWORD = 'nouveau-mot-de-passe';

/** Une seconde session, sur le port de consultation. */
async function reader(browser: Browser, password: string) {
  const context = await browser.newContext();
  const page = await context.newPage();
  await page.goto(APPS.mail);
  await page.getByLabel('Identifiant').fill(LOGIN);
  await page.getByLabel('Mot de passe', { exact: true }).fill(password);
  await page.getByRole('button', { name: 'Se connecter' }).click();
  return { context, page };
}

const inside = (page: Page) => expect(page.getByRole('navigation', { name: 'Comptes' })).toBeVisible();
const outside = (page: Page) => expect(page.getByRole('heading', { name: 'Connexion' })).toBeVisible();

async function users(page: Page) {
  await page.goto(`${APPS.admin}/clients`);
  await page.getByRole('link', { name: /Cabinet Aubert/ }).click();
  await expect(page.getByRole('table', { name: 'Boîtes de Cabinet Aubert' })).toBeVisible();
}

const person = (page: Page, login: string) =>
  page.getByRole('list', { name: 'Utilisateurs' }).getByRole('button', { name: new RegExp(`^${login}`) });

/** Une action sur l'utilisateur d'essai : un bouton sous son nom, ou son menu. */
const menu = async (page: Page, action: string) => {
  const chosen = person(page, LOGIN);
  if ((await chosen.getAttribute('aria-pressed')) !== 'true') await chosen.click();
  if (action === 'Mot de passe') await page.getByRole('button', { name: action, exact: true }).click();
  else {
    await page.getByRole('button', { name: `Actions : ${LOGIN}` }).click();
    await page.getByRole('menuitem', { name: action }).click();
  }
};

test.describe.configure({ mode: 'serial' });

test('créer un client', async ({ page, watch }) => {
  // Défaut connu : après la suppression, l’écran relit encore le client disparu.
  watch.expected.push(
    ...['accounts', 'archives', 'sync', 'alerts', 'stats'].map((x) => `404 /api/v1/tenants/*/${x}`),
  );
  await signIn(page, 'admin');
  await page.getByRole('button', { name: 'Nouveau client' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('Nom').fill(TENANT);
  await dialog.getByRole('button', { name: 'Créer' }).click();
  await expect(page.getByRole('button', { name: 'Ajouter la première boîte' })).toBeVisible();
  await shot(page, 'admin-client-cree');
  await page.getByRole('button', { name: 'Autres actions du client' }).click();
  await page.getByRole('menuitem', { name: 'Supprimer le client…' }).click();
  const confirm = page.getByRole('alertdialog');
  await confirm.getByLabel(`Retapez « ${TENANT} »`).fill(TENANT);
  await confirm.getByRole('button', { name: 'Supprimer' }).click();
  await expect(page.getByRole('link', { name: TENANT })).toHaveCount(0);
});

test('utilisateur limité à un compte : créé, connecté, désactivé, mot de passe changé', async ({
  page,
  browser,
}) => {
  await signIn(page, 'admin');
  await users(page);
  await page.getByRole('button', { name: 'Nouvel utilisateur' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('Identifiant').fill(LOGIN);
  await dialog.getByLabel('Mot de passe', { exact: true }).fill(PASSWORD);
  await dialog.getByRole('checkbox', { name: /^Comptabilité/ }).check({ force: true });
  await dialog.getByRole('button', { name: 'Créer' }).click();
  await expect(person(page, LOGIN)).toBeVisible();
  await shot(page, 'admin-utilisateur-cree');

  const first = await reader(browser, PASSWORD);
  await inside(first.page);
  const nav = first.page.getByRole('navigation', { name: 'Comptes' });
  await expect(nav.getByRole('link', { name: 'Comptabilité' })).toBeVisible();
  await expect(nav).not.toContainText('Camille');
  await expect(nav).not.toContainText('Julien');

  // Désactivé pendant que sa session est ouverte : la requête suivante le renvoie à la connexion.
  await menu(page, 'Désactiver…');
  await page.getByRole('alertdialog').getByRole('button', { name: 'Désactiver' }).click();
  await expect(page.getByText(`${LOGIN} est désactivé.`)).toBeVisible();
  expect((await first.page.request.get(`${APPS.mail}/api/v1/auth/me`)).status()).toBe(401);
  await first.page.reload();
  await outside(first.page);
  await first.context.close();
  await menu(page, 'Réactiver');
  await expect(page.getByText(`${LOGIN} est réactivé.`)).toBeVisible();

  const second = await reader(browser, PASSWORD);
  await inside(second.page);
  await menu(page, 'Mot de passe');
  await page.getByRole('dialog').getByLabel('Mot de passe', { exact: true }).fill(NEW_PASSWORD);
  await page.getByRole('dialog').getByRole('button', { name: 'Enregistrer' }).click();
  await expect(page.getByText(`Mot de passe de ${LOGIN} changé.`)).toBeVisible();
  expect((await second.page.request.get(`${APPS.mail}/api/v1/auth/me`)).status()).toBe(401);
  await second.context.close();
  const old = await reader(browser, PASSWORD);
  await outside(old.page);
  await old.context.close();
  const renewed = await reader(browser, NEW_PASSWORD);
  await inside(renewed.page);
  await renewed.context.close();

  await menu(page, 'Supprimer…');
  const confirm = page.getByRole('alertdialog');
  await confirm.getByLabel(`Retapez « ${LOGIN} »`).fill(LOGIN);
  await confirm.getByRole('button', { name: 'Supprimer' }).click();
  await expect(person(page, LOGIN)).toHaveCount(0);
});

test('jeton d’intégration : créé, utilisable, révoqué', async ({ page, playwright }) => {
  await signIn(page, 'admin');
  await users(page);
  const name = `Essai ${run}`;
  await page.getByRole('button', { name: 'Accès pour d’autres logiciels' }).click();
  await page.getByRole('button', { name: 'Nouveau jeton' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('Nom').fill(name);
  await shot(page, 'admin-jeton-nouveau');
  await dialog.getByRole('button', { name: 'Créer le jeton' }).click();
  const secret = page
    .getByRole('alertdialog')
    .or(page.getByRole('dialog'))
    .filter({ hasText: 'Copiez le jeton' });
  await expect(secret).toBeVisible();
  const value = (await secret.innerText()).split(/\s+/).find((w) => w.length > 30) ?? '';
  expect(value, 'jeton affiché').not.toBe('');
  await secret.getByRole('button', { name: 'J’ai copié le jeton' }).click();

  const bare = await playwright.request.newContext();
  const tenants = `${APPS.mail}/api/v1/auth/me`;
  const headers = { Authorization: `Bearer ${value}` };
  expect((await bare.get(tenants, { headers })).status()).toBe(200);
  await page.getByRole('button', { name: `Actions : ${name}` }).click();
  await page.getByRole('menuitem', { name: 'Révoquer…' }).click();
  await page.getByRole('alertdialog').getByRole('button', { name: 'Révoquer' }).click();
  await expect(page.getByText(`Jeton « ${name} » révoqué.`)).toBeVisible();
  expect((await bare.get(tenants, { headers })).status()).toBe(401);
  await bare.dispose();
});
