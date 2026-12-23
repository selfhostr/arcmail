// @vitest-environment jsdom
import type { JournalEntry } from '@arcmail/api';
import { resetMock, server } from '@arcmail/api/mock/server';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { HttpResponse, http } from 'msw';
import { describe, expect, it, vi } from 'vitest';
import { dateTime } from '../../format.ts';
import { open } from '../../test-app.tsx';
import { describe as describeEntry } from './describe.ts';

const CABINET = 'b1f0c2a4-0000-4000-8000-000000000001';

describe('journal et intégrité', () => {
  it('un auditeur lit et vérifie le journal sans rien pouvoir changer', async () => {
    resetMock({ user: 'controle' });
    const user = userEvent.setup();
    open(`/clients/${CABINET}?view=checks`);
    expect(await screen.findByRole('button', { name: 'Vérifier : Journal' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Vérifier : Base' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Vérifier : Fichiers' })).toBeNull();
    expect(await screen.findByText('Fichier 7d3a9c41')).toBeTruthy();
    expect(screen.queryByRole('button', { name: /^Actions/ })).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Vérifier : Journal' }));
    expect((await screen.findAllByText(/Intact : 18/)).length).toBeGreaterThan(0);
  });

  it('montre le journal du plus récent au plus ancien, à l’heure locale, l’instant UTC au survol', async () => {
    // Les trente derniers jours se comptent depuis la date des données d'essai.
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(new Date('2026-12-22T09:30:00Z'));
    resetMock({ user: 'admin' });
    open(`/clients/${CABINET}?view=journal`);
    expect(await screen.findByText('Horloge avancée', { selector: 'td' })).toBeTruthy();
    expect(screen.getByText(/^serveur : 17 décembre 2026/)).toBeTruthy();
    const dates = [...document.querySelectorAll('td:first-child > time')].map((e) =>
      e.getAttribute('datetime'),
    );
    expect(dates.length).toBeGreaterThan(1);
    expect(dates).toEqual([...dates].sort().reverse());
    // L'info-bulle ne s'ouvre qu'au clavier.
    await userEvent.setup().tab();
    act(() => screen.getByText(dateTime('2026-12-16T07:30:00Z')).focus());
    expect((await screen.findByRole('tooltip')).textContent).toBe('2026-12-16 07:30:00 UTC');
    vi.useRealTimers();
  });

  it('charge le journal page par page, en partant du plus récent', async () => {
    resetMock({ user: 'admin' });
    const asked: string[] = [];
    const entry = (seq: number) => ({ seq, at: '2026-12-20T08:00:00Z', kind: 'scrub', data: {} });
    server.use(
      http.get('*/api/v1/tenants/:tenant/journal', ({ request }) => {
        const query = new URL(request.url).searchParams;
        asked.push(`${query.get('order')} ${query.get('from')}`);
        return HttpResponse.json(
          query.get('from') ? { entries: [entry(1)], next: null } : { entries: [entry(2)], next: 1 },
        );
      }) as never,
    );
    const user = userEvent.setup();
    open(`/clients/${CABINET}?view=journal`);
    await user.click(await screen.findByRole('button', { name: 'Afficher la suite' }));
    await waitFor(() => expect(document.querySelectorAll('tbody tr')).toHaveLength(2));
    expect(screen.queryByRole('button', { name: 'Afficher la suite' })).toBeNull();
    expect(asked).toEqual(['desc null', 'desc 1']);
  });

  it('nomme le nombre de mails touchés et accepte la perte avec le nom du client', async () => {
    resetMock({ user: 'admin' });
    const user = userEvent.setup();
    open(`/clients/${CABINET}?view=checks`);
    await user.click(await screen.findByRole('button', { name: 'Actions : Fichier 7d3a9c41' }));
    await user.click(screen.getByRole('menuitem', { name: 'Accepter la perte…' }));
    const confirm = await screen.findByRole('alertdialog');
    expect(confirm.textContent).toContain('12 mails');
    const accept = within(confirm).getByRole('button', { name: 'Accepter la perte' });
    expect(accept.hasAttribute('disabled')).toBe(true);
    await user.type(within(confirm).getByRole('textbox'), 'Cabinet Exemple');
    await user.click(accept);
    expect(await screen.findByText(/Perte acceptée le/)).toBeTruthy();
  });
});

describe('journal', () => {
  it('accorde les nombres', () => {
    const names = { account: () => '', archive: () => '' };
    const entry = (kind: string, data: object) => ({ kind, data }) as unknown as JournalEntry;
    expect(describeEntry(entry('access', { count: 1, kind: 'consultation' }), names)).toBe('1 consultation');
    expect(describeEntry(entry('access', { count: 2, kind: 'search' }), names)).toBe('2 recherches');
    expect(describeEntry(entry('batch_archived', { count: 1 }), names)).toBe('1 mail');
  });
});
