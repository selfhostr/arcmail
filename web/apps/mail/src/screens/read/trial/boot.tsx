// La page d'essai : le volet de lecture seul, à la largeur qu'il aura à côté de la liste. Chargée seulement en
// mode `mock` (`/essai-lecture?message=2001&terms=facture`).
import { api } from '@arcmail/api';
import { essais, setConsultationPort, startMockApi } from '@arcmail/api/mock';
import { Announcer, installInputModality, ToastRegion } from '@arcmail/ui';
import '@arcmail/ui/global.css';
import { type QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ReadingPane } from '../ReadingPane.tsx';
import s from './trial.module.css';

function Trial() {
  const params = new URLSearchParams(window.location.search);
  const asked = params.get('essai');
  const [message, setMessage] = useState<number | null>(
    asked ? (essais[asked as keyof typeof essais] ?? null) : Number(params.get('message')) || essais.bulletin,
  );
  const terms = params.get('terms')?.split(' ') ?? [];
  return (
    <div className={s.page}>
      <div className={s.nav} />
      <nav className={s.list} aria-label="Essais">
        {Object.entries(essais).map(([name, id]) => (
          <button key={name} type="button" aria-current={id === message} onClick={() => setMessage(id)}>
            {name}
          </button>
        ))}
      </nav>
      <main className={s.main} id="main">
        {message === null ? (
          <p className={s.none}>Aucun message</p>
        ) : (
          <ReadingPane
            tenant="b1f0c2a4-0000-4000-8000-000000000001"
            message={message}
            terms={terms}
            onClose={() => setMessage(null)}
          />
        )}
      </main>
    </div>
  );
}

export async function bootTrial(queryClient: QueryClient) {
  installInputModality();
  setConsultationPort(true);
  await startMockApi();
  await api('post', '/api/v1/auth/login', { body: { login: 'admin', password: 'arcmail-demo' } });
  const root = document.getElementById('root');
  if (!root) throw new Error('#root is missing');
  createRoot(root).render(
    <QueryClientProvider client={queryClient}>
      <Trial />
      <Announcer />
      <ToastRegion />
    </QueryClientProvider>,
  );
}
