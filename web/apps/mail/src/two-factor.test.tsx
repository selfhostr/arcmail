// @vitest-environment jsdom
// La connexion en deux étapes et le profil, dans la consultation : seules ses routes répondent.
import { createQueryClient } from '@arcmail/api';
import { HttpResponse, http, resetMock, server, setConsultationPort } from '@arcmail/api/mock/server';
import { QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider } from '@tanstack/react-router';
import { cleanup, configure, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { makeRouter } from './router.tsx';

configure({ asyncUtilTimeout: 5000 });

beforeAll(() => {
  server.listen();
  setConsultationPort(true);
  window.matchMedia ??= ((q: string) => ({
    matches: false,
    media: q,
    addEventListener() {},
    removeEventListener() {},
  })) as never;
  window.scrollTo = () => {};
  Element.prototype.scrollTo ??= () => {};
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  localStorage.clear();
  sessionStorage.clear();
});
afterAll(() => server.close());

function open(path: string, login: string | null) {
  resetMock({ user: login });
  window.history.pushState({}, '', path);
  const queryClient = createQueryClient();
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={makeRouter(queryClient)} />
    </QueryClientProvider>,
  );
  return userEvent.setup();
}

type User = ReturnType<typeof open>;

async function signIn(user: User, login: string) {
  await user.type(await screen.findByLabelText('Identifiant'), login);
  await user.type(screen.getByLabelText('Mot de passe'), 'arcmail-demo');
  await user.click(screen.getByRole('button', { name: 'Se connecter' }));
}

/** Les appels à une route, pour compter les envois. */
function calls(path: string) {
  const seen: unknown[] = [];
  server.events.on('request:start', ({ request }) => {
    if (request.url.endsWith(path)) seen.push(request.method);
  });
  return seen;
}

describe('connexion en deux étapes', () => {
  it('revient au mot de passe quand l’étape a expiré', async () => {
    server.use(
      http.post('*/api/v1/auth/second-factor/verify', () =>
        HttpResponse.json({ error: { code: 'challenge_expired', message: '' } }, { status: 401 }),
      ),
    );
    const user = open('/login', null);
    await signIn(user, 'julien.morel');
    await user.type(await screen.findByLabelText('Code'), '123456');
    expect(await screen.findByLabelText('Mot de passe')).toBeTruthy();
    expect(screen.getByRole('status').textContent).toBe('Délai dépassé. Reconnectez-vous.');
  });

  it('impose l’activation avant tout le reste, et montre les codes une fois', async () => {
    server.use(
      http.post('*/api/v1/auth/login', () =>
        HttpResponse.json(
          { step: 'enroll', challenge: 'arcc_enroll_admin', expires_at: '2030-01-01T00:00:00Z' },
          { status: 202 },
        ),
      ),
    );
    const setups = calls('/second-factor/setup');
    const user = open('/login', null);
    await signIn(user, 'admin');
    expect(await screen.findByRole('img', { name: 'Code QR à scanner' })).toBeTruthy();
    expect(screen.queryByRole('complementary')).toBeNull();
    await user.type(screen.getByLabelText('Code'), '123456');
    const codes = await screen.findByRole('list', { name: 'Codes de secours' });
    expect(within(codes).getAllByRole('listitem')).toHaveLength(10);
    await user.click(screen.getByRole('button', { name: 'Continuer' }));
    expect(await screen.findByRole('complementary')).toBeTruthy();
    expect(setups).toHaveLength(1);
  });

  // Les plugins Outlook et Thunderbird ouvrent cette page : on revient à l'adresse demandée.
  it('revient à la page demandée après le code', async () => {
    const user = open('/settings-absent?q=facture', null);
    await signIn(user, 'julien.morel');
    await user.type(await screen.findByLabelText('Code'), '123456');
    await screen.findByRole('complementary');
    expect(window.location.pathname + window.location.search).toContain('q=facture');
  });

  it('revient à la page demandée après une activation imposée', async () => {
    server.use(
      http.post('*/api/v1/auth/login', () =>
        HttpResponse.json(
          { step: 'enroll', challenge: 'arcc_enroll_admin', expires_at: '2030-01-01T00:00:00Z' },
          { status: 202 },
        ),
      ),
    );
    const user = open('/settings-absent?q=facture', null);
    await signIn(user, 'admin');
    await user.type(await screen.findByLabelText('Code'), '123456');
    await user.click(await screen.findByRole('button', { name: 'Continuer' }));
    await screen.findByRole('complementary');
    expect(window.location.search).toContain('q=facture');
  });

  it('demande le code, refuse un faux sans fermer l’étape, puis ouvre avec le bon', async () => {
    const sent = calls('/second-factor/verify');
    const user = open('/login', null);
    await signIn(user, 'julien.morel');
    const field = await screen.findByLabelText('Code');
    expect(field.getAttribute('autocomplete')).toBe('one-time-code');
    expect(screen.queryByRole('complementary')).toBeNull();
    // Six chiffres suffisent, sans bouton.
    await user.type(field, '000000');
    expect((await screen.findByRole('alert')).textContent).toBe('Code incorrect.');
    await user.click(screen.getByLabelText('Code'));
    await user.paste('123 456');
    expect(await screen.findByRole('complementary')).toBeTruthy();
    expect(sent).toHaveLength(2);
  });

  it('accepte un code de secours depuis le même écran', async () => {
    const user = open('/login', null);
    await signIn(user, 'julien.morel');
    await user.click(await screen.findByRole('button', { name: 'Utiliser un code de secours' }));
    await user.type(screen.getByLabelText('Code de secours'), 'k7qf-2mzd-r9xw-abb0{Enter}');
    expect(await screen.findByRole('complementary')).toBeTruthy();
  });
});

describe('profil', () => {
  async function settings(user: User) {
    await user.click(await screen.findByRole('button', { name: /Profil$/ }));
    await user.click(await screen.findByRole('menuitem', { name: 'Réglages' }));
    return screen.findByRole('dialog');
  }

  it('active après le mot de passe et un premier code juste', async () => {
    const user = open('/', 'admin');
    const dialog = await settings(user);
    await user.click(await within(dialog).findByRole('button', { name: 'Activer' }));
    await user.type(await screen.findByLabelText('Mot de passe actuel'), 'faux');
    await user.click(screen.getByRole('button', { name: 'Continuer' }));
    expect((await screen.findByRole('alert')).textContent).toBe('Mot de passe actuel incorrect.');
    await user.clear(screen.getByLabelText('Mot de passe actuel'));
    await user.type(screen.getByLabelText('Mot de passe actuel'), 'arcmail-demo');
    await user.click(screen.getByRole('button', { name: 'Continuer' }));
    expect(await screen.findByRole('img', { name: 'Code QR à scanner' })).toBeTruthy();
    await user.type(screen.getByLabelText('Code'), '000000');
    expect((await screen.findByRole('alert')).textContent).toBe('Code incorrect.');
    await user.type(screen.getByLabelText('Code'), '123456');
    const codes = await screen.findByRole('list', { name: 'Codes de secours' });
    expect(within(codes).getAllByRole('listitem')).toHaveLength(10);
    await user.keyboard('{Escape}');
    expect(screen.getByRole('list', { name: 'Codes de secours' })).toBeTruthy();
    await user.click(screen.getByRole('button', { name: 'Terminé' }));
    await waitFor(() => expect(screen.queryByRole('list', { name: 'Codes de secours' })).toBeNull());
    // Le focus revient à la ligne : Échap ferme encore les réglages.
    const menu = screen.getByRole('button', { name: 'Actions de la double authentification' });
    await waitFor(() => expect(document.activeElement).toBe(menu));
    // Les réglages fermés, rien ne reste hors d'atteinte.
    await user.click(screen.getByRole('button', { name: 'Fermer' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(document.querySelector('[inert]')).toBeNull();
  });
});
