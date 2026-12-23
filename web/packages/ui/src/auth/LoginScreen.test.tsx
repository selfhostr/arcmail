// @vitest-environment jsdom
import { cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { LoginScreen } from './LoginScreen.tsx';

afterEach(cleanup);

describe('la connexion', () => {
  it('le nom, la phrase, les deux champs, le bouton, la licence ; rien d’autre à lire', () => {
    const { container } = render(<LoginScreen onSubmit={async () => {}} />);
    expect(screen.getByRole('heading', { level: 1, name: 'Connexion' })).toBeTruthy();
    expect(screen.getByText('Tous vos mails, gardés et retrouvés')).toBeTruthy();
    expect(screen.queryByText(/oublié/)).toBeNull();
    expect(screen.getByLabelText('Identifiant').getAttribute('placeholder')).toBe('Identifiant');
    expect(screen.getByLabelText('Mot de passe').getAttribute('placeholder')).toBe('Mot de passe');
    expect(screen.getAllByRole('button').map((b) => b.getAttribute('aria-label') ?? b.textContent)).toEqual([
      'Afficher le mot de passe',
      'Se connecter',
    ]);
    expect(container.querySelector('footer')?.textContent).toBe('Open source, licence MIT');
  });

  it('l’œil montre le mot de passe et le cache', async () => {
    const user = userEvent.setup();
    render(<LoginScreen onSubmit={async () => {}} />);
    const password = screen.getByLabelText('Mot de passe');
    await user.type(password, 'secret');
    await user.click(screen.getByRole('button', { name: 'Afficher le mot de passe' }));
    expect(password.getAttribute('type')).toBe('text');
    await user.click(screen.getByRole('button', { name: 'Masquer le mot de passe' }));
    expect(password.getAttribute('type')).toBe('password');
  });

  it('suit l’ordinateur ; le thème choisi revient après', () => {
    localStorage.setItem('arcmail.theme', 'light');
    const html = document.documentElement;
    html.dataset.theme = 'light';
    const { unmount } = render(<LoginScreen onSubmit={async () => {}} />);
    expect(html.dataset.theme).toBe('system');
    unmount();
    expect(html.dataset.theme).toBe('light');
    localStorage.clear();
  });

  it('l’erreur prend la place de l’avis, vide le mot de passe et y remet le curseur', async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn(async () => {
      throw new Error('Identifiant ou mot de passe incorrect.');
    });
    render(<LoginScreen notice="expired" onSubmit={onSubmit} />);
    expect(screen.getByRole('status').textContent).toBe('Votre session a expiré. Reconnectez-vous.');
    await user.type(screen.getByLabelText('Identifiant'), ' noe ');
    await user.type(screen.getByLabelText('Mot de passe'), 'faux{Enter}');
    expect(onSubmit).toHaveBeenCalledWith('noe', 'faux');
    expect(
      (await screen.findByText('Identifiant ou mot de passe incorrect.')).closest('[role=alert]'),
    ).toBeTruthy();
    expect(screen.queryByRole('status')).toBeNull();
    const password = screen.getByLabelText('Mot de passe') as HTMLInputElement;
    expect([password.value, document.activeElement === password]).toEqual(['', true]);
  });
});
