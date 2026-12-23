// Démarrage d'une application : thème et modalité d'entrée, faux serveur en mode `mock`, puis React.
import { type QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { type AnyRouter, RouterProvider } from '@tanstack/react-router';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { installInputModality } from '../a11y/inputModality.ts';
import { ErrorBoundary } from '../pages/ErrorBoundary.tsx';
import '../styles/global.css';

export async function boot(router: AnyRouter, queryClient: QueryClient, startMock?: () => Promise<void>) {
  installInputModality();
  await startMock?.();
  const root = document.getElementById('root');
  if (!root) throw new Error('#root is missing');
  createRoot(root).render(
    <StrictMode>
      <ErrorBoundary>
        <QueryClientProvider client={queryClient}>
          <RouterProvider router={router} />
        </QueryClientProvider>
      </ErrorBoundary>
    </StrictMode>,
  );
}
