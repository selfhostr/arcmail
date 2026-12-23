// Clients : la liste à gauche, le client ouvert à droite. L'adresse porte le client (`/clients/<id>`), puis ce
// qui est ouvert chez lui : une archive (`?archive=`), son journal et son intégrité (`?view=`).
import { useMe } from '@arcmail/api';
import {
  EmptyState,
  formatDate,
  formatSize,
  IconBuilding,
  IconPlus,
  InfoTip,
  KitIconButton,
  kit,
  LoadError,
  PrimaryButton,
  SkeletonRows,
  type Tone,
} from '@arcmail/ui';
import { useTitle } from '@arcmail/ui/app';
import { useQuery } from '@tanstack/react-query';
import { Link, Navigate, useNavigate, useParams } from '@tanstack/react-router';
import { useState } from 'react';
import { type Client, type Item, useAttention } from '../../attention.ts';
import { t as shell } from '../../shell/strings.ts';
import { abandonedQuery, notify } from '../tenants/api.ts';
import { CreateDialog } from '../tenants/dialogs.tsx';
import { ClientPane } from './ClientPane.tsx';
import css from './Clients.module.css';
import { t } from './strings.ts';

const LAST = 'arcmail.admin.tenant';

export function ClientsScreen() {
  useTitle(t.title, shell.brand);
  const me = useMe().data;
  const { tenant } = useParams({ strict: false }) as { tenant?: string };
  const attention = useAttention();
  const { clients } = attention;
  const navigate = useNavigate();
  const [creating, setCreating] = useState(false);
  const open = clients.find((c) => c.tenant.id === tenant);
  const query = useQuery({ ...abandonedQuery, enabled: me?.instance_admin ?? false });
  if (!me) return null;

  // Sans client dans l'adresse : le dernier ouvert, sinon le premier.
  if (!tenant && clients.length > 0) {
    const last = localStorage.getItem(LAST);
    const found = clients.find((c) => c.tenant.id === last) ?? (clients[0] as Client);
    return <Navigate to={`/clients/${found.tenant.id}` as never} replace />;
  }
  if (open) localStorage.setItem(LAST, open.tenant.id);
  const loaded = attention.query.isSuccess;
  // Un seul client, et personne pour en créer : la liste n'apporte rien.
  const alone = !me.instance_admin && clients.length === 1;

  return (
    <div className={css.screen}>
      {!alone && (
        <ClientList
          clients={clients}
          items={attention.items}
          selected={tenant}
          loading={attention.query.isPending}
          onCreate={me.instance_admin ? () => setCreating(true) : undefined}
          abandoned={query}
        />
      )}
      <div className={css.pane}>
        {attention.query.isError ? (
          <LoadError message={t.loadError} onRetry={() => void attention.query.refetch()} />
        ) : open ? (
          <ClientPane
            key={open.tenant.id}
            client={open}
            failed={attention.failed}
            onRetry={attention.retry}
          />
        ) : !loaded ? (
          <SkeletonRows count={5} />
        ) : (
          <div className={css.centre}>
            <EmptyState
              level={1}
              icon={<IconBuilding />}
              title={tenant ? t.notFound : t.noClient}
              action={
                !tenant && me.instance_admin ? (
                  <PrimaryButton onPress={() => setCreating(true)}>{t.first}</PrimaryButton>
                ) : undefined
              }
            />
          </div>
        )}
      </div>
      {creating && (
        <CreateDialog
          onClose={() => setCreating(false)}
          onDone={(message, id) => {
            setCreating(false);
            notify(message);
            if (id) void navigate({ to: `/clients/${id}` } as never);
          }}
        />
      )}
    </div>
  );
}

const dot = (tenant: Client, items: readonly Item[]): Tone => {
  const mine = items.filter((i) => i.tenant === tenant.tenant.id);
  if (mine.some((i) => i.tone === 'bad')) return 'bad';
  if (mine.some((i) => i.tone === 'warn')) return 'warn';
  if (tenant.sync?.some((a) => a.sync.state === 'running' || a.sync.state === 'queued')) return 'busy';
  return tenant.rights.read && tenant.sync ? 'ok' : 'muted';
};

function ClientList({
  clients,
  items,
  selected,
  loading,
  onCreate,
  abandoned,
}: {
  clients: readonly Client[];
  items: readonly Item[];
  selected: string | undefined;
  loading: boolean;
  onCreate: (() => void) | undefined;
  abandoned: {
    data?: { tenant: string; name: string; abandoned_at: string; by: string; reason: string }[] | undefined;
    isError: boolean;
    refetch: () => unknown;
  };
}) {
  const [search, setSearch] = useState('');
  const fold = (s: string) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();
  const found = clients.filter((c) => fold(c.tenant.name).includes(fold(search.trim())));
  return (
    <aside className={css.list} aria-label={t.list}>
      <div className={css.listHead}>
        <input
          type="search"
          className={kit.input}
          aria-label={t.search}
          placeholder={t.search}
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        {onCreate && <KitIconButton aria-label={t.add} icon={<IconPlus />} onPress={onCreate} />}
      </div>
      <div className={css.listScroll}>
        {loading && <SkeletonRows count={3} />}
        <ul>
          {found.map((c) => {
            const tone = dot(c, items);
            const boxes = c.tenant.accounts == null ? null : t.boxes(c.tenant.accounts);
            const size = c.stats ? formatSize(c.stats.original_bytes) : c.statsFailed ? t.statsError : null;
            return (
              <li key={c.tenant.id}>
                <Link
                  to={`/clients/${c.tenant.id}` as never}
                  className={css.client}
                  aria-current={selected === c.tenant.id ? 'page' : undefined}
                >
                  <span className={css.clientText}>
                    <span className={css.name}>{c.tenant.name}</span>
                    <span className={css.sub}>{[boxes, size].filter(Boolean).join(', ')}</span>
                  </span>
                  <span className={css.dot} data-tone={tone} title={t.state[tone]}>
                    <span className="sr-only">{t.state[tone]}</span>
                  </span>
                </Link>
              </li>
            );
          })}
        </ul>
        {!loading && search.trim() !== '' && found.length === 0 && <p className={css.quiet}>{t.none}</p>}
        {abandoned.isError && (
          <LoadError message={t.abandonedError} onRetry={() => void abandoned.refetch()} />
        )}
        {!!abandoned.data?.length && (
          <details className={css.abandoned}>
            <summary>{t.abandoned(abandoned.data.length)}</summary>
            <ul>
              {abandoned.data.map((a) => (
                <li key={a.tenant}>
                  <span className={css.clientText}>
                    <span>{a.name}</span>
                    <span className={css.sub}>{t.abandonedHint(formatDate(a.abandoned_at), a.by)}</span>
                  </span>
                  <InfoTip label={t.reason(a.name)}>{a.reason}</InfoTip>
                </li>
              ))}
            </ul>
          </details>
        )}
      </div>
    </aside>
  );
}
