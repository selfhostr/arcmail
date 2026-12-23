// Le mode « dans Outlook » face à un faux hôte `window.chrome.webview`, sur le faux serveur : ce qui le déclenche,
// ce qui passe entre la page et le complément, et un mail hostile qui ne doit rien pouvoir dire à l'hôte.
import { expect, type Page, test } from '@playwright/test';
import { APPS, shot, signIn, THEMES, useTheme } from './helpers.ts';

const T = 'b1f0c2a4-0000-4000-8000-000000000001';

type Sent = { type: string; frame: boolean; [key: string]: unknown };
type Win = Window & { __posted: Sent[]; __host: (message: Record<string, unknown>) => void };

/** Comme WebView2 : `chrome.webview` dans chaque document. `answers` : l'hôte répond à l'annonce de la page. */
async function fakeHost(page: Page, answers = true) {
  await page.addInitScript((reply) => {
    const listeners: ((e: { data: unknown }) => void)[] = [];
    const top = window.top as unknown as Win;
    if (window === window.top) {
      top.__posted = [];
      top.__host = (message) => {
        for (const l of listeners) l({ data: { v: 1, ...message } });
      };
    }
    const chrome = ((window as unknown as { chrome?: object }).chrome ?? {}) as Record<string, unknown>;
    chrome.webview = {
      postMessage(message: Record<string, unknown>) {
        top.__posted.push({ ...message, frame: window !== window.top } as Sent);
        if (reply && message.type === 'arcmail.ready')
          setTimeout(() => top.__host({ type: 'arcmail.hello' }));
      },
      addEventListener(_: string, listener: (e: { data: unknown }) => void) {
        listeners.push(listener);
      },
    };
    (window as unknown as { chrome: unknown }).chrome = chrome;
  }, answers);
}

const posted = (page: Page, type?: string) =>
  page.evaluate(
    (wanted) => (window as unknown as Win).__posted.filter((m) => !wanted || m.type === wanted),
    type ?? null,
  );
const fromHost = (page: Page, message: Record<string, unknown>) =>
  page.evaluate((m) => (window as unknown as Win).__host(m), message);
const links = (page: Page) => page.getByRole('region', { name: 'Liste des messages' }).getByRole('link');
const restore = (page: Page) => page.getByRole('button', { name: 'Remettre dans un dossier' });

async function openFirst(page: Page) {
  await signIn(page, 'mail');
  await links(page).first().click();
  await expect(page.getByRole('region', { name: 'Lecture' })).toBeVisible();
}

/** Joue le complément qui récupère un message : redemande chaque morceau, rend les octets réunis. */
async function pull(page: Page, request: number, message: number) {
  const before = (await posted(page, 'arcmail.chunk')).length;
  await fromHost(page, { type: 'arcmail.fetch', request, tenant: T, message });
  const chunks: Buffer[] = [];
  for (let seq = 0; ; seq++) {
    await expect.poll(async () => (await posted(page, 'arcmail.chunk')).length).toBe(before + seq + 1);
    const chunk = (await posted(page, 'arcmail.chunk'))[before + seq] as Sent;
    expect(chunk).toMatchObject({ request, seq });
    chunks.push(Buffer.from(chunk.data as string, 'base64'));
    if (chunk.last) return Buffer.concat(chunks);
    await fromHost(page, { type: 'arcmail.next', request });
  }
}

test('navigateur ordinaire, ou hôte muet : rien de plus, même sur un faux message', async ({ page }) => {
  await openFirst(page);
  await expect(page.getByRole('button', { name: 'Ouvrir dans Outlook' })).toHaveCount(0);
  await fakeHost(page, false);
  await page.reload();
  await expect(page.getByRole('region', { name: 'Lecture' })).toBeVisible();
  expect(await posted(page, 'arcmail.ready')).toHaveLength(1);
  // Ni un `window.postMessage` ni une adresse ne valent l'hôte.
  await page.evaluate(() => window.postMessage({ type: 'arcmail.hello', v: 1 }, '*'));
  await page.goto(`${page.url()}&outlook=1`);
  await expect(page.getByRole('region', { name: 'Lecture' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Ouvrir dans Outlook' })).toHaveCount(0);
});

for (const theme of THEMES) {
  test(`actions et captures, ${theme}`, async ({ page }) => {
    await useTheme(page, theme);
    await fakeHost(page);
    await openFirst(page);
    for (const name of ['Ouvrir dans Outlook', 'Répondre', 'Transférer', 'Remettre dans un dossier'])
      await expect(page.getByRole('button', { name })).toBeVisible();
    await shot(page, `outlook-lecture-${theme}`, theme);

    await page.getByRole('button', { name: 'Ouvrir dans Outlook' }).click();
    const [action] = await posted(page, 'arcmail.action');
    expect(action).toMatchObject({ action: 'open', tenant: T, v: 1, frame: false });
    const [message] = (action?.messages ?? []) as number[];
    const raw = await page.evaluate(
      async (url) => (await fetch(url)).text(),
      `/api/v1/tenants/${T}/messages/${message}/raw`,
    );
    expect((await pull(page, 1, message as number)).toString()).toBe(raw);
    await fromHost(page, { type: 'arcmail.result', action: 'open', done: 1, total: 1 });
    await expect(page.getByText('Ouvert dans Outlook.')).toBeVisible();

    const picks = page
      .getByRole('region', { name: 'Liste des messages' })
      .getByRole('button', { name: /^Sélectionner/ });
    await picks.nth(1).click();
    await picks.nth(3).click({ modifiers: ['Shift'] });
    await restore(page).first().click();
    const many = (await posted(page, 'arcmail.action')).at(-1) as Sent;
    expect(many.action).toBe('restore');
    expect(new Set(many.messages as number[]).size).toBeGreaterThanOrEqual(3);
    await shot(page, `outlook-selection-${theme}`, theme);
    await fromHost(page, { type: 'arcmail.result', action: 'restore', done: 1, total: 3, code: 'outlook' });
    await expect(page.getByText('Outlook a refusé. 1 sur 3 remis.')).toBeVisible();
  });
}

test('un gros message passe en morceaux, s’arrête sur demande, et un absent est dit', async ({ page }) => {
  await fakeHost(page);
  // Un original de 1 Mio d'octets quelconques à la place de celui du faux serveur.
  await page.addInitScript(() => {
    const real = window.fetch.bind(window);
    window.fetch = (input, init) =>
      String(input).endsWith('/messages/4242/raw')
        ? Promise.resolve(new Response(new Uint8Array(1024 * 1024).map((_, i) => i % 251)))
        : real(input, init);
  });
  await openFirst(page);
  const bytes = await pull(page, 1, 4242);
  expect(bytes.length).toBe(1024 * 1024);
  expect(bytes.every((b, i) => b === i % 251)).toBe(true);
  expect(await posted(page, 'arcmail.chunk')).toHaveLength(3);

  await fromHost(page, { type: 'arcmail.fetch', request: 2, tenant: T, message: 4242 });
  await expect.poll(async () => (await posted(page, 'arcmail.chunk')).length).toBe(4);
  await fromHost(page, { type: 'arcmail.cancel', request: 2 });
  await fromHost(page, { type: 'arcmail.next', request: 2 });
  await page.waitForTimeout(300);
  expect(await posted(page, 'arcmail.chunk')).toHaveLength(4);

  await fromHost(page, { type: 'arcmail.fetch', request: 3, tenant: T, message: 999_999 });
  await expect.poll(() => posted(page, 'arcmail.fail')).toMatchObject([{ request: 3, code: 'not_found' }]);
});

test('le ruban ouvre la recherche, les filtres, le parcours ; avant connexion, après elle', async ({
  page,
}) => {
  await fakeHost(page);
  await page.goto(APPS.mail);
  await expect(page.getByRole('heading', { name: 'Connexion' })).toBeVisible();
  await fromHost(page, { type: 'arcmail.navigate', view: 'search', q: 'devis' });
  await page.getByLabel('Identifiant').fill('admin');
  await page.getByLabel('Mot de passe', { exact: true }).fill('arcmail-demo');
  await page.getByRole('button', { name: 'Se connecter' }).click();
  await expect(page).toHaveURL(/\/search\?q=devis$/);
  await expect(page.getByRole('searchbox')).toHaveValue('devis');
  await fromHost(page, { type: 'arcmail.navigate', view: 'browse' });
  // « Parcourir » mène à la page d'arrivée : la boîte de réception.
  await expect(page).toHaveURL(new RegExp(`/t/${T}/archives/1/folders/1$`));
  await fromHost(page, { type: 'arcmail.navigate', view: 'advanced' });
  await expect(page).toHaveURL(/\/search$/);
  await expect(page.getByRole('button', { name: /filtres/i, expanded: true })).toBeVisible();
  await shot(page, 'outlook-recherche-avancee', 'dark');
});

test('un corps de mail hostile ne dit rien à l’hôte', async ({ page }) => {
  await fakeHost(page);
  await openFirst(page);
  const frame = page.locator('iframe[title="Corps du message"]');
  await expect(frame).toBeVisible();
  const hostile = `<script>
    for (const w of [window, parent, top]) try { w.chrome.webview.postMessage({ type: 'arcmail.action', v: 1 }) } catch {}
    try { parent.postMessage({ type: 'arcmail.hello', v: 1 }, '*') } catch {}
  </script>
  <img src="x:" onerror="parent.chrome.webview.postMessage({ type: 'arcmail.chunk' })">
  <a id="go" href="javascript:parent.chrome.webview.postMessage({type:'arcmail.action'})">lien</a>
  <form action="javascript:top.chrome.webview.postMessage({type:'x'})"><button>envoyer</button></form>
  <p>mail hostile</p>`;
  const before = (await posted(page)).length;
  await frame.evaluate((f, html) => ((f as HTMLIFrameElement).srcdoc = html), hostile);
  const inside = page.frameLocator('iframe[title="Corps du message"]');
  await expect(inside.getByText('mail hostile')).toBeAttached();
  await inside.locator('#go').dispatchEvent('click');
  await inside.getByRole('button', { name: 'envoyer', includeHidden: true }).dispatchEvent('click');
  await page.waitForTimeout(500);
  expect((await posted(page)).slice(before)).toEqual([]);

  // Témoin : sans le bac à sable, la même page parle bien à l'hôte. L'essai voit donc quelque chose.
  await page.evaluate((html) => {
    const open = document.createElement('iframe');
    open.srcdoc = html;
    document.body.append(open);
  }, hostile);
  await expect.poll(async () => (await posted(page)).length).toBeGreaterThan(before);
});
