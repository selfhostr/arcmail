// Les écrans de la consultation sur le vrai serveur : la colonne, la liste, la recherche et la lecture.
import { readFile } from 'node:fs/promises';
import type { Locator, Page } from '@playwright/test';
import { APPS, cabinet, expect, get, READER, shot, signIn, signOut, test } from './helpers.ts';

type Account = { id: number; name: string };
type Archive = { id: number; account: number; name: string };
type Folder = { id: number; path: string[]; messages: number };
type Me = { tenants: { id: string; name: string }[] };

const list = (page: Page) => page.getByRole('region', { name: 'Liste des messages' });
const reading = (page: Page) => page.getByRole('region', { name: 'Lecture' });
const body = (page: Page) => page.frameLocator('iframe[title="Corps du message"]');
const box = (page: Page) => page.getByRole('searchbox', { name: 'Rechercher' });

/** Cherche, puis ouvre le premier résultat dont la ligne porte ce texte. */
async function open(page: Page, query: string, subject: string) {
  await box(page).fill(query);
  await box(page).press('Enter');
  await list(page).getByRole('link', { name: subject }).first().click();
  await expect(reading(page).getByRole('heading', { level: 2 }).first()).toContainText(subject);
}

/** Tous les dossiers de tous les comptes, avec ce que l'API en dit. */
async function everyFolder(page: Page) {
  const me = await get<Me>(page, 'mail', '/auth/me');
  const found: { tenant: string; account: string; archive: Archive; folder: Folder }[] = [];
  for (const tenant of me.tenants) {
    const base = `/tenants/${tenant.id}`;
    const accounts = await get<Account[]>(page, 'mail', `${base}/accounts`);
    const archives = await get<Archive[]>(page, 'mail', `${base}/archives`);
    for (const archive of archives) {
      const account = accounts.find((a) => a.id === archive.account)?.name ?? '';
      for (const folder of await get<Folder[]>(page, 'mail', `${base}/archives/${archive.id}/folders`))
        found.push({ tenant: tenant.id, account, archive, folder });
    }
  }
  return found;
}

/** Fait défiler jusqu'à ce que plus rien ne se charge. */
async function toEnd(scroller: Locator) {
  let still = 0;
  let last = '';
  while (still < 4) {
    const now = await scroller.evaluate((region) => {
      const el = [...region.querySelectorAll('*')].find(
        (e) => e.scrollHeight > e.clientHeight + 10 && getComputedStyle(e).overflowY !== 'visible',
      );
      if (!el) return 'court';
      el.scrollTop = el.scrollHeight;
      return `${el.scrollHeight}:${Math.round(el.scrollTop)}`;
    });
    still = now === last ? still + 1 : 0;
    last = now;
    await scroller.page().waitForTimeout(250);
  }
}

test('colonne : chaque compte et chaque dossier affiche sa liste', async ({ page }) => {
  test.setTimeout(240_000);
  await signIn(page, 'mail');
  const folders = await everyFolder(page);
  expect(folders.length).toBeGreaterThan(20);
  const broken: string[] = [];
  for (const { tenant, account, archive, folder } of folders) {
    await page.goto(`${APPS.mail}/t/${tenant}/archives/${archive.id}/folders/${folder.id}`);
    const where = `${account} / ${archive.name} / ${folder.path.join('/')} (${folder.messages})`;
    const shown =
      folder.messages > 0 ? list(page).locator('[data-row]').first() : list(page).getByText('Aucun message');
    await shown.waitFor({ timeout: 10_000 }).catch(() => broken.push(where));
  }
  expect(broken).toEqual([]);
  // Et par la colonne, pour chaque compte du client affiché.
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  const nav = page.getByRole('navigation', { name: 'Comptes' });
  for (const name of ['Camille Aubert', 'Julien Morel', 'Comptabilité']) {
    await nav.getByRole('link', { name, exact: true }).click();
    await expect(page.getByRole('heading', { level: 1, name })).toBeAttached();
    await expect(list(page).locator('[data-row]').first()).toBeVisible();
  }
  await nav.getByRole('combobox', { name: 'Client' }).selectOption({ label: 'Régie des Tilleuls' });
  await expect(nav.getByRole('link', { name: 'Gérance', exact: true })).toBeVisible();
});

test('gros dossier : le défilement va jusqu’au dernier message', async ({ page }) => {
  test.setTimeout(240_000);
  await signIn(page, 'mail');
  const biggest = (await everyFolder(page)).sort((a, b) => b.folder.messages - a.folder.messages)[0];
  if (!biggest) throw new Error('aucun dossier');
  const { tenant, archive, folder } = biggest;
  await page.goto(`${APPS.mail}/t/${tenant}/archives/${archive.id}/folders/${folder.id}`);
  await expect(list(page).locator('[data-row]').first()).toBeVisible();
  await toEnd(list(page));
  await list(page).locator('[data-row] a').last().focus();
  await page.keyboard.press('Control+a');
  const count = await page.getByText(/sélectionnés?$/).textContent();
  expect(Number(count?.replace(/\D/g, '')), `${folder.path.join('/')} : tout est chargé`).toBe(
    folder.messages,
  );
  await shot(page, 'mail-fin-de-dossier');
});

test('liste : une ligne par mail, et le message ouvert seul', async ({ page }) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  // L'arrivée : la boîte de réception du premier compte.
  await expect(page.getByRole('heading', { level: 1, name: 'Réception' })).toBeAttached();
  await expect(page.getByText('Tous les messages')).toHaveCount(0);
  await box(page).fill('"assemblée du 14 janvier"');
  await box(page).press('Enter');
  await list(page).getByRole('link', { name: 'Assemblée des copropriétaires' }).first().click();
  await expect(body(page).locator('body')).toBeVisible();
  await expect(reading(page).getByRole('article')).toHaveCount(1);
  await expect(page.getByRole('button', { name: /^Conversation de/ })).toHaveCount(0);
  await shot(page, 'mail-liste-message');
});

// Ce que Safari dessinerait de lui-même : une liste déroulante à l'aspect du système, et sa propre croix.
test('listes déroulantes et champ de recherche : aux couleurs de l’application', async ({ page }) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  const tenant = page.getByRole('combobox', { name: 'Client' });
  await expect(tenant).toHaveCSS('appearance', 'none');
  await expect(tenant).toHaveCSS('background-image', /^url\("data:image\/svg/);
  await box(page).fill('devis');
  await shot(page, 'mail-champ-rempli');
});

test('recherche avec filtres et mot surligné', async ({ page }) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  await box(page).fill('devis');
  await box(page).press('Enter');
  const total = list(page)
    .getByRole('status')
    .filter({ hasText: /résultats?$/ });
  await expect(total).toBeVisible();
  const all = Number((await total.textContent())?.replace(/\D/g, ''));
  await expect(list(page).locator('mark').first()).toBeVisible();
  await page.getByRole('button', { name: 'Filtres' }).click();
  const panel = page.getByRole('region', { name: 'Filtres de recherche' });
  await panel.getByRole('combobox', { name: 'Compte' }).selectOption({ label: 'Julien Morel' });
  await expect.poll(async () => Number((await total.textContent())?.replace(/\D/g, ''))).toBeLessThan(all);
  await panel.getByRole('checkbox', { name: 'Avec pièce jointe' }).check();
  await expect(page.getByRole('button', { name: /Filtres, 2 actifs/ })).toBeVisible();
  await panel.getByRole('button', { name: 'Fermer les filtres' }).click();
  await list(page).locator('[data-row] a').first().click();
  await expect(body(page).locator('body')).toBeVisible();
  await expect(reading(page).getByRole('heading', { level: 2 }).first()).toBeVisible();
  await shot(page, 'mail-recherche');
});

test('japonais, arabe, message abîmé', async ({ page }) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  for (const [query, subject, text, name] of [
    ['契約書の修正版', '契約書の修正版をお送りします', '第三条', 'japonais'],
    ['محضر الاجتماع', 'محضر الاجتماع ومسودة العقد', 'البند الثالث', 'arabe'],
    ['abîmé', 'Message abîmé en route', 'puis la ligne', 'abime'],
  ] as const) {
    await open(page, query, subject);
    await expect(body(page).getByText(text)).toBeVisible();
    await shot(page, `mail-${name}`);
  }
});

test('bulletin : « Afficher les images »', async ({ page, context, watch }) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  await open(page, '"La serre ouvre ses portes"', 'Les nouvelles de');
  await expect(reading(page).getByText('2 images distantes bloquées')).toBeVisible();
  const inline = () =>
    body(page)
      .getByRole('img', { name: 'Les Jardins du Lac' })
      .evaluate((i: HTMLImageElement) => i.naturalWidth);
  await expect.poll(inline).toBe(600);
  await shot(page, 'mail-bulletin');
  const asked: string[] = [];
  watch.outside.push('images.example.com', 'suivi.example.com');
  await context.route(/https:\/\/(images|suivi)\.example\.com\//, (route) => {
    asked.push(new URL(route.request().url()).hostname);
    return route.fulfill({ contentType: 'image/gif', body: Buffer.from('R0lGODlhAQABAAAAACw=', 'base64') });
  });
  await reading(page).getByRole('button', { name: 'Afficher les images' }).click();
  await expect.poll(() => asked.sort()).toEqual(['images.example.com', 'suivi.example.com']);
  await expect.poll(inline).toBe(600);
  await shot(page, 'mail-bulletin-images');
});

test('pièces jointes en ZIP, par le bouton', async ({ page }) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  await open(page, '"Douze pièces annoncées"', 'Douze pièces pour le dossier');
  // Un fichier risqué est joint : le téléchargement se confirme d'abord.
  await reading(page).getByRole('button', { name: 'Tout enregistrer' }).click();
  const confirm = page.getByRole('alertdialog');
  await expect(confirm).toContainText('installateur.pdf.exe');
  await shot(page, 'mail-zip');
  const download = page.waitForEvent('download');
  await confirm.getByRole('button', { name: 'Télécharger quand même' }).click();
  const zip = await readFile(await (await download).path());
  expect(zip.subarray(0, 2).toString()).toBe('PK');
  // Fin de l'archive : sa table annonce les douze fichiers.
  const end = zip.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
  expect(end).toBeGreaterThan(0);
  expect(zip.readUInt16LE(end + 10)).toBe(12);
});

test('impression d’un message d’une conversation : lui seul', async ({ page }) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  await open(page, '"assemblée du 14 janvier"', 'Assemblée des copropriétaires');
  // La fenêtre d'impression du navigateur est remplacée : on lit la feuille au moment de l'appel.
  await page.evaluate(() => {
    new MutationObserver((changes) => {
      for (const node of changes.flatMap((c) => [...c.addedNodes])) {
        if (!(node instanceof HTMLIFrameElement) || node.dataset.print === undefined) continue;
        node.addEventListener('load', () => {
          const win = node.contentWindow as Window;
          win.print = () => {
            const doc = node.contentDocument as Document;
            (window as unknown as { __sheet: object }).__sheet = {
              heads: doc.querySelectorAll('.head').length,
              bodies: [...doc.querySelectorAll('.mail')].map(
                (m) => m.shadowRoot?.querySelector('body')?.textContent?.trim().length ?? 0,
              ),
            };
            win.dispatchEvent(new Event('afterprint'));
          };
        });
      }
    }).observe(document.body, { childList: true });
  });
  await reading(page).getByRole('button', { name: 'Imprimer', exact: true }).click();
  const sheet = () =>
    page.evaluate(() => (window as unknown as { __sheet?: { heads: number; bodies: number[] } }).__sheet);
  await expect.poll(async () => (await sheet())?.heads).toBe(1);
  expect((await sheet())?.bodies.every((length) => length > 0)).toBe(true);
});

test('déconnexion : la session ne sert plus', async ({ page, context, watch }) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  await expect(list(page).locator('[data-row]').first()).toBeVisible();
  const cookies = await context.cookies();
  await signOut(page);
  watch.expected.push('401 /api/v1/auth/me');
  // Le cookie d'avant, rejoué : la session est fermée sur le serveur, pas seulement dans le navigateur.
  await context.addCookies(cookies);
  expect((await page.request.get(`${APPS.mail}/api/v1/auth/me`)).status()).toBe(401);
  await page.goBack();
  await expect(page.getByRole('heading', { name: 'Connexion' })).toBeVisible();
  await expect(page.locator('[data-row]')).toHaveCount(0);
});

test('douze pièces jointes, aperçu d’un PDF et d’une image', async ({ page, browserName }) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  await open(page, '"Douze pièces annoncées"', 'Douze pièces pour le dossier');
  await expect(reading(page).getByRole('heading', { name: '12 pièces jointes' })).toBeVisible();
  const files = reading(page).getByRole('list', { name: 'Pièces jointes' });
  await expect(files.getByRole('listitem')).toHaveCount(12);
  await files.scrollIntoViewIfNeeded();
  await shot(page, 'mail-douze-pieces');
  await page.getByRole('button', { name: 'Aperçu de Facture 2026-0311.pdf' }).click();
  // WebKit n'affiche pas un blob dans un cadre sous `frame-ancestors 'none'` : un lien l'ouvre dans un onglet.
  if (browserName === 'webkit')
    await expect(page.getByRole('link', { name: 'Ouvrir le PDF' })).toHaveAttribute('href', /^blob:/);
  else await expect(page.getByRole('dialog').locator('iframe')).toHaveAttribute('src', /^blob:/);
  await page.waitForTimeout(1500);
  await shot(page, 'mail-pdf');
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'Aperçu de Plan étage 2.png' }).click();
  await expect
    .poll(() =>
      page
        .getByRole('dialog')
        .locator('img')
        .evaluate((i: HTMLImageElement) => i.naturalWidth),
    )
    .toBeGreaterThan(0);
  await page.keyboard.press('Escape');
});

test('mail piégé : rien ne s’exécute, le lien trompeur prévient', async ({
  page,
  context,
  browserName,
  watch,
}) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  await open(page, '"Votre compte sera fermé"', 'Votre compte sera fermé');
  await expect(body(page).getByText('Votre compte sera fermé dans 24 heures.')).toBeVisible();
  await expect(body(page).locator('script, form, input, button, iframe, svg, object')).toHaveCount(0);
  const url = page.url();
  const shown = 'https://www.banque-lac.example.com';
  // Sous WebKit, la page pose son propre bouton sur le lien (`LinkSpots.tsx`).
  if (browserName === 'webkit') await page.getByRole('button', { name: shown }).click();
  else await body(page).getByText(shown).click();
  await expect(page.getByRole('alertdialog')).toContainText('Ce lien ne mène peut-être pas où vous croyez');
  await shot(page, 'mail-piege');
  await page.getByRole('button', { name: 'Annuler' }).click();
  // Après une capture ou une recherche dans le cadre, les écouteurs que Playwright y a posés sont refusés au clic
  // (« Blocked script execution »), sous Chromium comme sous WebKit, y compris sur un cadre vide d'essai. Seules
  // les erreurs de ce clic-ci sont retirées ; ce qu'il ne doit pas faire est vérifié juste après.
  const before = watch.problems.length;
  await body(page).getByText('Cliquez ici').click();
  await page.waitForTimeout(1000);
  watch.problems.push(
    ...watch.problems.splice(before).filter((p) => !p.startsWith('console : Blocked script execution')),
  );
  expect(await page.evaluate(() => (window as unknown as { __pwned?: string }).__pwned ?? null)).toBeNull();
  expect(page.url()).toBe(url);
  expect(context.pages()).toHaveLength(1);
});

test('colonne repliée et thème clair', async ({ page }) => {
  await signIn(page, 'mail');
  await page.goto(`${APPS.mail}/t/${await cabinet(page)}`);
  await expect(list(page).locator('[data-row]').first()).toBeVisible();
  await page.keyboard.press('Control+b');
  const nav = page.getByRole('navigation', { name: 'Comptes' });
  await nav.getByRole('link', { name: 'Julien Morel', exact: true }).click();
  await expect(page.getByRole('heading', { level: 1, name: 'Julien Morel' })).toBeAttached();
  await shot(page, 'mail-colonne-repliee');
  await page.keyboard.press('Control+b');
  await page.evaluate(() => localStorage.setItem('arcmail.theme', 'light'));
  await page.reload();
  await list(page).locator('[data-row] a').first().click();
  await expect(body(page).locator('body')).toBeVisible();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
  await page.waitForTimeout(500);
  await shot(page, 'mail-clair');
});

test('julien.morel ne voit que son compte', async ({ page }) => {
  await signIn(page, 'mail', READER);
  const nav = page.getByRole('navigation', { name: 'Comptes' });
  await expect(nav.getByRole('link', { name: 'Julien Morel', exact: true })).toBeVisible();
  await expect(nav).not.toContainText('Camille');
  await expect(nav).not.toContainText('Comptabilité');
  await expect(nav.getByRole('combobox', { name: 'Client' })).toHaveCount(0);
  await box(page).fill('契約書の修正版');
  await box(page).press('Enter');
  await expect(list(page).getByText('Aucun résultat').first()).toBeVisible();
  await shot(page, 'mail-julien');
  await signOut(page);
});
