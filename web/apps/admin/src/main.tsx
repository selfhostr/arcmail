import { createQueryClient } from '@arcmail/api';
import { boot } from '@arcmail/ui/app';
import { makeRouter } from './router.tsx';

const queryClient = createQueryClient();
const startMock =
  import.meta.env.MODE === 'mock'
    ? async () => (await import('@arcmail/api/mock')).startMockApi()
    : undefined;

void boot(makeRouter(queryClient), queryClient, startMock);
