// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderHook } from '@testing-library/react';
import { delay } from 'msw';
import type { ReactNode } from 'react';
import { describe, expect, it } from 'vitest';
import { forget, keys, useArchiveStats } from './data.ts';
import { CABINET, setupApp } from './test-utils.tsx';

const server = setupApp();

describe('après une suppression', () => {
  it('ne redemande rien sur l’archive détruite, même à un écran pas encore à jour', async () => {
    const asked: string[] = [];
    server.events.on('request:start', ({ request }) => void asked.push(request.url));
    const stale = [{ id: 1 }, { id: 3 }] as never[];
    const client = new QueryClient();
    client.setQueryData(keys.archives(CABINET), stale);
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    );
    const screen = renderHook(() => useArchiveStats(CABINET, stale), { wrapper });
    await delay(300);
    asked.length = 0;
    forget(client, CABINET, { archives: [3] });
    // L'écran se redessine avec son ancienne liste avant d'avoir appris la suppression.
    screen.rerender();
    await delay(300);
    expect(asked.filter((url) => url.includes('/archives/3/'))).toEqual([]);
    server.events.removeAllListeners();
  });
});
