// Les boîtes et les archives de la page Clients sur le vrai serveur : un compte IMAP sur le Dovecot d'essai suivi jusqu'à la
// fin de sa synchronisation, un import, des exports, des suppressions permises et refusées. Tout se passe chez la
// « Régie des Tilleuls » (sans rétention) ; le compte créé est supprimé à la fin.
import { readFile } from 'node:fs/promises';
import type { Page } from '@playwright/test';
import { APPS, expect, get, type Me, shot, signIn, test } from './helpers.ts';

type Account = { id: number; name: string; address: string; server: { extra_ca_pem: string } | null };
type Archive = { id: number; account: number; name: string };

async function clients(page: Page) {
  const me = await get<Me>(page, 'admin', '/auth/me');
  const id = (name: string) => me.tenants.find((t) => t.name === name)?.id ?? '';
  return { cabinet: id('Cabinet Aubert'), regie: id('Régie des Tilleuls') };
}

const clientPage = async (page: Page, tenant: string) => {
  await page.goto(`${APPS.admin}/clients/${tenant}`);
  await expect(page.getByRole('table').first()).toBeVisible();
};

async function menu(page: Page, of: string, item: string | RegExp) {
  await page.getByRole('button', { name: `Actions : ${of}`, exact: true }).click();
  await page.getByRole('menuitem', { name: item }).click();
}

const unfold = async (page: Page, box: string) => {
  const button = page.getByRole('button', { name: `Déplier ${box}` });
  if ((await button.getAttribute('aria-expanded')) !== 'true') await button.click();
};

const mbox = Buffer.from(
  [1, 2, 3]
    .map(
      (n) =>
        `From envoi@example.com Mon Mar  2 10:0${n}:00 2026\nReceived: from mx.example.com by mail.example.com; Mon, 2 Mar 2026 10:0${n}:00 +0100\n` +
        `From: Envoi <envoi@example.com>\nTo: essai@tilleuls.example.net\nSubject: Import d'essai ${n}\n` +
        `Date: Mon, 2 Mar 2026 10:0${n}:00 +0100\nMessage-ID: <import-essai-${n}@example.com>\n\nMessage ${n}.\n\n`,
    )
    .join(''),
);

test('ajouter un compte IMAP, synchroniser, importer, exporter, supprimer', async ({ page, watch }) => {
  test.setTimeout(180_000);
  await signIn(page, 'admin');
  const { cabinet, regie } = await clients(page);
  const compta = (await get<Account[]>(page, 'admin', `/tenants/${cabinet}/accounts`)).find((a) => a.server);
  const authority = compta?.server?.extra_ca_pem ?? '';
  expect(authority).toContain('BEGIN CERTIFICATE');
  const name = `Essai ${Date.now()}`;

  await clientPage(page, regie);
  await page.getByRole('button', { name: 'Ajouter une boîte' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('Adresse').fill('essai@tilleuls.example.net');
  await dialog.getByLabel('Nom', { exact: true }).fill(name);
  await dialog.getByLabel('Serveur', { exact: true }).fill('dovecot.test');
  // La boîte de la comptabilité : de quoi avoir une vraie synchronisation à suivre.
  await dialog.getByLabel('Identifiant').fill('compta@cabinet.example.com');
  await dialog.getByLabel('Mot de passe', { exact: true }).fill('mauvais');

  // Sans l'autorité privée, le certificat est refusé et la fenêtre le dit.
  watch.expected.push(...[400, 409, 422, 502].map((s) => `${s} /api/v1/tenants/${regie}/imap-test`));
  await dialog.getByRole('button', { name: 'Essayer', exact: true }).click();
  await expect(dialog.getByRole('status')).toContainText('Certificat refusé');
  await dialog.getByLabel('Autorité privée (PEM)').fill(authority);
  await dialog.getByRole('button', { name: 'Essayer', exact: true }).click();
  await expect(dialog).toContainText('Identifiant ou mot de passe refusé.');
  await dialog.getByLabel('Mot de passe', { exact: true }).fill('imap-demo');
  await dialog.getByRole('button', { name: 'Essayer', exact: true }).click();
  await expect(dialog.getByRole('status')).toContainText('Connexion réussie');
  await shot(page, 'admin-compte-essai');
  await dialog.getByRole('button', { name: 'Ajouter', exact: true }).click();
  await expect(dialog).toHaveCount(0);

  // La première archive est créée et se synchronise seule.
  await unfold(page, name);
  await page.getByRole('button', { name: 'Messagerie', exact: true }).click();
  await expect(page.getByRole('main').getByText('À jour')).toBeVisible({ timeout: 90_000 });
  await expect(page.getByRole('main')).toContainText('450', { timeout: 40_000 });
  await shot(page, 'admin-archive-synchronisee');

  await clientPage(page, regie);
  await menu(page, name, 'Ajouter une archive');
  await dialog.getByLabel('Nom', { exact: true }).fill('Import essai');
  await dialog.getByRole('button', { name: 'Ajouter', exact: true }).click();
  await unfold(page, name);
  await menu(page, `${name}, Import essai`, 'Importer des mails');
  const chooser = page.waitForEvent('filechooser');
  await dialog.getByRole('button', { name: 'Choisir des fichiers' }).click();
  await (await chooser).setFiles({ name: 'essai.mbox', mimeType: 'application/mbox', buffer: mbox });
  await dialog.getByRole('button', { name: 'Importer', exact: true }).click();
  const report = dialog.getByRole('region', { name: 'Rapport' });
  await expect(report).toContainText(/Trouvés\s*3/);
  await expect(report).toContainText(/Archivés\s*3/);
  await shot(page, 'admin-import-rapport');
  await dialog.getByRole('button', { name: 'Fermer' }).click();
  const imported = page.getByRole('row').filter({ has: page.getByRole('button', { name: 'Import essai' }) });
  await expect(imported.getByRole('cell').nth(1)).toHaveText('3', { timeout: 40_000 });

  for (const format of ['EML', 'MBOX', 'Maildir']) {
    const download = page.waitForEvent('download');
    await menu(page, `${name}, Import essai`, `Exporter en ${format}`);
    const file = await download;
    // L'en-tête du serveur nomme le fichier (`transfer.rs`) : la boîte, l'archive, le jour.
    expect(file.suggestedFilename()).toMatch(/, Import essai \d{4}-\d{2}-\d{2}\.zip$/);
    const bytes = await readFile(await file.path());
    expect(bytes.subarray(0, 2).toString()).toBe('PK');
    expect(bytes.includes('arcmail-manifest.tsv')).toBe(true);
    await expect(page.getByText('Export de Import essai téléchargé.')).toBeVisible();
  }

  // La Régie n'a pas de conservation réglée ; on s'en assure.
  const lifted = await page.request.put(`${APPS.admin}/api/v1/tenants/${regie}/retention`, {
    headers: { 'X-Arcmail-Client': 'web', Origin: APPS.admin },
    data: { years: 0, fiscal_end_month: 12 },
  });
  expect(lifted.ok()).toBe(true);

  const remove = async (menuOf: string, item: string, of: string) => {
    await menu(page, menuOf, item);
    await page.getByLabel(`Retapez « ${of} »`).fill(of);
    await page.getByRole('button', { name: 'Supprimer définitivement' }).click();
    await expect(page.getByText(`« ${of} » est supprimé et purgé.`)).toBeVisible({ timeout: 60_000 });
  };
  await remove(`${name}, Import essai`, 'Supprimer l’archive…', 'Import essai');
  await expect(page.getByRole('button', { name: 'Import essai' })).toHaveCount(0);
  await remove(name, 'Supprimer la boîte…', name);
  await page.reload();
  await expect(page.getByRole('table').first()).toBeVisible();
  await expect(page.getByRole('button', { name: `Actions : ${name}` })).toHaveCount(0);
  const left = await get<Archive[]>(page, 'admin', `/tenants/${regie}/archives`);
  expect(left.map((a) => a.name).sort()).toEqual(['Ancien serveur', 'Messagerie actuelle']);
});

test('suppression refusée : rétention et gel', async ({ page }) => {
  await signIn(page, 'admin');
  const { cabinet } = await clients(page);
  for (const [account, expected, shotName] of [
    ['Comptabilité', /Conservation de 10 ans/, 'admin-suppression-retention'],
    ['Julien Morel', /Gel juridique/, 'admin-suppression-gel'],
  ] as const) {
    await clientPage(page, cabinet);
    await unfold(page, account);
    await menu(page, `${account}, Ancien serveur`, 'Supprimer l’archive…');
    const panel = page.getByRole('dialog');
    await expect(panel).toContainText('Suppression impossible');
    await expect(panel).toContainText(expected);
    await expect(panel.getByRole('button', { name: 'Supprimer définitivement' })).toHaveCount(0);
    await shot(page, shotName);
  }
});

test('serveur : à traiter, la place, la sauvegarde', async ({ page }) => {
  await signIn(page, 'admin');
  await page.goto(`${APPS.admin}/server`);
  await expect(page.getByRole('region', { name: 'Place' })).toContainText('libres sur');
  await expect(page.getByRole('region', { name: 'Sauvegardes' })).toBeVisible();
  await expect(page.getByRole('main')).not.toContainText('Une partie de l’état');
  await page.waitForLoadState('networkidle');
  await shot(page, 'admin-serveur');
});
