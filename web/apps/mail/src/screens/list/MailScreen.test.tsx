// @vitest-environment jsdom
import { createQueryClient } from '@arcmail/api';
import {
  HttpResponse,
  http,
  resetMock,
  server,
  setConsultationPort,
  setVolume,
} from '@arcmail/api/mock/server';
import { ToastRegion } from '@arcmail/ui';
import { QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider } from '@tanstack/react-router';
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { makeRouter } from '../../router.tsx';
import { startExport } from './export.ts';

const T = 'b1f0c2a4-0000-4000-8000-000000000001';

beforeAll(() => {
  server.listen();
  // Comme en production : seules les routes de la consultation répondent.
  setConsultationPort(true);
  // jsdom ne mesure rien : la liste virtuelle a besoin d'une hauteur.
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, get: () => 800 });
  Object.defineProperty(HTMLElement.prototype, 'offsetHeight', { configurable: true, get: () => 61 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, get: () => 400 });
  window.matchMedia ??= ((q: string) => ({
    matches: false,
    media: q,
    addEventListener() {},
    removeEventListener() {},
  })) as never;
  window.scrollTo = () => {};
  Element.prototype.scrollTo ??= () => {};
  URL.createObjectURL = () => 'blob:x';
  URL.revokeObjectURL = () => {};
});
beforeEach(() => {
  resetMock({ user: 'admin' });
  setVolume('');
  localStorage.clear();
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => server.close());

function open(path: string) {
  window.history.pushState({}, '', path);
  const queryClient = createQueryClient();
  const router = makeRouter(queryClient);
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return router;
}

/** Une page de messages sans conversation, ou d'une seule quand `thread` est donné. */
const summaries = (ids: number[], thread?: string) =>
  ids.map((id) => ({
    id,
    instance: id,
    archive: 1,
    folder: 1,
    date: '2026-12-01T10:00:00Z',
    subject: `Sujet ${id}`,
    from: [{ address: 'a@example.com' }],
    size: 1,
    flags: [],
    has_attachments: false,
    ...(thread ? { thread_key: thread, thread_count: ids.length } : {}),
  }));
const serve = (items: unknown[]) =>
  server.use(http.get('*/api/v1/tenants/:t/messages', () => HttpResponse.json({ items })));
/** La liste d'un compte : celle que `serve` remplace. */
const ACCOUNT = `/t/${T}/accounts/1`;

const list = () => screen.getByRole('region', { name: 'Liste des messages' });
const folders = (items: unknown[]) =>
  server.use(http.get('*/api/v1/tenants/:t/archives/:a/folders', () => HttpResponse.json(items)));
const at = (router: ReturnType<typeof open>, path: string | RegExp) =>
  waitFor(
    () => {
      if (typeof path === 'string') expect(router.state.location.pathname).toBe(path);
      else expect(router.state.location.pathname).toMatch(path);
    },
    { timeout: 5000 },
  );

describe('arrivée', () => {
  it('mène à la boîte de réception du premier compte, sans « Tous les messages »', async () => {
    const router = open(`/t/${T}`);
    await at(router, `/t/${T}/archives/1/folders/1`);
    expect(await screen.findByRole('heading', { level: 1, name: 'Réception' })).toBeTruthy();
    expect(screen.queryByText('Tous les messages')).toBeNull();
  });

  it('renvoie une ancienne adresse, message ouvert compris', async () => {
    const router = open(`/t/${T}?m=12`);
    await at(router, `/t/${T}/archives/1/folders/1`);
    expect(router.state.location.search).toMatchObject({ m: '12' });
  });

  it('sans boîte de réception, mène au premier dossier non vide', async () => {
    folders([
      { id: 7, path: ['Vide'], messages: 0 },
      { id: 8, path: ['Zèbre'], messages: 3 },
    ]);
    const router = open(`/t/${T}`);
    await at(router, `/t/${T}/archives/1/folders/8`);
  });

  it('préfère l’archive qui se synchronise à un import placé avant elle', async () => {
    const archive = (id: number, import_only: boolean) => ({
      id,
      account: 1,
      name: `Archive ${id}`,
      state: 'active',
      import_only,
      syncs: !import_only,
      include_folders: [],
      exclude_folders: [],
      created_at: '2024-02-05T08:12:00Z',
    });
    server.use(
      http.get('*/api/v1/tenants/:t/archives', () =>
        HttpResponse.json([archive(3, true), archive(1, false)]),
      ),
    );
    const router = open(`/t/${T}`);
    await at(router, `/t/${T}/archives/1/folders/1`);
  });

  it('dit qu’un compte sans dossier est vide', async () => {
    folders([]);
    serve([]);
    const router = open(`/t/${T}`);
    await at(router, ACCOUNT);
    expect(await screen.findByText('Aucun message')).toBeTruthy();
  });

  it('dit qu’un client n’a aucun compte', async () => {
    server.use(http.get('*/api/v1/tenants/:t/accounts', () => HttpResponse.json([])));
    open(`/t/${T}`);
    expect(await screen.findByRole('heading', { level: 1, name: 'Aucun compte' })).toBeTruthy();
  });

  it('dit l’échec et propose de réessayer', async () => {
    server.use(http.get('*/api/v1/tenants/:t/accounts', () => new HttpResponse(null, { status: 404 })));
    open(`/t/${T}`);
    expect((await screen.findAllByRole('button', { name: 'Réessayer' })).length).toBeGreaterThan(0);
    expect(screen.getByText('Impossible de charger les messages.')).toBeTruthy();
  });
});

describe('lignes', () => {
  it('ne montre aucun message comme non lu : rien ne se lit dans une archive', async () => {
    serve(summaries([1]));
    open(ACCOUNT);
    const row = await screen.findByRole('link', { name: /Sujet 1/ });
    expect(row.getAttribute('aria-label')).not.toContain('non lu');
    expect(row.closest('[data-row]')?.hasAttribute('data-unread')).toBe(false);
  });
});
const picks = () => within(list()).getAllByRole('button', { name: /^Sélectionner le message/ });
const rows = () => within(list()).getAllByRole('link');
const loaded = () => waitFor(() => expect(rows().length).toBeGreaterThan(3), { timeout: 4000 });

describe('liste', () => {
  it('ouvre le premier client à la racine', async () => {
    const router = open('/');
    await at(router, `/t/${T}/archives/1/folders/1`);
    await loaded();
  });

  it('coche, étend la plage et propose seulement d’exporter', async () => {
    const user = userEvent.setup();
    serve(summaries([1, 2, 3, 4, 5]));
    open(ACCOUNT);
    await loaded();
    await user.click(picks()[1] as HTMLElement);
    await user.keyboard('{Shift>}');
    await user.click(picks()[3] as HTMLElement);
    await user.keyboard('{/Shift}');
    const bar = screen.getByRole('toolbar', { name: 'Actions sur la sélection' });
    expect(within(bar).getByRole('status').textContent).toBe('3 sélectionnés');
    expect(
      within(bar)
        .getAllByRole('button')
        .map((b) => b.getAttribute('aria-label')),
    ).toEqual(['Annuler la sélection', 'Exporter']);
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('toolbar', { name: 'Actions sur la sélection' })).toBeNull();
  });

  it('se parcourt au clavier : j, x, Entrée, u', async () => {
    const user = userEvent.setup();
    const router = open(`/t/${T}/archives/1`);
    await loaded();
    await user.keyboard('j');
    await waitFor(() => expect(document.activeElement).toBe(rows()[0]));
    await user.keyboard('j');
    await waitFor(() => expect(document.activeElement).toBe(rows()[1]));
    await user.keyboard('x');
    expect(picks()[1]?.getAttribute('aria-pressed')).toBe('true');
    await user.keyboard('o');
    await waitFor(() => expect(router.state.location.search).toHaveProperty('m'));
    await user.keyboard('u');
    await waitFor(() => expect(router.state.location.search).not.toHaveProperty('m'));
  });

  it('demande la page suivante par le curseur, une fois', async () => {
    const cursors: (string | null)[] = [];
    server.events.on('request:start', ({ request }) => {
      const url = new URL(request.url);
      if (url.pathname.endsWith('/messages')) cursors.push(url.searchParams.get('cursor'));
    });
    // Des pages de trois : la fin de la liste est tout de suite à l'écran.
    const ids = [1, 2, 3, 4, 5, 6];
    server.use(
      http.get('*/api/v1/tenants/:t/messages', ({ request }) => {
        const from = Number(new URL(request.url).searchParams.get('cursor') ?? 0);
        return HttpResponse.json({
          items: summaries(ids.slice(from, from + 3)),
          next: from + 3 < ids.length ? String(from + 3) : null,
        });
      }),
    );
    open(ACCOUNT);
    await waitFor(() => expect(rows()).toHaveLength(6));
    expect(cursors).toEqual([null, '3']);
    server.events.removeAllListeners();
  });

  it('donne cinq lignes à cinq mails de la même conversation', async () => {
    serve(summaries([1, 2, 3, 4, 5], 'f'));
    open(ACCOUNT);
    await waitFor(() => expect(rows()).toHaveLength(5));
    expect(picks()).toHaveLength(5);
    expect(within(list()).queryByText(/conversation/i)).toBeNull();
    await userEvent.click(picks()[0] as HTMLElement);
    const bar = screen.getByRole('toolbar', { name: 'Actions sur la sélection' });
    expect(within(bar).getByRole('status').textContent).toBe('1 sélectionné');
  });

  it('rend le focus à la ligne quand le message se ferme', async () => {
    const user = userEvent.setup();
    serve(summaries([1, 2, 3]));
    const router = open(ACCOUNT);
    await waitFor(() => expect(rows()).toHaveLength(3));
    await user.click(rows()[1] as HTMLElement);
    await waitFor(() => expect(router.state.location.search).toHaveProperty('m'));
    (document.activeElement as HTMLElement).blur();
    await user.keyboard('u');
    await waitFor(() => expect(router.state.location.search).not.toHaveProperty('m'));
    await waitFor(() => expect(document.activeElement).toBe(rows()[1]));
  });

  it('dit l’échec et le vide', async () => {
    server.use(http.get('*/api/v1/tenants/:t/messages', () => new HttpResponse(null, { status: 404 })));
    open(ACCOUNT);
    expect(
      (await within(await screen.findByRole('region', { name: 'Liste des messages' })).findByRole('alert'))
        .textContent,
    ).toContain('Impossible de charger les messages.');
    cleanup();
    server.use(http.get('*/api/v1/tenants/:t/messages', () => HttpResponse.json({ items: [] })));
    open(ACCOUNT);
    expect(await screen.findByText('Aucun message')).toBeTruthy();
  });
});

describe('recherche', () => {
  it('cherche dans tous les comptes, garde le champ et annonce un index en retard', async () => {
    setVolume('retard');
    const user = userEvent.setup();
    const router = open(`/t/${T}/accounts/1`);
    await loaded();
    const field = screen.getByRole('searchbox', { name: 'Rechercher' });
    await user.type(field, 'facture');
    await waitFor(() => expect(router.state.location.pathname).toBe(`/t/${T}/search`), { timeout: 3000 });
    expect(router.state.location.search).toEqual({ q: 'facture' });
    expect(document.activeElement).toBe(screen.getByRole('searchbox', { name: 'Rechercher' }));
    expect(await screen.findByText(/^\d.* résultats?$/)).toBeTruthy();
    expect(await screen.findByText(/des résultats manquent peut-être/)).toBeTruthy();
    // Vider le champ ramène à la liste d'où l'on cherchait.
    await user.click(screen.getByRole('button', { name: 'Effacer la recherche' }));
    await waitFor(() => expect(router.state.location.pathname).toBe(`/t/${T}/accounts/1`));
  });
});

describe('export', () => {
  const clicks = () => vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
  const start = (label: string) => {
    render(<ToastRegion />);
    let done: Promise<void> = Promise.resolve();
    act(() => {
      done = startExport({ tenant: T, label, body: { format: 'mbox', archive: 1 } });
    });
    return done;
  };

  it('télécharge et le dit', async () => {
    const click = clicks();
    await act(() => start('« Réception »'));
    expect(click).toHaveBeenCalledOnce();
    expect(await screen.findByText('Export de « Réception » téléchargé.')).toBeTruthy();
    click.mockRestore();
  });

  it('se laisse annuler sans rien enregistrer', async () => {
    const click = clicks();
    const user = userEvent.setup();
    const done = start('x');
    await user.click(screen.getByRole('button', { name: 'Annuler' }));
    await act(() => done);
    expect(click).not.toHaveBeenCalled();
    expect(await screen.findByText('Export annulé.')).toBeTruthy();
    click.mockRestore();
  });

  it('garde l’échec à l’écran, avec Réessayer', async () => {
    server.use(
      http.post('*/api/v1/tenants/:t/export', () =>
        HttpResponse.json({ error: { code: 'internal' } }, { status: 500 }),
      ),
    );
    await act(() => start('y'));
    expect(
      (await screen.findByText('Export de y impossible. Erreur du serveur.')).closest('[role="alert"]'),
    ).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Réessayer' })).toBeTruthy();
  });
});
