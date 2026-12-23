// @vitest-environment jsdom
import { screen, waitFor, within } from '@testing-library/react';
import { delay, HttpResponse, http } from 'msw';
import { describe, expect, it } from 'vitest';
import { open, setupApp } from '../accounts/test-utils.tsx';
import { isIp, isNetwork, isOrigin } from './validate.ts';

const server = setupApp();
const slow = { timeout: 5000 };
const select = (name: string) => screen.findByRole('combobox', { name }, slow) as Promise<HTMLSelectElement>;
const text = (name: string) => screen.findByRole('textbox', { name }, slow) as Promise<HTMLInputElement>;

describe('réglages', () => {
  it('contrôle les listes réseau', () => {
    expect([isNetwork('10.0.0.0/8'), isNetwork('2001:db8::/32'), isNetwork('10.0.0.1')]).toEqual([
      true,
      true,
      true,
    ]);
    expect([isNetwork('10.0.0.0/33'), isNetwork('hote'), isIp('300.1.1.1')]).toEqual([false, false, false]);
    expect([isOrigin('https://a.example.com:8443'), isOrigin('*'), isOrigin('https://a/x')]).toEqual([
      true,
      false,
      false,
    ]);
  });

  it('enregistre au changement et le dit ; « Avancé » est replié', async () => {
    const sent: unknown[] = [];
    server.use(
      http.patch('*/api/v1/settings', async ({ request }) => {
        sent.push(await request.clone().json());
      }) as never,
    );
    const user = open('/settings');
    await user.selectOptions(await select('Copier les boîtes toutes les'), '1 heure');
    await screen.findByText('Enregistré', {}, slow);
    expect(sent).toEqual([{ sync_interval_secs: 3600 }]);
    expect(screen.getByText('Avancé').closest('details')?.open).toBe(false);
    expect(screen.queryByRole('button', { name: /Modifier/ })).toBeNull();
  });

  it('coupe le nettoyage des serveurs mail pour toute l’instance', async () => {
    const sent: unknown[] = [];
    server.use(
      http.patch('*/api/v1/settings', async ({ request }) => {
        sent.push(await request.clone().json());
      }) as never,
    );
    const user = open('/settings');
    const field = await select('Nettoyage des serveurs mail');
    expect(field.value).toBe('on');
    await user.selectOptions(field, 'Coupé');
    await waitFor(() => expect(sent).toEqual([{ mailbox_cleanup: false }]), slow);
  });

  it('accepte une valeur hors liste', async () => {
    const user = open('/settings');
    const keep = await select('Garder');
    await user.selectOptions(keep, 'Autre…');
    await user.type(screen.getByRole('textbox', { name: 'Garder (jours)' }), '45{Enter}');
    await waitFor(async () => expect((await select('Garder')).value).toBe('45'), slow);
  });

  it('un échec remet l’ancienne valeur et dit pourquoi sous le champ', async () => {
    server.use(
      http.patch('*/api/v1/settings', () =>
        HttpResponse.json({ code: 'invalid', message: 'refusé par le serveur' }, { status: 400 }),
      ) as never,
    );
    const user = open('/settings');
    const field = await select('Boîtes en même temps');
    const before = field.value;
    await user.selectOptions(field, '16');
    expect((await screen.findByRole('alert', {}, slow)).textContent).toContain('refusé');
    expect(field.value).toBe(before);
  });

  it('refuse un réseau illisible sans l’envoyer', async () => {
    const user = open('/settings');
    await user.click(await screen.findByText('Avancé'));
    const field = await text('Serveurs mail autorisés');
    const before = field.value;
    await user.clear(field);
    await user.type(field, 'nimporte{Enter}');
    expect(screen.getByText('Réseau illisible : nimporte')).toBeTruthy();
    expect(field.value).toBe(before);
    await user.clear(field);
    await user.type(field, '10.0.0.0/8{Enter}');
    await waitFor(() => expect(field.value).toBe('10.0.0.0/8'), slow);
    await screen.findByText('Enregistré', {}, slow);
  });

  it('n’écrase pas un réglage d’entretien par le suivant', async () => {
    const sent: { recompression: { enabled: boolean }; scrub: { period_days: number } }[] = [];
    server.use(
      http.put('*/api/v1/maintenance/settings', async ({ request }) => {
        sent.push((await request.clone().json()) as (typeof sent)[number]);
        await delay(150);
      }) as never,
    );
    const user = open('/settings');
    await user.click(await screen.findByText('Avancé'));
    await user.click(await screen.findByRole('checkbox', { name: 'Recompresser les fichiers pleins' }, slow));
    await user.selectOptions(await select('Relire tous les mails en'), '180 jours');
    await waitFor(() => expect(sent).toHaveLength(2), slow);
    expect([sent[1]?.recompression.enabled, sent[1]?.scrub.period_days]).toEqual([true, 180]);
  });

  it('ne modifie jamais un réglage d’entretien que l’écran ne montre pas', async () => {
    // Des valeurs réglées en ligne de commande, qu'aucun défaut ne peut imiter.
    const current = {
      enabled: false,
      load_percent: 7,
      window_hours: 9,
      backup: { destination: '/ailleurs', keep_days: 41 },
      anchors: { export_dir: '/preuves', timestamp_user: 'u' },
      compaction: { dead_percent: 33, max_dead_days: 77, min_small_packs: 11 },
      recompression: { enabled: false, level: 5, long_distance: false, block_size: 2_097_152 },
      scrub: { period_days: 90, sample_messages: 1234 },
    };
    const sent: unknown[] = [];
    server.use(
      http.get('*/api/v1/maintenance/settings', () => HttpResponse.json(current)) as never,
      http.put('*/api/v1/maintenance/settings', async ({ request }) => {
        const body = (await request.json()) as object;
        sent.push(body);
        return HttpResponse.json(body);
      }) as never,
    );
    const user = open('/settings');
    await user.click(await screen.findByText('Avancé'));
    await user.selectOptions(await select('Relire tous les mails en'), '180 jours');
    await waitFor(() => expect(sent).toHaveLength(1), slow);
    expect(sent[0]).toEqual({ ...current, scrub: { ...current.scrub, period_days: 180 } });
    for (const gone of ['Entretien automatique', 'Charge', 'Compression', 'Mails vérifiés par passage']) {
      expect(screen.queryByText(gone)).toBeNull();
    }
  });

  it('n’affiche jamais le mot de passe d’horodatage', async () => {
    const user = open('/settings');
    await user.click(await screen.findByText('Avancé'));
    const field = (await screen.findByLabelText('Mot de passe du service')) as HTMLInputElement;
    expect([field.type, field.value]).toEqual(['password', '']);
  });

  it('les utilisateurs de l’instance : le dernier administrateur ne se retire pas', async () => {
    const user = open('/settings');
    await user.click(await screen.findByRole('button', { name: 'Gérer : Utilisateurs de l’instance' }));
    await user.click(await screen.findByRole('button', { name: 'Actions : admin' }, slow));
    await user.click(screen.getByRole('menuitem', { name: 'Retirer l’administration de l’instance…' }));
    const dialog = await screen.findByRole('alertdialog');
    await user.click(within(dialog).getByRole('button', { name: 'Retirer' }));
    expect((await within(dialog).findByRole('alert')).textContent).toBe(
      'C’est le dernier administrateur : nommez-en un autre d’abord.',
    );
  });

  it('ne montre rien à qui n’administre pas l’instance', async () => {
    open('/settings', 'camille.aubert');
    expect(await screen.findByText('Réservé à l’administrateur de l’instance', {}, slow)).toBeTruthy();
    expect(screen.queryByRole('combobox')).toBeNull();
  });
});
