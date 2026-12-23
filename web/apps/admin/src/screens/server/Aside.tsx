// La colonne de droite : la place sur les disques et l'intégrité des archives.
import { api, errorMessage, type Schemas } from '@arcmail/api';
import { ago, InfoTip, LoadError, SkeletonRows, showToast, TextButton, type Tone } from '@arcmail/ui';
import { useQueries, useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import type { Client } from '../../attention.ts';
import { active } from '../../tasks.ts';
import { notify } from '../tenants/api.ts';
import css from './Server.module.css';
import { t } from './strings.ts';

const FILES = ['pack_missing', 'pack_damaged', 'pack_unknown', 'message_damaged'];
const JOURNAL = ['journal_blocked', 'journal_damaged', 'database_damaged'];

export function Aside({ clients }: { clients: readonly Client[] }) {
  return (
    <aside className={css.aside}>
      <Place clients={clients} />
      <Integrity clients={clients} />
    </aside>
  );
}

function Place({ clients }: { clients: readonly Client[] }) {
  const disk = useQuery({
    queryKey: ['instance', 'disk'],
    queryFn: ({ signal }) => api('get', '/api/v1/disk', { signal }),
    refetchInterval: 30_000,
  });
  const read = clients.filter((c) => c.rights.read && !c.tenant.refused);
  const backlog = useQueries({
    queries: read.map((c) => ({
      queryKey: ['tenant', c.tenant.id, 'backlog'],
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        api('get', '/api/v1/tenants/{tenant}/backlog', { path: { tenant: c.tenant.id }, signal }),
      refetchInterval: 10_000,
    })),
  });
  const total = (key: 'messages' | 'stored_bytes' | 'original_bytes') =>
    read.reduce((sum, c) => sum + (c.stats?.[key] ?? 0), 0);
  const counted = read.length > 0 && read.every((c) => c.stats);
  const waiting = (['index', 'extraction', 'journal'] as const)
    .map((key) => ({ key, n: backlog.reduce((sum, q) => sum + (q.data?.[key] ?? 0), 0) }))
    .filter((x) => x.n > 0);

  return (
    <section aria-label={t.place}>
      <h2>{t.place}</h2>
      {disk.isError ? (
        <LoadError message={t.diskError} onRetry={() => void disk.refetch()} />
      ) : !disk.data ? (
        <SkeletonRows count={2} />
      ) : (
        <>
          <Volume name={t.data} volume={disk.data.data} />
          {disk.data.backup && <Volume name={t.backupDisk} volume={disk.data.backup} />}
        </>
      )}
      {counted && (
        <p className={css.figure}>
          {t.mail(total('messages'), total('stored_bytes'))}
          <InfoTip label={t.originalLabel}>{t.original(total('original_bytes'))}</InfoTip>
        </p>
      )}
      {waiting.map((x) => (
        <p key={x.key} className={css.figure}>
          {t.pending[x.key](x.n)}
        </p>
      ))}
    </section>
  );
}

function Volume({ name, volume }: { name: string; volume: Schemas['DiskVolume'] }) {
  const used = volume.total_bytes ? Math.round((1 - volume.free_bytes / volume.total_bytes) * 100) : 0;
  return (
    <div className={css.volume}>
      <span>{name}</span>
      <span className={css.free}>{t.free(volume.free_bytes, volume.total_bytes)}</span>
      {/* La jauge redit à l'œil ce que la ligne dit en toutes lettres. */}
      <span className={css.meter} aria-hidden="true" data-low={volume.low || undefined}>
        <span style={{ width: `${used}%` }} />
      </span>
    </div>
  );
}

function Integrity({ clients }: { clients: readonly Client[] }) {
  const client = useQueryClient();
  const navigate = useNavigate();
  const checked = clients.filter((c) => c.rights.check && !c.tenant.refused);
  const tasks = useQueries({
    queries: checked.map((c) => ({
      queryKey: ['admin', c.tenant.id, 'maintenance'],
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        api('get', '/api/v1/tenants/{tenant}/maintenance', { path: { tenant: c.tenant.id }, signal }),
      refetchInterval: (q: { state: { data?: Schemas['MaintenanceTaskStatus'][] } }) =>
        q.state.data?.some(active) ? 2000 : false,
    })),
  });
  const scrubs = tasks.map((q) => q.data?.find((x) => x.task === 'scrub'));
  const running = scrubs.some(active);
  const last = scrubs
    .map((x) => x?.last_success_at)
    .filter((x): x is string => !!x)
    .sort()
    .at(-1);
  const bad = (kinds: string[]) => clients.find((c) => c.alerts?.some((a) => kinds.includes(a.kind)));
  const damaged = bad(FILES);
  const journal = bad(JOURNAL);
  const readable = journal ?? clients.find((c) => c.rights.read && !c.tenant.refused);

  const files: { tone: Tone; title: string } = damaged
    ? { tone: 'bad', title: t.files.damaged }
    : running
      ? { tone: 'busy', title: t.files.running }
      : tasks.some((q) => q.isError)
        ? { tone: 'warn', title: t.files.error }
        : last
          ? { tone: 'ok', title: t.files.ok }
          : { tone: 'muted', title: t.files.never };

  const verify = async () => {
    try {
      await Promise.all(
        checked.map((c) =>
          api('post', '/api/v1/tenants/{tenant}/maintenance/{task}', {
            path: { tenant: c.tenant.id, task: 'scrub' },
          }),
        ),
      );
      notify(t.verifying);
    } catch (e) {
      showToast({ text: errorMessage(e), tone: 'error', close: { label: 'Fermer' } });
    }
    await client.invalidateQueries({ queryKey: ['admin'] });
  };
  const open = (tenant: string, view: 'journal' | 'checks') =>
    void navigate({ to: `/clients/${tenant}`, search: { view } } as never);

  return (
    <section aria-label={t.integrity}>
      <h2>{t.integrity}</h2>
      <ul className={css.lines}>
        <li className={css.line}>
          <span className={css.dot} data-tone={files.tone} aria-hidden="true" />
          <span className={css.text}>
            <span className={css.label}>{files.title}</span>
            {last && <span className={css.sub}>{t.files.last(ago(last) ?? '')}</span>}
          </span>
          {damaged ? (
            <TextButton aria-label={t.seeDamaged} onPress={() => open(damaged.tenant.id, 'checks')}>
              {t.see}
            </TextButton>
          ) : (
            <TextButton
              aria-label={t.verifyFiles}
              isDisabled={running || checked.length === 0}
              onPress={() => void verify()}
            >
              {t.verify}
            </TextButton>
          )}
        </li>
        {readable && (
          <li className={css.line}>
            <span className={css.dot} data-tone={journal ? 'bad' : 'ok'} aria-hidden="true" />
            <span className={css.text}>
              <span className={css.label}>{journal ? t.journalBad : t.journalOk}</span>
            </span>
            <TextButton
              aria-label={t.openJournal}
              onPress={() => open(readable.tenant.id, journal ? 'checks' : 'journal')}
            >
              {t.open}
            </TextButton>
          </li>
        )}
      </ul>
    </section>
  );
}
