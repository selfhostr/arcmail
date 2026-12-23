// @vitest-environment jsdom
// La double authentification des autres dans l'administration : son état, son retrait là où un utilisateur se
// gère, et l'obligation dans les réglages.
import { mockState } from '@arcmail/api/mock/server';
import { screen, waitFor, within } from '@testing-library/react';
import type userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { CABINET, open, setupApp } from '../accounts/test-utils.tsx';

setupApp();
const slow = { timeout: 5000 };
type User = ReturnType<typeof userEvent.setup>;

const julien = () => mockState().data.users.find((u) => u.login === 'julien.morel');

async function remove(user: User) {
  await user.click(await screen.findByRole('button', { name: 'Actions : julien.morel' }, slow));
  await user.click(await screen.findByRole('menuitem', { name: 'Retirer la double authentification…' }));
  await user.click(await screen.findByRole('button', { name: 'Retirer' }));
  await waitFor(() => expect(julien()?.two_factor).toBe(false), slow);
  await waitFor(() => expect(screen.queryByText('Double authentification activée')).toBeNull(), slow);
}

describe('double authentification d’un utilisateur', () => {
  it('se voit et se retire depuis la page du client', async () => {
    const user = open(`/clients/${CABINET}`);
    const person = await screen.findByRole('button', { name: /^julien\.morel/ }, slow);
    expect(within(person).getByText('Double authentification activée')).toBeTruthy();
    await user.click(person);
    await remove(user);
  });

  it('se retire aussi depuis les utilisateurs de l’instance', async () => {
    const user = open('/settings');
    await user.click(await screen.findByRole('button', { name: 'Gérer : Utilisateurs de l’instance' }, slow));
    await screen.findByText('Double authentification activée', {}, slow);
    await remove(user);
  });
});

describe('obligation', () => {
  it('s’enregistre au choix, hors de « Avancé »', async () => {
    const user = open('/settings');
    const field = await screen.findByRole('combobox', { name: 'Double authentification obligatoire' }, slow);
    expect(field.closest('details')).toBeNull();
    await user.selectOptions(field, 'Tout le monde');
    await waitFor(() => expect(mockState().data.settings.require_two_factor).toBe('all'), slow);
  });
});
