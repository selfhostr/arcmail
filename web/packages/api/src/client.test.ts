import { HttpResponse, http } from 'msw';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { api, onUnauthorized, renderUrl, url } from './client.ts';
import { ApiError, errorMessage } from './errors.ts';
import { buildData } from './mock/data.ts';
import { PASSWORD, resetMock, server } from './mock/server.ts';
import { changePassword, login, logout, useSignOut } from './session.ts';

const cache = vi.hoisted(() => ({ clear: vi.fn() }));
vi.mock('@tanstack/react-query', async (original) => ({
  ...(await original<typeof import('@tanstack/react-query')>()),
  useQueryClient: () => cache,
}));

// Node ne résout pas un chemin relatif : on le rattache à une origine d'essai, comme le navigateur.
const real = globalThis.fetch;
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  const intercepted = globalThis.fetch;
  vi.stubGlobal('fetch', (input: string, init?: RequestInit) =>
    intercepted(new URL(input, 'http://arcmail.test'), init),
  );
});
beforeEach(() => resetMock());
afterEach(() => server.resetHandlers());
afterAll(() => {
  server.close();
  globalThis.fetch = real;
});

describe('client', () => {
  it('remplit le chemin et les paramètres', () => {
    expect(url('/api/v1/tenants/{tenant}/archives', { tenant: 'a/b' }, { account: 2, cursor: null })).toBe(
      '/api/v1/tenants/a%2Fb/archives?account=2',
    );
    expect(renderUrl('t', 4, 'light', true)).toBe(
      '/api/v1/tenants/t/messages/4/render?theme=light&remote_images=1',
    );
    expect(() => url('/x/{id}')).toThrow('id');
  });

  it('refuse un mauvais mot de passe sans signaler de session finie', async () => {
    const ended = vi.fn();
    const off = onUnauthorized(ended);
    await expect(login('admin', 'faux')).rejects.toThrow('Identifiant ou mot de passe incorrect.');
    expect(ended).not.toHaveBeenCalled();
    off();
  });

  it('signale la session absente et traduit l’erreur', async () => {
    const ended = vi.fn();
    const off = onUnauthorized(ended);
    const error = await api('get', '/api/v1/auth/me').catch((e) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect(errorMessage(error)).toBe('Session expirée.');
    expect(ended).toHaveBeenCalledOnce();
    off();
  });

  it('ne dit pas déconnecté quand le serveur n’a pas fermé la session', async () => {
    const answer = (status: number, code: string) =>
      server.use(
        http.post('*/api/v1/auth/logout', () =>
          HttpResponse.json({ error: { code, message: '' } }, { status }),
        ),
      );
    const after = vi.fn();
    const signOut = useSignOut(after);
    answer(503, 'busy');
    await expect(signOut()).rejects.toThrow('Service momentanément indisponible.');
    expect(after).not.toHaveBeenCalled();
    expect(cache.clear).not.toHaveBeenCalled();
    // Déjà finie : c'est ce qu'on demandait.
    answer(401, 'unauthorized');
    await expect(logout()).resolves.toBeUndefined();
    await signOut();
    expect(after).toHaveBeenCalledOnce();
    expect(cache.clear).toHaveBeenCalledOnce();
  });

  it('connecte, puis lit les clients et les messages', async () => {
    await login('admin', PASSWORD);
    const tenants = await api('get', '/api/v1/tenants');
    expect(tenants).toHaveLength(2);
    const tenant = tenants[0]?.id ?? '';
    const page = await api('get', '/api/v1/tenants/{tenant}/archives/{archive}/messages', {
      path: { tenant, archive: 1 },
      query: { limit: 20 },
    });
    expect(page.items).toHaveLength(20);
    expect(page.next).toBe('20');
    await expect(changePassword('faux', 'un-autre-mot-de-passe')).rejects.toThrow(
      'Mot de passe actuel incorrect.',
    );
  });
});

describe('données d’essai', () => {
  it('2 clients, 6 comptes, un compte à trois archives, 2 000 messages de toutes sortes', () => {
    const d = buildData();
    expect(d.tenants).toHaveLength(2);
    expect(d.accounts).toHaveLength(6);
    expect(d.archives.filter((a) => a.account === 1)).toHaveLength(3);
    expect(d.messages).toHaveLength(2000);
    expect(new Set(d.messages.flatMap((m) => m.attachments.map((a) => a.kind))).size).toBe(11);
    expect(d.messages.some((m) => m.html)).toBe(true);
    expect(d.messages.some((m) => !m.html)).toBe(true);
    expect(new Set(d.users.map((u) => u.role))).toEqual(new Set(['admin', 'auditor', 'user']));
    const addresses = d.messages.flatMap((m) => [...m.from, ...m.to].map((a) => a.address));
    expect(addresses.every((a) => /@([\w-]+\.)?[\w-]*\.?example\.(com|org|net)$/.test(a))).toBe(true);
  });
});
