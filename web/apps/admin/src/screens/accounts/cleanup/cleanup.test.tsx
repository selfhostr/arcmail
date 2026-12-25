// @vitest-environment jsdom
import { HttpResponse, http } from '@arcmail/api/mock/server';
import { screen, waitFor, within } from '@testing-library/react';
import { beforeAll, describe, expect, it } from 'vitest';
import { CABINET, open, setupApp } from '../test-utils.tsx';
import { cleanupPoll } from './data.ts';

const server = setupApp();
beforeAll(() => {
  cleanupPoll.ms = 20;
});

const slow = { timeout: 5000 };
const ADDRESS = 'camille.aubert@cabinet.example.com';
type User = ReturnType<typeof open>;
const press = async (user: User, name: string | RegExp) =>
  user.click(await screen.findByRole('button', { name }, slow));

async function openDialog(user: User) {
  await press(user, 'Actions : Camille Aubert');
  await user.click(screen.getByRole('menuitem', { name: 'Nettoyer le serveur mail…' }));
  return screen.findByRole('dialog', { name: /^Nettoyage du serveur mail/ }, slow);
}

/** Les requêtes qui changent quelque chose. */
function writes(): string[] {
  const seen: string[] = [];
  server.events.on('request:start', ({ request }) => {
    const path = new URL(request.url).pathname;
    if (request.method !== 'GET' && path.includes('/cleanup')) {
      seen.push(`${request.method} ${path.replace(/.*\/cleanup/, '/cleanup')}`);
    }
  });
  return seen;
}

describe('nettoyage de la boîte', () => {
  it('ne s’active qu’après un aperçu et l’adresse retapée, puis montre le passage et se coupe', async () => {
    const seen = writes();
    const user = open(`/clients/${CABINET}`);
    let dialog = await openDialog(user);
    expect(await within(dialog).findByText('Désactivé', {}, slow)).toBeTruthy();
    // Rien à activer, lancer ou couper tant qu'aucun aperçu n'a été montré.
    for (const name of ['Activer…', 'Lancer', 'Désactiver']) {
      expect(within(dialog).queryByRole('button', { name })).toBeNull();
    }

    await press(user, 'Aperçu…');
    const duration = await screen.findByRole('combobox', { name: 'Garder sur le serveur' });
    expect((duration as HTMLSelectElement).value).toBe('92');
    await user.selectOptions(duration, 'Autre durée');
    expect((screen.getByRole('button', { name: 'Compter' }) as HTMLButtonElement).disabled).toBe(true);
    await user.type(screen.getByLabelText('Jours gardés'), '0');
    expect((screen.getByRole('button', { name: 'Compter' }) as HTMLButtonElement).disabled).toBe(true);
    await user.selectOptions(duration, 'Ne rien garder');
    await press(user, 'Compter');

    // Les dossiers des autres sont nommés, et comptés parmi ce qui reste.
    expect(await screen.findByText('Dossiers partagés, laissés tels quels', {}, slow)).toBeTruthy();
    expect(screen.getByText('Public/Factures')).toBeTruthy();
    expect(screen.getByText(/^Dossiers partagés : 2/)).toBeTruthy();
    await press(user, 'Activer…');
    const confirm = await screen.findByRole('alertdialog', {}, slow);
    const submit = within(confirm).getByRole('button', { name: 'Activer le nettoyage' });
    expect((submit as HTMLButtonElement).disabled).toBe(true);
    const field = within(confirm).getByLabelText(`Retapez « ${ADDRESS} »`);
    await user.type(field, 'camille');
    expect((submit as HTMLButtonElement).disabled).toBe(true);
    expect(seen).toEqual(['POST /cleanup/preview']);
    await user.clear(field);
    await user.type(field, ADDRESS);
    await user.click(submit);

    dialog = await screen.findByRole('dialog', { name: /^Nettoyage du serveur mail/ }, slow);
    expect(await within(dialog).findByText('Activé', {}, slow)).toBeTruthy();
    expect(within(dialog).getByText('Ne rien garder')).toBeTruthy();
    await press(user, 'Lancer');
    expect(await within(dialog).findByText('Terminé', {}, slow)).toBeTruthy();
    expect(within(dialog).getByText('Trop récents : 881')).toBeTruthy();
    await press(user, 'Désactiver');
    await waitFor(() => expect(within(dialog).getByText('Désactivé')).toBeTruthy(), slow);
    expect(seen).toEqual(['POST /cleanup/preview', 'PUT /cleanup', 'POST /cleanup/runs', 'DELETE /cleanup']);
  });

  it('dit pourquoi il est bloqué ou suspendu, et n’active rien sans sauvegarde', async () => {
    const status = {
      rules: { keep_days: 92, keep_flagged: true, exclude_folders: [] },
      confirmed_at: '2026-12-01T00:00:00Z',
      held: { kind: 'unexpected', message: 'détail' },
      blockers: ['no_backup'],
      running: false,
      confirmation: ADDRESS,
      backup_at: null,
      preview: {
        id: 'x',
        rules: { keep_days: 92, keep_flagged: true, exclude_folders: [] },
        state: 'failed',
        at: '2026-12-22T00:00:00Z',
        count: 0,
        bytes: 0,
        waiting: {},
        folders: [],
        skipped: [],
        failure: { kind: 'no_uid_plus', message: 'détail' },
      },
      last_run: null,
    };
    server.use(http.get('*/accounts/:account/cleanup', () => HttpResponse.json(status)) as never);
    const user = open(`/clients/${CABINET}`);
    const dialog = await openDialog(user);
    await within(dialog).findByText(/Beaucoup plus de mails/, {}, slow);
    expect(within(dialog).getByText('Aucune sauvegarde automatique n’est réglée')).toBeTruthy();
    expect(within(dialog).getByText(/UIDPLUS/)).toBeTruthy();
    expect((within(dialog).getByRole('button', { name: 'Lancer' }) as HTMLButtonElement).disabled).toBe(true);
    expect(within(dialog).queryByRole('button', { name: /^(Activer|Confirmer)/ })).toBeNull();
    // L'aperçu et la coupure restent possibles.
    for (const name of ['Aperçu…', 'Désactiver']) {
      expect((within(dialog).getByRole('button', { name }) as HTMLButtonElement).disabled).toBe(false);
    }
  });

  it('une erreur de lecture se dit', async () => {
    server.use(
      http.get('*/accounts/:account/cleanup', () =>
        HttpResponse.json({ error: { code: 'forbidden', message: '' } }, { status: 403 }),
      ) as never,
    );
    const user = open(`/clients/${CABINET}`);
    const dialog = await openDialog(user);
    expect(await within(dialog).findByText('Accès refusé.', {}, slow)).toBeTruthy();
  });
});

describe('nettoyage, depuis la page du client', () => {
  it('une boîte dont le nettoyage est actif le dit, et l’alerte ouvre sa fenêtre', async () => {
    const status = {
      rules: { keep_days: 92, keep_flagged: true, exclude_folders: [] },
      confirmed_at: '2026-12-01T00:00:00Z',
      held: null,
      blockers: [],
      running: false,
      confirmation: ADDRESS,
      backup_at: '2026-12-22T00:00:00Z',
      preview: null,
      last_run: null,
    };
    server.use(http.get('*/accounts/1/cleanup', () => HttpResponse.json(status)) as never);
    open(`/clients/${CABINET}?cleanup=1`);
    expect(await screen.findByRole('dialog', { name: /^Nettoyage du serveur mail/ }, slow)).toBeTruthy();
    expect(await screen.findByText('Nettoyage du serveur mail', {}, slow)).toBeTruthy();
  });
});

describe('dernières copies', () => {
  it('supprimer une archive dont le serveur n’a plus les messages demande une confirmation de plus', async () => {
    const asked: (string | null)[] = [];
    server.use(
      http.get('*/archives/:archive/deletion-check', () =>
        HttpResponse.json({
          allowed: true,
          total: 40,
          blocked: 0,
          held: false,
          first_possible: null,
          only_copies: 12,
        }),
      ) as never,
      http.delete('*/archives/:archive', ({ request }) => {
        asked.push(new URL(request.url).searchParams.get('only_copies'));
        return new HttpResponse(null, { status: 202 });
      }) as never,
    );
    const user = open(`/clients/${CABINET}`);
    await press(user, 'Déplier Camille Aubert');
    await press(user, 'Actions : Camille Aubert, Import Thunderbird');
    await user.click(screen.getByRole('menuitem', { name: 'Supprimer l’archive…' }));
    const dialog = await screen.findByRole('alertdialog', {}, slow);
    await user.type(within(dialog).getByLabelText(/^Retapez/), 'Import Thunderbird');
    const submit = within(dialog).getByRole('button', { name: 'Supprimer définitivement' });
    expect((submit as HTMLButtonElement).disabled).toBe(true);
    await user.click(
      within(dialog).getByLabelText('Perdre 12 mails qui n’existent plus que dans cette archive'),
    );
    await user.click(submit);
    await waitFor(() => expect(asked).toEqual(['12']), slow);
  });
});
