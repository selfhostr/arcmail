// La consultation par l'API, avec la session de la page. Les écrans (liste, recherche, lecture) s'ajoutent ici à
// mesure qu'ils arrivent dans `main`.
import { APPS, cabinet, expect, get, search, shot, signIn, test } from './helpers.ts';

type Account = { id: number; address: string };
type Archive = { id: number; account: number; name: string };
type Folder = { id: number; path: string[] };
type Page_ = { items: { id: number; subject: string }[]; next?: string | null };
type Message = { attachments: { ordinal: number; filename: string | null; content_type: string }[] };

test('comptes, archives, dossiers et liste', async ({ page }) => {
  await signIn(page, 'mail');
  await expect(page.getByRole('navigation', { name: 'Comptes' })).toContainText('Camille Aubert');
  await shot(page, 'mail-accueil');
  const tenant = `/tenants/${await cabinet(page)}`;
  const accounts = await get<Account[]>(page, 'mail', `${tenant}/accounts`);
  expect(accounts).toHaveLength(3);
  const camille = accounts.find((a) => a.address.startsWith('camille'));
  const archives = await get<Archive[]>(page, 'mail', `${tenant}/archives?account=${camille?.id}`);
  expect(archives.map((a) => a.name).sort()).toEqual([
    'Ancien serveur',
    'Import 2019',
    'Messagerie actuelle',
  ]);
  const current = archives.find((a) => a.name === 'Messagerie actuelle');
  const folders = await get<Folder[]>(page, 'mail', `${tenant}/archives/${current?.id}/folders`);
  const paths = folders.map((f) => f.path.join('/'));
  expect(paths).toEqual(
    expect.arrayContaining(['INBOX', 'Sent', 'Clients/Dupré & Fils', 'Projets/Rénovation 2026']),
  );
  const inbox = folders.find((f) => f.path.join('/') === 'INBOX');
  const list = await get<Page_>(
    page,
    'mail',
    `${tenant}/archives/${current?.id}/messages?folder=${inbox?.id}&limit=50`,
  );
  expect(list.items).toHaveLength(50);
  expect(list.next).toBeTruthy();
});

test('recherche, message et pièces jointes', async ({ page }) => {
  await signIn(page, 'mail');
  const id = await cabinet(page);
  for (const text of ['契約書の修正版', 'محضر الاجتماع', 'abîmé', 'Menuiserie'])
    await expect
      .poll(async () => (await search(page, id, text)).hits.length, { message: text })
      .toBeGreaterThan(0);
  const found = await search(page, id, '"toutes les pièces"');
  expect(found.complete).toBe(true);
  const message = found.hits[0];
  const base = `/tenants/${id}/messages/${message?.id}`;
  const view = await get<Message>(page, 'mail', base);
  expect(view.attachments.map((a) => a.filename)).toEqual(
    expect.arrayContaining(['Facture 2026-0311.pdf', 'Plan étage 2.png', 'Budget 2027.xlsx', 'Annexes.zip']),
  );
  for (const file of view.attachments) {
    const response = await page.request.get(`${APPS.mail}/api/v1${base}/attachments/${file.ordinal}`);
    expect(response.status(), file.filename ?? '').toBe(200);
    expect((await response.body()).byteLength).toBeGreaterThan(20);
  }
});
