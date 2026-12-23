import { createQueryClient } from '@arcmail/api';
import { boot } from '@arcmail/ui/app';
import { startOutlook } from './host/bridge.ts';
import { makeRouter } from './router.tsx';

const queryClient = createQueryClient();
const startMock =
  import.meta.env.MODE === 'mock'
    ? async () => {
        const mock = await import('@arcmail/api/mock');
        mock.setConsultationPort(true);
        await mock.startMockApi();
      }
    : undefined;

// Page d'essai de la lecture, sans la liste : elle n'existe que sur le faux serveur.
if (import.meta.env.MODE === 'mock' && window.location.pathname === '/essai-lecture') {
  void import('./screens/read/trial/boot.tsx').then((m) => m.bootTrial(queryClient));
} else {
  const router = makeRouter(queryClient);
  // Sans hôte WebView2, rien ne se passe.
  void boot(router, queryClient, startMock).then(() => startOutlook(router, queryClient));
}
