// Ce qui supprime, sur le vrai serveur et sur des clients créés pour l'essai : une suppression à la main par un
// administrateur sans rôle, gel et conservation levés sur place ; puis un passage complet des vieux mails.
import type { Page } from '@playwright/test';
import { ADMIN, APPS, expect, get, type Me, shot, signIn, test } from './helpers.ts';

const headers = () => ({ 'X-Arcmail-Client': 'web', Origin: APPS.admin });

async function call<T>(
  page: Page,
  method: 'post' | 'put' | 'delete',
  path: string,
  data?: unknown,
): Promise<T> {
  const response = await page.request[method](`${APPS.admin}/api/v1${path}`, {
    headers: headers(),
    ...(data === undefined ? {} : { data }),
  });
  expect(response.ok(), `${method} ${path} : ${response.status()} ${await response.text()}`).toBe(true);
  const text = await response.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

/** Un mbox de mails reçus à ces années. */
const mbox = (tag: string, years: readonly number[]) =>
  Buffer.from(
    years
      .map((year, n) => {
        const date = `Mon, 2 Mar ${year} 10:${String(n).padStart(2, '0')}:00 +0100`;
        return (
          `From envoi@example.com Mon Mar  2 10:00:00 ${year}\nReceived: from mx.example.com by mail.example.com; ${date}\n` +
          `From: Envoi <envoi@example.com>\nTo: essai@example.net\nSubject: ${tag} ${n}\nDate: ${date}\n` +
          `Message-ID: <${tag}-${n}@example.com>\n\nMail ${n}.\n\n`
        );
      })
      .join(''),
  );

/** Un client neuf avec une boîte, une archive d'import et ses mails. */
async function client(page: Page, name: string, years: readonly number[]) {
  const me = await get<Me & { id: string }>(page, 'admin', '/auth/me');
  const { id } = await call<{ id: string }>(page, 'post', '/tenants', { name });
  const role = `/tenants/${id}/users/${me.id}/role`;
  await call(page, 'put', role, { role: 'admin' });
  const account = await call<{ id: number }>(page, 'post', `/tenants/${id}/accounts`, {
    name: 'Ancienne boîte',
    address: 'essai@example.net',
  });
  const archive = await call<{ id: number }>(page, 'post', `/tenants/${id}/accounts/${account.id}/archives`, {
    name: 'Vieil import',
    import_only: true,
  });
  const file = mbox(name, years);
  const imported = await page.request.post(
    `${APPS.admin}/api/v1/tenants/${id}/archives/${archive.id}/import?format=mbox&name=vieux.mbox`,
    { headers: { ...headers(), 'content-type': 'application/octet-stream' }, data: file },
  );
  expect(imported.status()).toBe(200);
  expect(((await imported.json()) as { stored: number }).stored).toBe(years.length);
  return { id, account: account.id, archive: archive.id, role, file };
}

async function menu(page: Page, of: string, item: string) {
  await page.getByRole('button', { name: `Actions : ${of}`, exact: true }).click();
  await page.getByRole('menuitem', { name: item }).click();
}

test('sans rôle : supprimer une archive après avoir levé le gel et la conservation', async ({ page }) => {
  test.setTimeout(120_000);
  await signIn(page, 'admin', ADMIN);
  const name = `Essai suppression ${Date.now()}`;
  const made = await client(page, name, [2019, 2020, 2025]);
  await call(page, 'put', `/tenants/${made.id}/retention`, { years: 10, fiscal_end_month: 12 });
  await call(page, 'post', `/tenants/${made.id}/holds`, { tenant: true, reason: 'Essai de gel' });
  await call(page, 'delete', made.role);

  await page.goto(`${APPS.admin}/clients/${made.id}`);
  // Sans rôle : ni ajout ni lecture, mais supprimer.
  await expect(page.getByRole('table').first()).toBeVisible();
  await expect(page.getByRole('button', { name: 'Ajouter une boîte' })).toHaveCount(0);
  await menu(page, 'Ancienne boîte', 'Supprimer l’archive…');
  const blocked = page.getByRole('dialog', { name: 'Suppression impossible' });
  await expect(blocked.getByText('Sur tout le client : Essai de gel')).toBeVisible();
  await expect(blocked.getByText('Conservation de 10 ans')).toBeVisible();
  await shot(page, 'admin-suppression-bloquee');
  await blocked.getByRole('button', { name: 'Lever le gel « Essai de gel »' }).click();
  await expect(blocked.getByText('Gel juridique')).toHaveCount(0);
  await blocked.getByRole('button', { name: 'Lever la conservation' }).click();
  const confirm = page.getByRole('alertdialog');
  await confirm.getByRole('textbox').fill('Vieil import');
  await shot(page, 'admin-suppression-levee');
  await confirm.getByRole('button', { name: 'Supprimer définitivement' }).click();
  await expect(page.getByText('« Vieil import » est supprimé.')).toBeVisible({ timeout: 60_000 });
  const directory = await get<{ archives: unknown[] }[]>(
    page,
    'admin',
    `/tenants/${made.id}/account-directory`,
  );
  expect(directory[0]?.archives).toEqual([]);

  // Puis la boîte, et le client lui-même.
  await menu(page, 'Ancienne boîte', 'Supprimer la boîte…');
  await confirm.getByRole('textbox').fill('Ancienne boîte');
  await confirm.getByRole('button', { name: 'Supprimer définitivement' }).click();
  await expect(page.getByRole('button', { name: 'Actions : Ancienne boîte' })).toHaveCount(0);
  await page.getByRole('button', { name: 'Autres actions du client' }).click();
  await page.getByRole('menuitem', { name: 'Supprimer le client…' }).click();
  await confirm.getByRole('textbox').fill(name);
  await confirm.getByRole('button', { name: 'Supprimer', exact: true }).click();
  await expect(page.getByRole('link', { name: new RegExp(name) })).toHaveCount(0);
});

test('vieux mails : aperçu, activation, passage, import refusé, coupure', async ({ page, watch }) => {
  test.setTimeout(180_000);
  await signIn(page, 'admin', ADMIN);
  const name = `Essai vieux mails ${Date.now()}`;
  const made = await client(page, name, [2009, 2010, 2011, 2025, 2026]);
  const count = async () =>
    (await get<{ messages: number }>(page, 'admin', `/tenants/${made.id}/archives/${made.archive}/stats`))
      .messages;
  expect(await count()).toBe(5);

  await page.goto(`${APPS.admin}/clients/${made.id}`);
  await expect(page.getByRole('table').first()).toBeVisible();
  await page.getByRole('button', { name: 'Autres actions du client' }).click();
  await page.getByRole('menuitem', { name: 'Vieux mails de l’archive…' }).click();
  const panel = page.getByRole('dialog', { name: 'Vieux mails de l’archive' });
  await expect(panel.getByText('Coupée')).toBeVisible();
  await panel.getByRole('textbox', { name: 'Supprimer après' }).fill('10');
  await panel.getByRole('button', { name: 'Aperçu' }).click();
  await expect(panel.getByText('Aperçu à 10 ans')).toBeVisible();
  await expect(panel).toContainText(/3 mails/);
  await expect(panel).toContainText('sauvegardes');
  await shot(page, 'admin-vieux-apercu');
  await panel.getByRole('button', { name: 'Activer' }).click();
  const confirm = page.getByRole('alertdialog');
  await confirm.getByRole('textbox').fill(name);
  await confirm.getByRole('button', { name: 'Activer' }).click();
  await expect(panel.getByText('Plus de 10 ans')).toBeVisible();
  // Le passage part aussitôt ; la fenêtre le relit seule.
  await expect(panel.getByText('3 mails supprimés', { exact: false })).toBeVisible({ timeout: 90_000 });
  await expect.poll(count, { timeout: 60_000 }).toBe(2);
  await shot(page, 'admin-vieux-actif');
  await panel.getByRole('button', { name: 'Fermer' }).click();
  await expect(page.getByRole('button', { name: 'Mails de plus de 10 ans supprimés' })).toBeVisible();

  // Le même fichier revient : refusé sans la case, et les mails déjà supprimés ne reviennent pas.
  watch.expected.push(`409 /api/v1/tenants/${made.id}/archives/${made.archive}/import`);
  await page.getByRole('button', { name: 'Importer', exact: true }).click();
  const dialog = page.getByRole('dialog');
  const chooser = page.waitForEvent('filechooser');
  await dialog.getByRole('button', { name: 'Choisir des fichiers' }).click();
  await (await chooser).setFiles({ name: 'vieux.mbox', mimeType: 'application/mbox', buffer: made.file });
  await dialog.getByRole('button', { name: 'Importer', exact: true }).click();
  await expect(dialog).toContainText('plus de 10 ans');
  await shot(page, 'admin-vieux-import-refuse');
  await dialog.getByText('Importer quand même').click();
  await dialog.getByRole('button', { name: 'Importer', exact: true }).click();
  const report = dialog.getByRole('region', { name: 'Rapport' });
  await expect(report).toContainText(/Trop anciens\s*3/);
  await dialog.getByRole('button', { name: 'Fermer' }).click();
  expect(await count()).toBe(2);

  await page.getByRole('button', { name: 'Mails de plus de 10 ans supprimés' }).click();
  await panel.getByRole('button', { name: 'Couper' }).click();
  await expect(panel.getByText('Coupée')).toBeVisible();
});
