import { api } from '@arcmail/api';
import { queryOptions } from '@tanstack/react-query';

/** L'instance attend-elle son premier administrateur ? */
export const setupQuery = queryOptions({
  queryKey: ['setup'],
  queryFn: ({ signal }) => api('get', '/api/v1/setup', { signal }),
  staleTime: 60_000,
  retry: false,
});

export const KEY_REMINDER = 'arcmail.admin.key-reminder';
