import { screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { open } from '../tenants/testing.tsx';

describe('première installation', () => {
  it('ouvre la page, refuse un mauvais jeton, installe et rappelle la clé de secours', async () => {
    const user = open('/', { scenario: 'fresh' });
    expect(await screen.findByRole('heading', { name: 'Première installation' })).toBeTruthy();
    const token = screen.getByLabelText('Jeton');
    await user.type(token, 'arcb_faux');
    await user.type(screen.getByLabelText('Identifiant'), 'noe');
    await user.type(screen.getByLabelText('Mot de passe'), 'un-mot-de-passe-long');
    await user.type(screen.getByLabelText('Mot de passe, encore'), 'un-mot-de-passe-long');
    await user.type(screen.getByLabelText('Premier client'), 'Fiduciaire');
    await user.click(screen.getByRole('button', { name: 'Installer' }));
    expect((await screen.findByRole('alert')).textContent).toContain('Jeton refusé');
    await user.clear(token);
    await user.type(token, 'arcb_essai');
    await user.click(screen.getByRole('button', { name: 'Installer' }));
    const reminder = await screen.findByRole('alertdialog');
    expect(reminder.textContent).toContain('arcmail key export');
    expect(reminder.textContent).not.toContain('ARCKEY1');
    await user.click(screen.getByRole('button', { name: 'C’est fait' }));
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(localStorage.getItem('arcmail.admin.key-reminder')).toBeNull();
  });

  it('mène de la connexion à l’installation tant que l’instance est vide', async () => {
    open('/login', { scenario: 'fresh' });
    expect(await screen.findByRole('heading', { name: 'Première installation' })).toBeTruthy();
  });

  it('une instance installée ne propose plus l’installation', async () => {
    open('/setup', {});
    expect(await screen.findByRole('heading', { name: 'Connexion' })).toBeTruthy();
    await waitFor(() => expect(screen.queryByRole('link', { name: 'Première installation' })).toBeNull());
  });
});
