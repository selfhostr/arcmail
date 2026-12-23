// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { EnrollScreen } from './SecondStep.tsx';

afterEach(cleanup);

describe('activation imposée', () => {
  // La clé se demande avec un état de connexion à usage unique : une fois les codes rendus il est mort, et un
  // second appel répond 401.
  it('ne redemande pas la clé quand le cache est vidé à l’entrée', async () => {
    const cache = new QueryClient();
    const load = vi.fn(async () => ({ secret: 'ABCD', uri: 'otpauth://totp/x', qr: ['1'] }));
    const screenOf = () => (
      <QueryClientProvider client={cache}>
        <EnrollScreen
          load={load}
          onSubmit={async () => ['AAAA-BBBB-CCCC-DDDD']}
          onDone={() => cache.clear()}
          onBack={() => {}}
        />
      </QueryClientProvider>
    );
    const user = userEvent.setup();
    const view = render(screenOf());
    await user.type(await screen.findByLabelText('Code'), '123456');
    await user.click(await screen.findByRole('button', { name: 'Continuer' }));
    // Le changement de page redessine l'écran avant de le retirer.
    view.rerender(screenOf());
    await new Promise((done) => setTimeout(done, 20));
    expect(load).toHaveBeenCalledTimes(1);
  });
});
