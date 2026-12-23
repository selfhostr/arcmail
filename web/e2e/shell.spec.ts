import { expect, test } from '@playwright/test';
import { APPS, shot, signIn, THEMES, useTheme } from './helpers.ts';

for (const app of ['mail', 'admin'] as const) {
  for (const theme of THEMES) {
    test(`${app} : connexion et cadre, ${theme}`, async ({ page }) => {
      const errors: string[] = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await useTheme(page, theme);
      await page.goto(APPS[app]);
      await expect(page.getByRole('heading', { name: 'Connexion' })).toBeVisible();
      // La connexion suit l'ordinateur, même quand l'autre thème est choisi.
      await page.emulateMedia({ colorScheme: theme === 'dark' ? 'light' : 'dark' });
      await expect(page.locator('body')).toHaveCSS(
        'background-color',
        theme === 'dark' ? 'rgb(252, 252, 252)' : 'rgb(7, 8, 10)',
      );
      await page.emulateMedia({ colorScheme: theme });
      await shot(page, `${app}-login`, theme);
      await signIn(page, app);
      await expect(page.locator('html')).not.toHaveAttribute(
        'data-theme',
        theme === 'dark' ? 'light' : 'dark',
      );
      await shot(page, `${app}-shell`, theme);
      await page.getByRole('button', { name: /Profil$/ }).click();
      await shot(page, `${app}-profile`, theme);
      await page.getByRole('menuitem', { name: app === 'mail' ? 'Réglages' : 'Mon compte' }).click();
      await expect(page.getByRole('dialog')).toBeVisible();
      await shot(page, `${app}-settings`, theme);
      await page.getByRole('button', { name: 'Changer' }).click();
      await expect(page.getByLabel('Mot de passe actuel')).toBeVisible();
      await shot(page, `${app}-password`, theme);
      expect(errors).toEqual([]);
    });
  }

  test(`${app} : mauvais mot de passe, page introuvable, déconnexion`, async ({ page }) => {
    await page.goto(APPS[app]);
    await page.getByLabel('Identifiant').fill('admin');
    await page.getByLabel('Mot de passe', { exact: true }).fill('faux');
    await page.getByRole('button', { name: 'Se connecter' }).click();
    await expect(page.getByRole('alert')).toContainText('Identifiant ou mot de passe incorrect.');
    await shot(page, `${app}-login-error`, 'dark');
    await signIn(page, app);
    await page.goto(`${APPS[app]}/nulle-part`);
    await expect(page.getByRole('heading', { name: 'Page introuvable' })).toBeVisible();
    await shot(page, `${app}-404`, 'dark');
    await page.goto(APPS[app]);
    await page.getByRole('button', { name: /Profil$/ }).click();
    await page.getByRole('menuitem', { name: 'Se déconnecter' }).click();
    await expect(page.getByRole('heading', { name: 'Connexion' })).toBeVisible();
  });
}

test('colonne repliée et fenêtre étroite', async ({ page }) => {
  await signIn(page, 'mail');
  await expect(page.getByRole('link', { name: 'Accueil', exact: true })).toBeVisible();
  await page.keyboard.press('Control+b');
  await page.screenshot({ path: 'shots/mail-compact-dark-1440.png' });
  await page.keyboard.press('Control+b');
  await page.setViewportSize({ width: 1000, height: 800 });
  await page.getByRole('button', { name: 'Navigation' }).click();
  await page.screenshot({ path: 'shots/mail-narrow-dark-1000.png' });
});

test('connexion en petite fenêtre : le panneau au-dessus, tout le formulaire visible', async ({ page }) => {
  for (const colorScheme of THEMES) {
    await page.emulateMedia({ colorScheme });
    for (const size of [
      { width: 1280, height: 800 },
      { width: 390, height: 844 },
      { width: 480, height: 620 },
    ]) {
      await page.setViewportSize(size);
      await page.goto(APPS.mail);
      const title = page.getByRole('heading', { name: 'Connexion' });
      await expect(title).toBeVisible();
      const [name, form] = [
        await page.getByText('arcmail', { exact: true }).boundingBox(),
        await title.boundingBox(),
      ];
      if (size.width < 848) expect(name?.y).toBeLessThan(form?.y ?? 0);
      else expect(name?.x).toBeLessThan(form?.x ?? 0);
      await expect(page.getByRole('button', { name: 'Se connecter' })).toBeInViewport({ ratio: 1 });
      await page.evaluate(() => document.fonts.ready);
      await page.screenshot({ path: `shots/connexion-${colorScheme}-${size.width}.png` });
    }
  }
});
