import { server } from '@arcmail/api/mock/server';
import { screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { open } from '../tenants/testing.tsx';

describe('clients refusés', () => {
  it('abandonne après la déclaration entière et le nom retapé', async () => {
    const user = open('/clients', { user: 'admin', scenario: 'refused' });
    await user.click(await screen.findByRole('link', { name: /Garage du Pont/ }));
    expect(await screen.findByText('le dossier du client manque')).toBeTruthy();
    await user.click(screen.getByRole('button', { name: 'Abandonner Garage du Pont' }));
    const dialog = await screen.findByRole('alertdialog');
    expect(
      await within(dialog).findByText(/Sa clé sera détruite.*RÉTENTION ET GELS JURIDIQUES/),
    ).toBeTruthy();
    const confirm = within(dialog).getByRole('button', { name: 'Abandonner' }) as HTMLButtonElement;
    expect(confirm.disabled).toBe(true);
    await user.type(within(dialog).getByRole('textbox'), 'Garage du Pont');
    await user.click(confirm);
    await waitFor(() =>
      expect(screen.queryByRole('button', { name: 'Abandonner Garage du Pont' })).toBeNull(),
    );
    await user.click(await screen.findByText(/^Abandonnés \(/));
    expect(screen.getByText('Garage du Pont')).toBeTruthy();
  });

  it('refuse l’abandon quand une sauvegarde contient le client', async () => {
    const user = open('/clients', { user: 'admin', scenario: 'refused' });
    await user.click(await screen.findByRole('link', { name: /Régie des Tilleuls/ }));
    await user.click(await screen.findByRole('button', { name: 'Abandonner Régie des Tilleuls' }));
    const dialog = await screen.findByRole('alertdialog');
    expect((await within(dialog).findByRole('alert')).textContent).toContain(
      'une sauvegarde contient ce client',
    );
    expect(within(dialog).queryByRole('textbox')).toBeNull();
  });

  it('remet depuis la sauvegarde, montre le rapport, puis fait confirmer les règles', async () => {
    const user = open('/clients', { user: 'admin', scenario: 'refused' });
    await user.click(await screen.findByRole('link', { name: /Régie des Tilleuls/ }));
    await user.click(
      await screen.findByRole('button', {
        name: 'Remettre Régie des Tilleuls depuis la dernière sauvegarde',
      }),
    );
    await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Remettre' }));
    expect(await screen.findByText(/Archive « Messagerie actuelle » revenue/)).toBeTruthy();
    await user.click(screen.getByRole('button', { name: 'Fermer' }));

    await user.click(
      await screen.findByRole('button', { name: 'Confirmer les règles de Régie des Tilleuls' }),
    );
    const dialog = await screen.findByRole('dialog');
    const submit = within(dialog).getByRole('button', { name: 'Confirmer les règles' }) as HTMLButtonElement;
    expect(await within(dialog).findByText(/ne disait plus ses gels/)).toBeTruthy();
    expect(submit.disabled).toBe(true);
    await user.type(within(dialog).getByRole('textbox'), 'Régie des Tilleuls');
    await user.click(submit);
    await waitFor(() =>
      expect(screen.queryByRole('button', { name: 'Confirmer les règles de Régie des Tilleuls' })).toBeNull(),
    );
  });
});
