import { QueryClient } from '@tanstack/react-query';
import { ApiError } from './errors.ts';

/** Une archive change peu : on relit après 30 s. Un refus (4xx) ne se réessaie pas. */
export function createQueryClient(): QueryClient {
  return new QueryClient({
    defaultOptions: {
      queries: {
        staleTime: 30_000,
        retry: (count, error) => !(error instanceof ApiError && error.status < 500) && count < 2,
        refetchOnWindowFocus: false,
      },
      mutations: { retry: false },
    },
  });
}
