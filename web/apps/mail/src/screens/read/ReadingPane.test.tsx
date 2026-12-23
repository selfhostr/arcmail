// @vitest-environment jsdom
import { createQueryClient } from '@arcmail/api';
import { essais, resetMock, server, withReading } from '@arcmail/api/mock/server';
import { QueryClientProvider } from '@tanstack/react-query';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { ReadingPane, type ReadingPaneProps } from './ReadingPane.tsx';

const TENANT = 'b1f0c2a4-0000-4000-8000-000000000001';

const real = globalThis.fetch;
beforeAll(() => {
  withReading();
  server.listen({ onUnhandledFrame: 'bypass' });
  const intercepted = globalThis.fetch;
  // Node ne résout pas un chemin relatif ; jsdom n'a pas le même AbortSignal que Node.
  vi.stubGlobal('fetch', (input: string, init?: RequestInit) => {
    const { signal: _, ...rest } = init ?? {};
    return intercepted(new URL(input, 'http://arcmail.test'), rest);
  });
});
beforeEach(() => resetMock({ user: 'admin' }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
  globalThis.fetch = real;
});

function open(message: number, props: Partial<ReadingPaneProps> = {}) {
  const onClose = vi.fn();
  render(
    <QueryClientProvider client={createQueryClient()}>
      <ReadingPane tenant={TENANT} message={message} onClose={onClose} {...props} />
    </QueryClientProvider>,
  );
  return { onClose };
}

describe('lecture', () => {
  it('montre l’en-tête, surligne le sujet et déplie les destinataires', async () => {
    open(essais.pieces, { terms: ['renovation'] });
    const heading = await screen.findByRole('heading', { level: 2 });
    expect(heading.textContent).toBe('Dossier complet de la rénovation');
    expect(heading.querySelector('mark')?.textContent).toBe('rénovation');
    expect(screen.getByText('marc.vuillemin@regie-tilleuls.example.net')).toBeTruthy();
    await userEvent.click(screen.getByRole('button', { name: 'Tous les destinataires' }));
    const list = await screen.findByRole('dialog', { name: 'Tous les destinataires' });
    expect(within(list).getAllByRole('listitem')).toHaveLength(3);
  });

  it('montre le seul message demandé d’une conversation', async () => {
    open(essais.conversation);
    await screen.findByRole('heading', { level: 2 });
    expect(screen.getAllByRole('article')).toHaveLength(1);
    expect(screen.queryByRole('region', { name: /plus (anciens|récents)/ })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Plus d’actions' }));
    expect(screen.queryByRole('menuitem', { name: /conversation/i })).toBeNull();
  });

  it('demande avant d’enregistrer un fichier à risque, et avant le tout', async () => {
    open(essais.pieces);
    const block = await screen.findByRole('region', { name: '12 pièces jointes' });
    expect(within(block).getAllByRole('listitem')).toHaveLength(12);
    await userEvent.click(within(block).getByRole('button', { name: /installateur\.pdf\.exe/ }));
    expect((await screen.findByRole('alertdialog')).textContent).toContain('programme ou un script (EXE)');
    await userEvent.click(screen.getByRole('button', { name: 'Annuler' }));
    await userEvent.click(within(block).getByRole('button', { name: 'Tout enregistrer' }));
    expect((await screen.findByRole('alertdialog')).textContent).toContain('releveexcod.exe'.slice(0, 6));
  });

  it('dit qu’un message est introuvable, ou illisible', async () => {
    const { onClose } = open(999_999);
    expect(await screen.findByRole('heading', { name: 'Message introuvable' })).toBeTruthy();
    await userEvent.click(screen.getByRole('button', { name: 'Fermer' }));
    expect(onClose).toHaveBeenCalled();
    cleanup();
    open(essais.illisible);
    expect(await screen.findByRole('heading', { name: 'Message illisible' }, { timeout: 5000 })).toBeTruthy();
  });

  it('montre ce qui est propre à l’archive', async () => {
    open(essais.citations);
    await userEvent.click(await screen.findByRole('button', { name: 'Dans l’archive' }));
    const panel = await screen.findByRole('dialog', { name: 'Dans l’archive' });
    await waitFor(() => expect(panel.textContent).toContain('Camille Aubert, Messagerie actuelle'));
    expect(panel.textContent).toContain('31 décembre 2036');
    expect(within(panel).getByTitle('INBOX').textContent).toBe('Réception');
    expect(panel.textContent).toContain('Lu');
  });

  it('ferme avec u et Échap, ouvre la recherche avec Ctrl F', async () => {
    const { onClose } = open(essais.citations);
    await screen.findByRole('heading', { level: 2 });
    fireEvent.keyDown(document.body, { key: 'f', ctrlKey: true });
    expect(screen.getByRole('searchbox')).toBeTruthy();
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(screen.queryByRole('searchbox')).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.keyDown(document.body, { key: 'u' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('n’a aucune action qui modifie le mail', async () => {
    open(essais.citations);
    await screen.findByRole('heading', { level: 2 });
    expect(
      screen.queryByRole('button', { name: /répondre|transférer|corbeille|supprimer|déplacer|suivre/i }),
    ).toBeNull();
  });
});
