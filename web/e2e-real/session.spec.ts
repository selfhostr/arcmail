import {
  APPS,
  type App,
  AUDITOR,
  expect,
  get,
  type Me,
  READER,
  shot,
  signIn,
  signOut,
  test,
} from './helpers.ts';

for (const app of ['mail', 'admin'] as const satisfies App[]) {
  test(`${app} : connexion, mauvais mot de passe, déconnexion`, async ({ page, context, watch }) => {
    watch.expected.push('401 /api/v1/auth/login');
    await page.goto(APPS[app]);
    await expect(page.getByRole('heading', { name: 'Connexion' })).toBeVisible();
    await shot(page, `${app}-connexion`);
    await page.getByLabel('Identifiant').fill('admin@example.com');
    await page.getByLabel('Mot de passe', { exact: true }).fill('mauvais-mot-de-passe');
    await page.getByRole('button', { name: 'Se connecter' }).click();
    await expect(page.getByRole('alert')).toContainText('Identifiant ou mot de passe incorrect.');

    await signIn(page, app);
    const cookies = await context.cookies();
    expect(cookies.map((c) => c.name)).toEqual([app === 'mail' ? 'arcmail_web' : 'arcmail_admin']);
    expect(cookies[0]).toMatchObject({ httpOnly: true, sameSite: 'Strict' });
    expect(await page.evaluate(() => document.cookie)).toBe('');
    // La session survit au rechargement.
    await page.reload();
    await expect(page.getByRole('complementary')).toBeVisible();

    await signOut(page);
    expect((await page.request.get(`${APPS[app]}/api/v1/auth/me`)).status()).toBe(401);
  });
}

test('une session de consultation ne donne pas l’administration', async ({ page, context }) => {
  await signIn(page, 'mail');
  const [web] = await context.cookies();
  expect(web?.name).toBe('arcmail_web');
  const admin = (path: string, headers: Record<string, string>) =>
    page.request.get(`${APPS.admin}/api/v1${path}`, { headers });

  // Le navigateur envoie le cookie aux deux ports : sous son nom, puis recopié sous celui de l'administration,
  // puis en jeton.
  expect((await admin('/settings', {})).status()).toBe(401);
  expect((await admin('/auth/me', { cookie: `arcmail_admin=${web?.value}` })).status()).toBe(401);
  expect((await admin('/auth/me', { cookie: '', authorization: `Bearer ${web?.value}` })).status()).toBe(401);
  // Et le port de consultation ne sert aucune route d'administration.
  for (const path of ['/settings', '/users', '/backup', '/openapi.json'])
    expect((await page.request.get(`${APPS.mail}/api/v1${path}`)).status(), path).toBe(404);
  await page.goto(APPS.admin);
  await expect(page.getByRole('heading', { name: 'Connexion' })).toBeVisible();
});

test('auditeur et personne limitée : ce que chacun voit', async ({ page }) => {
  await signIn(page, 'mail', AUDITOR);
  expect((await get<Me>(page, 'mail', '/auth/me')).tenants.map((t) => t.name).sort()).toEqual([
    'Cabinet Aubert',
    'Régie des Tilleuls',
  ]);
  await signOut(page);
  await signIn(page, 'mail', READER);
  const me = await get<Me>(page, 'mail', '/auth/me');
  expect(me.tenants.map((t) => t.name)).toEqual(['Cabinet Aubert']);
  const accounts = await get<{ address: string }[]>(page, 'mail', `/tenants/${me.tenants[0]?.id}/accounts`);
  expect(accounts.map((a) => a.address)).toEqual([READER]);
});
