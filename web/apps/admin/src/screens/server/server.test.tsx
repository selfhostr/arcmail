// @vitest-environment jsdom
import { cleanup, screen, waitFor, within } from '@testing-library/react';
import { HttpResponse, http } from 'msw';
import { describe, expect, it } from 'vitest';
import { CABINET, open, setupApp } from '../accounts/test-utils.tsx';
import { backupLines } from './Backups.tsx';

const server = setupApp();
const slow = { timeout: 10_000 };
const todo = () => screen.findByRole('list', { name: 'À traiter' }, slow);

const done = {
  task: 'backup',
  failures: 0,
  requested: false,
  last_duration_ms: 1,
  last_success_at: '2026-12-22T02:00:00Z',
  next_at: '2026-12-23T02:00:00Z',
  missing: [],
  copies: { checked: 9, repaired: 0, damaged: 0, damaged_snapshots: [] },
};

describe('lignes de sauvegarde', () => {
  const states = (backup: object, alerts: string[] = []) =>
    backupLines(
      { ...done, ...backup },
      '/s',
      alerts.map((kind) => ({ kind }) as never),
      Date.parse('2026-12-22T09:00:00Z'),
    ).map((l) => l.state);

  it('dit la dernière réussie et la prochaine, et ce qui ne va pas', () => {
    expect(states({})).toEqual(['Réussie', 'Prévue']);
    expect(states({}, ['backup_late'])).toEqual(['En retard', 'Prévue']);
    expect(states({ missing: [{ tenant: 't', name: 'A' }] })).toEqual(['Incomplète', 'Prévue']);
    expect(states({ outcome: 'failed', last_finished_at: '2026-12-22T03:00:00Z' })).toEqual([
      'Échec',
      'Réussie',
      'Prévue',
    ]);
    expect(states({ last_success_at: null })).toEqual(['Prévue']);
    // Un pack perdu, sans client absent : elle ne passe pas pour réussie.
    expect(states({ outcome: 'partial', last_finished_at: '2026-12-22T03:00:00Z' })).toEqual([
      'Incomplète',
      'Réussie',
      'Prévue',
    ]);
  });
});

describe('page Serveur', () => {
  it('liste ce qui est à traiter, et la correction ouvre la boîte', async () => {
    const user = open('/server');
    const list = await todo();
    await waitFor(() => expect(list.textContent).toContain('Mot de passe refusé'), slow);
    expect(list.textContent).toContain('1 mail n’a pas pu être copié');
    await user.click(within(list).getByRole('button', { name: /^Corriger : Mot de passe refusé/ }));
    expect(await screen.findByRole('dialog', { name: 'Modifier Accueil' }, slow)).toBeTruthy();
    expect(window.location.pathname).toBe(`/clients/${CABINET}`);
  });

  it('la barre compte la même chose', async () => {
    open('/server');
    const list = await todo();
    await screen.findByText('1 mail n’a pas pu être copié', {}, slow);
    await waitFor(() => {
      const rows = within(list).getAllByRole('listitem');
      expect(screen.getByRole('link', { name: `${rows.length} à traiter` })).toBeTruthy();
      // Chaque ligne a son geste.
      for (const row of rows) expect(within(row).getByRole('button')).toBeTruthy();
      expect(list.textContent).not.toMatch(/Indexation|[Mm]essage/);
    }, slow);
  });

  it('montre l’écart avant de confirmer l’heure', async () => {
    const user = open('/server');
    const list = await todo();
    await user.click(
      await within(list).findByRole('button', { name: /^Confirmer : Heure du serveur/ }, slow),
    );
    const dialog = await screen.findByRole('alertdialog');
    await waitFor(() => expect(dialog.textContent).toContain('Écart : 9 jours de retard'), slow);
    await user.click(within(dialog).getByRole('button', { name: 'L’heure est juste' }));
    await screen.findByText(/Atelier Démonstration : heure confirmée\./, {}, slow);
  });

  it('nomme les clients absents de la sauvegarde, et donne les commandes sans la clé', async () => {
    const user = open('/server');
    const table = await screen.findByRole('table', { name: 'Sauvegardes' }, slow);
    expect(table.textContent).toContain('Sans : Atelier Démonstration');
    await user.click(within(table).getByRole('button', { name: 'Restaurer' }));
    const dialog = await screen.findByRole('dialog', { name: 'Restaurer' });
    expect(dialog.textContent).toContain('arcmail backup restore');
    expect(dialog.textContent).toContain('arcmail key export');
  });

  it('dit ce qui s’est abîmé sur le disque de sauvegarde', async () => {
    open('/server');
    await screen.findByText(/^1 copie abîmée refaite, la dernière /, {}, slow);
    const damaged = { checked: 9, repaired: 1, damaged: 2, damaged_snapshots: [] as string[] };
    server.use(http.get('*/api/v1/backup', () => HttpResponse.json({ ...done, copies: damaged })) as never);
    cleanup();
    open('/server');
    await screen.findByText('2 copies abîmées sur le disque de sauvegarde', {}, slow);
    damaged.damaged_snapshots = ['20261220T020000Z'];
    cleanup();
    open('/server');
    await screen.findByText('1 ancienne sauvegarde abîmée sur le disque', {}, slow);
  });

  it('une instance restaurée ne sauvegarde qu’après une décision', async () => {
    const user = open('/server', 'admin', 'restored');
    const list = await todo();
    await user.click(
      await within(list).findByRole('button', { name: /^Décider : Sauvegardes arrêtées/ }, slow),
    );
    const dialog = await screen.findByRole('alertdialog', {}, slow);
    await waitFor(() => expect(dialog.textContent).toContain('/sauvegardes/arcmail'), slow);
    await user.click(within(dialog).getByRole('button', { name: 'Elle est arrêtée' }));
    await waitFor(() => expect(list.textContent).not.toContain('Sauvegardes arrêtées'), slow);
  });

  it('fait relire les accès revenus avec une restauration, jetons révoqués par défaut', async () => {
    const user = open('/server', 'admin', 'restored');
    const list = await todo();
    await user.click(await within(list).findByRole('button', { name: /^Vérifier : Accès revenus/ }, slow));
    const dialog = await screen.findByRole('alertdialog', {}, slow);
    const people = await within(dialog).findByRole('list', { name: 'Peuvent se connecter' }, slow);
    expect(people.textContent).toContain('camille.aubert');
    const token = within(dialog).getByRole('checkbox', { name: 'Sauvegarde externe' }) as HTMLInputElement;
    expect(token.checked).toBe(false);
    await user.click(within(dialog).getByRole('button', { name: 'C’est vérifié' }));
    await screen.findByText(/jeton révoqué|jetons révoqués/, {}, slow);
    await waitFor(() => expect(list.textContent).not.toContain('Accès revenus'), slow);
  });

  it('ne dit jamais « rien à traiter » quand une partie n’a pas été lue', async () => {
    const none = () => HttpResponse.json([]);
    server.use(
      http.get('*/api/v1/alerts', none) as never,
      http.get('*/api/v1/clock', none) as never,
      http.get('*/api/v1/tenants/:tenant/sync', none) as never,
      http.get('*/api/v1/tenants/:tenant/accounts', none) as never,
      http.get('*/api/v1/tenants/:tenant/alerts', () => HttpResponse.json({}, { status: 500 })) as never,
    );
    open('/server');
    await screen.findByText('Une partie de l’état n’a pas pu être lue.', {}, { timeout: 15_000 });
    expect(screen.queryByText('Rien à traiter')).toBeNull();
  });

  it('un administrateur d’un client n’y voit rien de l’instance', async () => {
    open('/server', 'camille.aubert');
    await todo();
    expect(screen.queryByRole('heading', { name: 'Sauvegardes' })).toBeNull();
    expect(screen.queryByRole('heading', { name: 'Place' })).toBeNull();
  });
});
