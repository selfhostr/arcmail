// « L'heure est juste », avec l'écart sous les yeux avant de confirmer. Sans client : tous ceux qui attendent.
import { api, errorMessage, type Schemas } from '@arcmail/api';
import { ConfirmDialog, LoadError, Note, SkeletonRows, showToast } from '@arcmail/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { dateTime, duration } from '../../format.ts';
import { notify } from '../tenants/api.ts';
import { t } from './strings.ts';

type TenantClock = Schemas['TenantClock'];

const unsure = (c: TenantClock) => !!c.clock && c.clock.status !== 'sound';

export function ClockDialog({ tenant, onClose }: { tenant: string | null; onClose: () => void }) {
  const client = useQueryClient();
  // L'heure montrée est lue au moment de demander : le serveur refuse une heure vieille de dix minutes.
  const clocks = useQuery({
    queryKey: ['admin', 'clock-asked', tenant],
    queryFn: ({ signal }) => api('get', '/api/v1/clock', { signal }),
    staleTime: 0,
    gcTime: 0,
  });
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const list = (clocks.data ?? []).filter((c) => unsure(c) && (tenant === null || c.tenant === tenant));
  const first = list[0]?.clock;
  const gap = (c: TenantClock) => {
    const size = duration(c.clock?.gap_seconds ?? 0);
    return c.clock?.status === 'ahead' ? t.ahead(size) : t.behind(size);
  };

  const confirm = async () => {
    if (!first) return;
    setPending(true);
    setFailure(null);
    const body = { shown: first.now };
    try {
      if (tenant === null) {
        const results = await api('post', '/api/v1/clock/accept', { body });
        for (const r of results) {
          if (r.outcome === 'failed') {
            showToast({ text: t.failed(r.name, r.error ?? ''), tone: 'error', close: { label: 'Fermer' } });
          } else if (r.outcome !== 'sound') notify(t.accepted(r.name, r.corrected));
        }
      } else {
        const result = await api('post', '/api/v1/tenants/{tenant}/clock/accept', {
          path: { tenant },
          body,
        });
        notify(t.accepted(list[0]?.name ?? '', result.corrected));
      }
      onClose();
      await client.invalidateQueries();
    } catch (e) {
      setFailure(errorMessage(e));
    } finally {
      setPending(false);
    }
  };

  return (
    <ConfirmDialog
      open
      title={tenant === null ? t.clockAllTitle : t.clockTitle(list[0]?.name ?? '')}
      body={first ? t.clockBody(dateTime(first.now)) : ''}
      confirmLabel={t.clockConfirm}
      pending={pending}
      canConfirm={!!first && !clocks.isFetching}
      error={failure}
      onCancel={onClose}
      onConfirm={() => void confirm()}
    >
      {clocks.isPending ? (
        <SkeletonRows count={1} />
      ) : clocks.isError ? (
        <LoadError message={t.clockError} onRetry={() => void clocks.refetch()} />
      ) : !first ? (
        <Note>{t.clockSound}</Note>
      ) : tenant === null ? (
        list.map((c) => <Note key={c.tenant}>{t.gapLine(c.name, gap(c))}</Note>)
      ) : (
        <Note>
          {first.status === 'ahead'
            ? t.gapAhead(duration(first.gap_seconds))
            : t.gapBehind(duration(first.gap_seconds))}
        </Note>
      )}
    </ConfirmDialog>
  );
}
