import { APPS, expect, shot, signIn, test } from './helpers.ts';

const PAGES = [
  ['/clients', 'clients'],
  ['/server', 'serveur'],
  ['/settings', 'reglages'],
] as const;

test('les trois pages de l’administration s’ouvrent sans erreur', async ({ page }) => {
  await signIn(page, 'admin');
  for (const [path, name] of PAGES) {
    await page.goto(`${APPS.admin}${path}`);
    await expect(page.getByRole('banner')).toBeVisible();
    await expect(page.getByRole('heading', { name: 'Page introuvable' })).toHaveCount(0);
    await page.waitForLoadState('networkidle');
    await expect(page.getByRole('main').getByRole('alert')).toHaveCount(0);
    await shot(page, `admin-${name}`);
  }
});
