// Le journal : qui, quoi, quand. Les dates sont celles que le journal garde, en UTC ; l'heure du serveur s'ajoute
// quand elle s'en écartait.
import { api, type JournalEntry } from '@arcmail/api';
import { cx, Empty, InfoTip, kit, LoadError, Loading, Select, TextButton } from '@arcmail/ui';
import { useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { Focusable, Tooltip, TooltipTrigger } from 'react-aria-components';
import { dateTime, utc } from '../../format.ts';
import { describe } from './describe.ts';
import s from './Journal.module.css';
import { useNames } from './queries.ts';
import { kinds, t } from './strings.ts';

/** Entrées montrées à la fois. */
const SHOWN = 100;

/** Les trente derniers jours, pour commencer. */
const monthAgo = () => new Date(Date.now() - 30 * 86_400_000).toISOString().slice(0, 10);

/** La date à l'heure locale ; l'instant exact en UTC au survol. */
function When({ iso, label = (date: string) => date }: { iso: string; label?: (date: string) => string }) {
  return (
    <TooltipTrigger delay={250} closeDelay={0}>
      <Focusable>
        {/* biome-ignore lint/a11y/noNoninteractiveTabindex: l'info-bulle doit s'ouvrir au clavier. */}
        <time dateTime={iso} tabIndex={0}>
          {label(dateTime(iso))}
        </time>
      </Focusable>
      <Tooltip placement="top" offset={6} className={kit.tip}>
        {utc(iso)}
      </Tooltip>
    </TooltipTrigger>
  );
}

export function Journal({ tenant }: { tenant: string }) {
  const [actor, setActor] = useState('');
  const [kind, setKind] = useState('');
  const [from, setFrom] = useState(monthAgo);
  const [to, setTo] = useState('');
  const names = useNames(tenant);
  const users = useQuery({
    queryKey: ['admin', tenant, 'users'],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/users', { path: { tenant }, signal }),
    retry: false,
  }).data;
  // Du plus récent au plus ancien, une page à la fois : des années de journal ne tiendraient pas dans l'onglet.
  const journal = useInfiniteQuery({
    queryKey: ['admin', tenant, 'journal', actor, kind, from, to],
    initialPageParam: null as number | null,
    queryFn: ({ pageParam, signal }) =>
      api('get', '/api/v1/tenants/{tenant}/journal', {
        path: { tenant },
        query: {
          order: 'desc',
          limit: SHOWN,
          ...(pageParam === null ? {} : { from: pageParam }),
          ...(actor ? { actor } : {}),
          ...(kind ? { kind } : {}),
          // Les jours choisis sont ceux du navigateur.
          ...(from ? { since: new Date(`${from}T00:00:00`).toISOString() } : {}),
          ...(to ? { until: new Date(`${to}T23:59:59.999`).toISOString() } : {}),
        },
        signal,
      }),
    getNextPageParam: (page) => page.next ?? undefined,
  });
  const entries = journal.data?.pages.flatMap((p) => p.entries) ?? [];
  const login = (id: string) => users?.find((u) => u.id === id)?.login ?? id;
  const who = (e: JournalEntry) => {
    if (e.actor_kind === 'system') return t.system;
    if (e.actor_kind === 'operator') return t.operator;
    if (e.actor_kind === 'api_key') return t.token(e.actor_id ?? '');
    return login(e.actor_id ?? '');
  };
  return (
    <div className={s.journal}>
      <div className={s.filters}>
        <span className={s.filter}>
          {t.who}
          <Select
            aria-label={t.who}
            value={actor}
            options={[
              { value: '', label: t.everyone },
              ...(users ?? []).map((u) => ({ value: u.id, label: u.login })),
            ]}
            onChange={setActor}
          />
        </span>
        <span className={s.filter}>
          {t.what}
          <Select
            aria-label={t.what}
            value={kind}
            options={[
              { value: '', label: t.everything },
              ...Object.entries(kinds).map(([value, label]) => ({ value, label })),
            ]}
            onChange={setKind}
          />
        </span>
        <label>
          {t.from}
          <input
            type="date"
            className={cx(kit.input, s.date)}
            value={from}
            onChange={(e) => setFrom(e.target.value)}
          />
        </label>
        <label>
          {t.to}
          <input
            type="date"
            className={cx(kit.input, s.date)}
            value={to}
            onChange={(e) => setTo(e.target.value)}
          />
        </label>
      </div>
      {journal.isPending ? (
        <Loading />
      ) : journal.isError && !journal.data ? (
        <LoadError message={t.journalError} onRetry={() => void journal.refetch()} />
      ) : entries.length === 0 ? (
        <Empty>{t.noEntries}</Empty>
      ) : (
        <div className={s.card}>
          <table className={s.table}>
            <thead>
              <tr>
                <th scope="col">{t.date}</th>
                <th scope="col">{t.who}</th>
                <th scope="col">{t.what}</th>
                <th scope="col">{t.detail}</th>
              </tr>
            </thead>
            <tbody>
              {entries.map((e) => (
                <tr key={e.seq}>
                  <td className={s.when}>
                    <When iso={e.at} />
                    {e.raw_ts && (
                      <span className={s.raw}>
                        <When iso={e.raw_ts} label={t.rawTs} />
                        <InfoTip>{t.rawTsInfo}</InfoTip>
                      </span>
                    )}
                  </td>
                  <td>{who(e)}</td>
                  <td>{kinds[e.kind] ?? e.kind}</td>
                  <td className={s.detail}>{describe(e, { ...names, user: login })}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {journal.isFetchNextPageError && (
        <LoadError message={t.journalError} onRetry={() => void journal.fetchNextPage()} />
      )}
      {journal.hasNextPage && !journal.isFetchNextPageError && (
        <div>
          <TextButton isDisabled={journal.isFetchingNextPage} onPress={() => void journal.fetchNextPage()}>
            {t.more}
          </TextButton>
        </div>
      )}
    </div>
  );
}
