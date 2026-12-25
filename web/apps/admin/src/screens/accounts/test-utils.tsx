// L'application d'administration entière sur le faux serveur, à l'adresse voulue.
import { createQueryClient } from '@arcmail/api';
import { resetMock, type Scenario, type server as Server, server } from '@arcmail/api/mock/server';
import { QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider } from '@tanstack/react-router';
import { render } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeAll, vi } from 'vitest';
import { makeRouter } from '../../router.tsx';
import { purgePoll } from './purge.ts';

export const CABINET = 'b1f0c2a4-0000-4000-8000-000000000001';
export const ATELIER = 'b1f0c2a4-0000-4000-8000-000000000002';

/** Le faux serveur et ce que jsdom n'a pas sont posés une fois pour tous les essais (`test-setup.ts`). */
export function setupApp(): typeof Server {
  // Toute l'application se monte à chaque essai : plus lent qu'un composant seul.
  vi.setConfig({ testTimeout: 20_000 });
  beforeAll(() => {
    purgePoll.ms = 20;
  });
  // Une route ajoutée par un essai ne vaut que pour lui.
  afterEach(() => server.resetHandlers());
  return server;
}

export function open(path: string, user = 'admin', scenario: Scenario = '') {
  resetMock({ user, scenario });
  window.history.pushState({}, '', path);
  const client = createQueryClient();
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={makeRouter(client)} />
    </QueryClientProvider>,
  );
  return userEvent.setup();
}
