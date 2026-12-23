// Les essais de composants parlent au faux serveur ; Node ne résout pas un chemin relatif, on le rattache à une
// origine d'essai.
import { resetMock, server } from '@arcmail/api/mock/server';
import { cleanup, configure } from '@testing-library/react';
import { afterAll, afterEach, beforeAll, beforeEach, vi } from 'vitest';

// Une VM chargée met plus d'une seconde à monter un premier écran.
configure({ asyncUtilTimeout: 5000 });

const real = globalThis.fetch;
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  const intercepted = globalThis.fetch;
  vi.stubGlobal('fetch', (input: string, init?: RequestInit) =>
    intercepted(new URL(input, 'http://arcmail.test'), init),
  );
  // Ce que jsdom n'a pas.
  window.matchMedia ??= (query: string) =>
    ({
      matches: false,
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }) as unknown as MediaQueryList;
  window.scrollTo = () => {};
});
beforeEach(() => {
  resetMock();
  localStorage.clear();
  sessionStorage.clear();
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
  globalThis.fetch = real;
});
