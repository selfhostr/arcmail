// L'adresse d'un client sans liste (`/t/<client>`) : à l'ouverture, depuis Outlook ou par un ancien lien. Elle
// renvoie à la boîte de réception, ou dit qu'il n'y a aucun compte.
import { EmptyState, IconMail, LoadError, Skeleton } from '@arcmail/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { useEffect } from 'react';
import { arrivalScope } from '../../shell/arrival.ts';
import { href, scopePath } from '../../shell/paths.ts';
import { t as shell } from '../../shell/strings.ts';
import s from './MailScreen.module.css';
import { t } from './strings.ts';

export function Arrival({ tenant, message }: { tenant: string; message: string | undefined }) {
  const client = useQueryClient();
  const router = useRouter();
  const found = useQuery({
    queryKey: ['arrival', tenant],
    queryFn: () => arrivalScope(client, tenant),
    // La réponse se relit à chaque arrivée.
    gcTime: 0,
  });
  const to = found.data;
  useEffect(() => {
    if (to) router.history.replace(href(scopePath(tenant, to), { m: message }));
  }, [to, tenant, message, router]);
  return (
    <div className={s.readingEmpty}>
      {found.isError ? (
        <LoadError message={t.listError} onRetry={() => void found.refetch()} />
      ) : to === null ? (
        <EmptyState
          level={1}
          icon={<IconMail />}
          title={shell.noAccounts}
          description={shell.noAccountsHint}
        />
      ) : (
        <div role="status" aria-label={t.loading}>
          <Skeleton width={240} />
        </div>
      )}
    </div>
  );
}
