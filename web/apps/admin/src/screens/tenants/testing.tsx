// L'application entière sur le faux serveur, ouverte à une adresse, avec une session ou sans.
import { createQueryClient } from '@arcmail/api';
import { resetMock } from '@arcmail/api/mock/server';
import { QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider } from '@tanstack/react-router';
import { render } from '@testing-library/react';
import { userEvent } from '@testing-library/user-event';
import { makeRouter } from '../../router.tsx';

export function open(path: string, options: Parameters<typeof resetMock>[0] = { user: 'admin' }) {
  resetMock(options);
  window.history.pushState({}, '', path);
  const queryClient = createQueryClient();
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={makeRouter(queryClient)} />
    </QueryClientProvider>,
  );
  return userEvent.setup();
}
