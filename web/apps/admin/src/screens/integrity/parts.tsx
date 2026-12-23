// Ce que les panneaux de l'intégrité ont en propre : colonnes, états d'une lecture, travail en cours.
import { LoadError, Loading } from '@arcmail/ui';
import type { ReactNode } from 'react';
import s from './parts.module.css';

export function Columns({ children }: { children: ReactNode }) {
  return <div className={s.columns}>{children}</div>;
}

export function Column({ children }: { children: ReactNode }) {
  return <div className={s.column}>{children}</div>;
}

/** Le chargement, l'échec ou le contenu d'une lecture : les trois états au même endroit. */
export function Query<T>({
  query,
  error,
  children,
}: {
  query: { data: T | undefined; isError: boolean; refetch: () => unknown };
  error: string;
  children: (data: T) => ReactNode;
}) {
  if (query.data !== undefined) return children(query.data);
  if (query.isError) return <LoadError message={error} onRetry={() => void query.refetch()} />;
  return <Loading />;
}

/** Un travail en cours dont le serveur ne dit pas l'avancement : une barre qui passe, et depuis quand. */
export function Working({ label }: { label: string }) {
  return (
    <span className={s.working} role="status">
      <span>{label}</span>
      <span className={s.bar} aria-hidden="true" />
    </span>
  );
}

export function ErrorLine({ children }: { children: ReactNode }) {
  return (
    <p role="alert" className={s.error}>
      {children}
    </p>
  );
}
