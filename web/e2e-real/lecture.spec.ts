// La page que le serveur rend pour le corps d'un mail, dans le même cadre que celui de l'interface
// (`BodyFrame.tsx` : `sandbox="allow-same-origin"`), sous la vraie CSP. Les écrans sont essayés dans
// `ecrans.spec.ts`.
import type { Page } from '@playwright/test';
import { APPS, cabinet, expect, get, search, shot, signIn, test } from './helpers.ts';

async function find(page: Page, tenant: string, text: string) {
  const hit = (await search(page, tenant, text)).hits[0];
  expect(hit, text).toBeTruthy();
  return `/tenants/${tenant}/messages/${hit?.id}`;
}

const rendered = (base: string, query = 'theme=dark') => `/api/v1${base}/render?${query}`;

async function frame(page: Page, src: string) {
  await page.evaluate((url) => {
    document.querySelector('#essai')?.remove();
    const frame = document.createElement('iframe');
    frame.id = 'essai';
    frame.title = 'Corps du message';
    frame.setAttribute('sandbox', 'allow-same-origin');
    frame.referrerPolicy = 'no-referrer';
    frame.style.cssText = 'position:fixed;left:40px;top:40px;width:900px;height:800px;z-index:999;border:0';
    frame.src = url;
    document.body.append(frame);
    return new Promise((done) => {
      frame.onload = done;
    });
  }, src);
  return page.frameLocator('#essai');
}

const inFrame = <T>(page: Page, script: (doc: Document) => T | Promise<T>) =>
  page
    .frames()
    .find((f) => f.url().includes('/render?'))
    ?.evaluate(`(${script.toString()})(document)`) as Promise<T>;

const images = (doc: Document) =>
  [...doc.images].map((i) => ({ alt: i.alt, scheme: i.src.split(':')[0], width: i.naturalWidth }));

test('bulletin : images intégrées, images distantes bloquées, police de l’interface', async ({
  page,
  context,
  watch,
}) => {
  await signIn(page, 'mail');
  const tenant = await cabinet(page);
  const base = await find(page, tenant, '"La serre ouvre ses portes"');

  const body = await frame(page, rendered(base));
  await expect(body.getByRole('heading', { name: /Nouvelles de/ })).toBeVisible();
  await expect(body.locator('meta[name="arcmail-remote-images"]')).toHaveAttribute('content', '2');
  await expect
    .poll(async () => (await inFrame(page, images)).filter((i) => i.width > 0))
    .toEqual([{ alt: 'Les Jardins du Lac', scheme: 'data', width: 600 }]);
  const fonts = () =>
    inFrame(page, async (doc) => {
      await doc.fonts.ready;
      return [...doc.fonts].map((f) => `${f.family} ${f.status}`.replaceAll('"', ''));
    });
  await expect.poll(fonts).toContainEqual(expect.stringMatching(/Inter.* loaded/));
  await shot(page, 'lecture-bulletin');

  // Demandées pour cette vue : elles partent, et elles seules. La requête est coupée ici.
  const asked: string[] = [];
  watch.outside.push('images.example.com', 'suivi.example.com');
  await context.route(/https:\/\/(images|suivi)\.example\.com\//, (route) => {
    asked.push(new URL(route.request().url()).hostname);
    return route.fulfill({ contentType: 'image/gif', body: Buffer.from('R0lGODlhAQABAAAAACw=', 'base64') });
  });
  await frame(page, rendered(base, 'theme=light&remote_images=1'));
  await expect.poll(() => asked.sort()).toEqual(['images.example.com', 'suivi.example.com']);
});

test('mail piégé : rien n’arrive dans la page, rien ne s’exécute', async ({ page }) => {
  await signIn(page, 'mail');
  const base = await find(page, await cabinet(page), '"Votre compte sera fermé"');
  const title = await page.title();

  const body = await frame(page, rendered(base));
  await expect(body.getByText('Votre compte sera fermé dans 24 heures.')).toBeVisible();
  await expect(
    body.locator('script, form, input, button, iframe, svg, object, meta[http-equiv="refresh"]'),
  ).toHaveCount(0);
  const hostile = () =>
    inFrame(page, (doc) =>
      [...doc.querySelectorAll('*')].flatMap((e) =>
        [...e.attributes]
          .filter((a) => a.name.startsWith('on') || a.value.trim().toLowerCase().startsWith('javascript:'))
          .map((a) => `${e.tagName} ${a.name}`),
      ),
    );
  expect(await hostile()).toEqual([]);
  // Le temps d'un évènement tardif.
  await page.waitForTimeout(1000);
  const pwned = () => page.evaluate(() => (window as unknown as { __pwned?: string }).__pwned ?? null);
  expect(await pwned()).toBeNull();
  expect(await page.title()).toBe(title);
  await shot(page, 'lecture-piege');

  // Ouverte seule, hors de tout cadre, la page reste enfermée par sa CSP.
  const response = await page.goto(`${APPS.mail}${rendered(base)}`);
  expect(response?.headers()['content-security-policy']).toContain("script-src 'none'");
  await page.waitForTimeout(500);
  expect(await pwned()).toBeNull();
  expect(page.url()).toContain('/render?');
});

test('message abîmé, japonais et arabe : la page se rend', async ({ page }) => {
  await signIn(page, 'mail');
  const tenant = await cabinet(page);
  for (const [text, expected, name] of [
    ['abîmé', 'puis la ligne', 'abime'],
    ['契約書の修正版', '第三条', 'japonais'],
    ['محضر الاجتماع', 'البند الثالث', 'arabe'],
  ] as const) {
    const body = await frame(page, rendered(await find(page, tenant, text)));
    await expect(body.getByText(expected)).toBeVisible();
    await shot(page, `lecture-${name}`);
  }
});

test('en-têtes, pièce affichée et pièces en une archive', async ({ page }) => {
  await signIn(page, 'mail');
  const base = await find(page, await cabinet(page), '"toutes les pièces"');
  const headers = await page.request.get(`${APPS.mail}/api/v1${base}/headers`);
  expect(headers.status()).toBe(200);
  expect(await headers.text()).toContain('Message-ID');
  const view = await get<{ attachments: { ordinal: number; filename: string }[] }>(page, 'mail', base);
  const pdf = view.attachments.find((a) => a.filename.endsWith('.pdf'));
  const shown = await page.request.get(`${APPS.mail}/api/v1${base}/attachments/${pdf?.ordinal}?inline=1`);
  expect(shown.headers()['content-type']).toBe('application/pdf');
  expect(shown.headers()['content-disposition']).toMatch(/^inline/);
  const zip = await page.request.get(`${APPS.mail}/api/v1${base}/attachments.zip`);
  expect(zip.status()).toBe(200);
  expect((await zip.body()).subarray(0, 2).toString()).toBe('PK');
});
