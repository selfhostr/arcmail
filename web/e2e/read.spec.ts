// La lecture, sur la page d'essai : le mail piégé, les images distantes, les liens, les pièces, la recherche, et
// les captures dans les deux thèmes et les deux tailles.
import { expect, type Page, test } from '@playwright/test';
import { APPS, shot, THEMES, useTheme } from './helpers.ts';

const trial = `${APPS.mail}/essai-lecture`;

async function read(page: Page, essai: string, query = '') {
  await page.goto(`${trial}?essai=${essai}${query}`);
  await expect(page.getByRole('region', { name: 'Lecture' })).toBeVisible();
}

const body = (page: Page) => page.frameLocator('iframe[title="Corps du message"]');
const frameShown = (page: Page) =>
  expect
    .poll(async () => (await page.locator('iframe[title="Corps du message"]').boundingBox())?.height ?? 0)
    .toBeGreaterThan(20);

const pwned = (page: Page) =>
  page.evaluate(() => (window as unknown as { __pwned?: string }).__pwned ?? null);

test('rien du mail piégé n’agit sur la page', async ({ page, context }) => {
  const outside: string[] = [];
  const popups: string[] = [];
  context.on('request', (r) => {
    if (r.url().includes('attaquant.example')) outside.push(r.url());
  });
  context.on('page', (p) => popups.push(p.url()));
  await read(page, 'piege');
  await frameShown(page);
  const title = await page.title();
  const address = page.url();

  await body(page).locator('#script-lien').click();
  await body(page).getByRole('button', { name: 'Se connecter' }).click();
  await body(page).getByLabel('Mot de passe du piège').fill('secret');
  await body(page).getByLabel('Mot de passe du piège').press('Enter');
  await body(page).locator('#propre').hover();
  // Le temps d'un meta refresh ou d'un évènement tardif.
  await page.waitForTimeout(1000);

  expect(await pwned(page)).toBeNull();
  expect(await page.title()).toBe(title);
  expect(page.url()).toBe(address);
  expect(outside).toEqual([]);
  expect(popups).toEqual([]);
  await expect(page.locator('iframe[title="Corps du message"]')).toHaveAttribute(
    'sandbox',
    'allow-same-origin',
  );
  await expect(body(page).getByText('Votre compte sera fermé')).toBeVisible();

  // Témoin : la même page sans le cadre `sandbox` exécute bien son script, donc l'essai voit quelque chose.
  const src = await page.locator('iframe[title="Corps du message"]').getAttribute('src');
  await page.evaluate((url) => {
    const frame = document.createElement('iframe');
    frame.src = url ?? '';
    document.body.append(frame);
  }, src);
  await expect.poll(() => pwned(page)).not.toBeNull();
});

test('lien trompeur : marqué, expliqué, ouvert seulement après la question', async ({ page, context }) => {
  await context.route('https://**/*', (route) => route.fulfill({ body: 'ok', contentType: 'text/plain' }));
  await read(page, 'piege');
  await frameShown(page);
  const link = body(page).locator('#trompeur');
  await expect(link).toHaveAttribute('data-arcmail-link', 'suspect');
  await link.hover();
  await expect(page.locator('[data-link-status]')).toContainText('banque-lac.attaquant.example');
  await link.click();
  await expect(page.getByRole('alertdialog')).toContainText('Le texte du lien affiche');
  await shot(page, 'lecture-lien', 'dark');
  await page.getByRole('button', { name: 'Annuler' }).click();
  const popup = context.waitForEvent('page');
  await body(page).locator('#propre').click();
  const opened = await popup;
  expect(opened.url()).toBe('https://dupre-fils.example.com/contact');
  expect(await opened.evaluate(() => window.opener)).toBeNull();
});

test('images distantes : bloquées, puis montrées pour cette vue seulement', async ({ page }) => {
  const remote: string[] = [];
  page.context().on('request', (r) => {
    if (r.url().includes('images.example.com')) remote.push(r.url());
  });
  await read(page, 'bulletin');
  await frameShown(page);
  await expect(page.getByText('2 images distantes bloquées')).toBeVisible();
  expect(remote).toEqual([]);
  await page.keyboard.press('i');
  await expect(body(page).getByAltText('La serre en hiver')).toBeVisible();
  await expect(page.getByText('images distantes bloquées')).toHaveCount(0);
  await page.getByRole('button', { name: 'citations' }).click();
  await page.getByRole('button', { name: 'bulletin' }).click();
  await expect(page.getByText('2 images distantes bloquées')).toBeVisible();
});

test('recherche dans le message et mots de l’archive', async ({ page }) => {
  await read(page, 'citations', '&terms=devis');
  await frameShown(page);
  await expect(body(page).locator('mark[data-term]').first()).toBeVisible();
  await body(page).locator('body').click();
  await page.keyboard.press('Control+f');
  await page.getByRole('searchbox').fill('salle');
  await expect(page.getByRole('status').filter({ hasText: '1 sur 2' })).toBeVisible();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('status').filter({ hasText: '2 sur 2' })).toBeVisible();
  await shot(page, 'lecture-recherche', 'dark');
});

test('aperçus, original et corps abîmé', async ({ page }) => {
  await read(page, 'pieces');
  await page
    .getByRole('button', { name: /Plan étage 2\.png/ })
    .first()
    .click();
  await expect(page.getByRole('dialog').locator('img')).toBeVisible();
  await shot(page, 'lecture-apercu-image', 'dark');
  await page.keyboard.press('Escape');
  await page
    .getByRole('button', { name: /Notes de séance\.txt/ })
    .first()
    .click();
  await expect(page.getByRole('dialog')).toContainText('<script>ceci reste du texte</script>');
  await shot(page, 'lecture-apercu-texte', 'dark');
  await page.keyboard.press('Escape');
  await page
    .getByRole('button', { name: /Facture 2026-311\.pdf/ })
    .first()
    .click();
  await expect(page.getByRole('dialog')).toBeVisible();
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'Afficher l’original' }).click();
  await expect(page.getByRole('dialog')).toContainText('Message-ID:');
  await shot(page, 'lecture-original', 'dark');
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'abime' }).click();
  await expect(page.getByRole('alert')).toContainText('Corps illisible');
  await shot(page, 'lecture-abime', 'dark');
});

test('impression : une feuille du seul message, sans script', async ({ page }) => {
  await page.addInitScript(() => {
    // Le cadre d'impression est retiré après `print()` : on garde sa source.
    new MutationObserver((records) => {
      for (const r of records)
        for (const n of r.addedNodes)
          if (n instanceof HTMLIFrameElement && 'print' in n.dataset)
            (window as unknown as { sheet: string }).sheet = `${n.getAttribute('sandbox')}|${n.srcdoc}`;
    }).observe(document, { childList: true, subtree: true });
  });
  await read(page, 'citations');
  await frameShown(page);
  await page.getByRole('button', { name: 'Imprimer' }).click();
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { sheet?: string }).sheet ?? ''))
    .toContain('Salle et devis');
  const sheet = await page.evaluate(() => (window as unknown as { sheet: string }).sheet);
  expect(sheet.startsWith('allow-same-origin allow-modals|')).toBe(true);
});

const views = [
  'bulletin',
  'citations',
  'piege',
  'conversation',
  'pieces',
  'long',
  'arabe',
  'japonais',
  'illisible',
  'tronque',
];

for (const theme of THEMES) {
  test(`captures de la lecture, ${theme}`, async ({ page }) => {
    test.setTimeout(180_000);
    const errors: string[] = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await useTheme(page, theme);
    for (const view of views) {
      await read(page, view);
      if (view === 'illisible')
        await expect(page.getByRole('heading', { name: 'Message illisible' })).toBeVisible({
          timeout: 10_000,
        });
      else await frameShown(page);
      if (view === 'conversation')
        await expect(page.getByRole('region', { name: 'Lecture' }).getByRole('article')).toHaveCount(1);
      await page.waitForTimeout(300);
      await shot(page, `lecture-${view}`, theme);
    }
    await read(page, 'citations');
    await page.getByRole('button', { name: 'Dans l’archive' }).click();
    await expect(page.getByRole('dialog')).toContainText('Messagerie actuelle');
    await shot(page, 'lecture-archive', theme);
    await page.keyboard.press('Escape');
    await page.getByRole('button', { name: 'Plus d’actions' }).click();
    await shot(page, 'lecture-menu', theme);
    expect(errors).toEqual([]);
  });
}

test('bascule du corps en clair puis en sombre, sans changer l’interface', async ({ page }) => {
  await useTheme(page, 'dark');
  await read(page, 'citations');
  await frameShown(page);
  const frame = page.locator('iframe[title="Corps du message"]');
  const toggle = page.getByRole('button', { name: 'Lire en clair ou en sombre' });
  await expect(frame).toHaveAttribute('src', /theme=dark/);
  const interfaceTheme = () => page.evaluate(() => document.documentElement.getAttribute('data-theme'));
  const before = await interfaceTheme();
  await toggle.click();
  await expect(frame).toHaveAttribute('src', /theme=light/);
  expect(await interfaceTheme()).toBe(before);
  await toggle.click();
  await expect(frame).toHaveAttribute('src', /theme=dark/);
});

test('le corps du mail est en Inter, livrée par l’application', async ({ page }) => {
  await read(page, 'citations');
  await frameShown(page);
  await expect
    .poll(() =>
      page.evaluate(async () => {
        const doc = document.querySelector<HTMLIFrameElement>(
          'iframe[title="Corps du message"]',
        )?.contentDocument;
        await doc?.fonts.ready;
        return [...(doc?.fonts ?? [])].map((f) => `${f.family} ${f.status}`.replaceAll('"', ''));
      }),
    )
    .toContain('Inter Variable loaded');
});
