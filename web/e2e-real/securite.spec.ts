import { APPS, cabinet, expect, get, search, shot, signIn, test } from './helpers.ts';

test('un fichier absent de assets/ rend 404, une page inconnue rend l’application', async ({ request }) => {
  for (const url of Object.values(APPS)) {
    const absent = await request.get(`${url}/assets/absent-0000.js`);
    expect(absent.status()).toBe(404);
    const unknown = await request.get(`${url}/nulle-part`);
    expect(unknown.status()).toBe(200);
    expect(unknown.headers()['content-type']).toContain('text/html');
    expect(unknown.headers()['cache-control']).toBe('no-cache');
    expect(unknown.headers()['content-security-policy']).toContain("default-src 'none'");
  }
});

// Ce que fait l'aperçu (`Preview.tsx`) : les octets de la pièce, un blob `application/pdf`, un cadre. La politique
// de la page dit `default-src 'none'`, donc `object-src` aussi : il faut le voir dans un vrai navigateur.
test('un PDF s’affiche dans un cadre blob sous la CSP du serveur', async ({ page, browserName }) => {
  // Ce témoin lit le lecteur de PDF de Chromium (une extension) ; WebKit refuse ce cadre (voir `engine.ts`).
  test.skip(browserName !== 'chromium', 'lecteur de PDF propre à Chromium');
  await signIn(page, 'mail');
  const tenant = await cabinet(page);
  const hit = (await search(page, tenant, '"toutes les pièces"')).hits[0];
  const base = `/tenants/${tenant}/messages/${hit?.id}`;
  const view = await get<{ attachments: { ordinal: number; filename: string }[] }>(page, 'mail', base);
  const pdf = view.attachments.find((a) => a.filename.endsWith('.pdf'));
  expect(await page.evaluate(() => navigator.pdfViewerEnabled)).toBe(true);
  await page.evaluate(async (href) => {
    const bytes = await (await fetch(href)).arrayBuffer();
    const frame = document.createElement('iframe');
    frame.src = URL.createObjectURL(new Blob([bytes], { type: 'application/pdf' }));
    frame.style.cssText = 'position:fixed;inset:40px;width:1360px;height:820px;z-index:999';
    document.body.append(frame);
  }, `/api/v1${base}/attachments/${pdf?.ordinal}`);
  await expect.poll(() => page.frames().some((f) => f.url().startsWith('chrome-extension://'))).toBe(true);
  await page.waitForTimeout(2000);
  await shot(page, 'mail-pdf');
});

// Témoin : sans lui, « aucun refus » ne prouverait rien.
test('la surveillance voit bien un refus de la CSP et une erreur de console', async ({ page, watch }) => {
  await page.goto(APPS.mail);
  await expect(page.getByRole('heading', { name: 'Connexion' })).toBeVisible();
  expect(watch.problems).toEqual([]);
  await page.evaluate(() => {
    const script = document.createElement('script');
    script.textContent = 'window.__inline = true';
    document.body.append(script);
  });
  await expect.poll(() => watch.problems.some((p) => p.startsWith('CSP : script-src'))).toBe(true);
  await expect.poll(() => watch.problems.some((p) => p.startsWith('console : '))).toBe(true);
  watch.problems.length = 0;
});
