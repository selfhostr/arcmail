import { type Account, type Archive, api, errorMessage, type Schemas } from '@arcmail/api';
import {
  ago,
  EmptyState,
  formatDate,
  formatNumber,
  formatSize,
  Group,
  IconMail,
  List,
  LoadError,
  MenuButton,
  Page,
  Row,
  RowMenu,
  SkeletonRows,
  Status,
  TextButton,
} from '@arcmail/ui';
import { useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { Link } from 'react-aria-components';
import s from './Accounts.module.css';
import { ArchiveDialog } from './ArchiveDialog.tsx';
import { useArchiveActions } from './actions.ts';
import { DeleteDialog } from './DeleteDialog.tsx';
import {
  archiveState,
  importOnly,
  keys,
  lastSync,
  progressPercent,
  useAccounts,
  useArchiveStats,
  useArchives,
  useFailures,
  useJobs,
  useSyncStatuses,
  useTenantAlerts,
} from './data.ts';
import { ImportDialog } from './ImportDialog.tsx';
import { SyncButton } from './SyncButton.tsx';
import { t } from './strings.ts';

const RUNS = 20;
/** Ce qu'on montre avant « Afficher tout ». */
const LAST = 5;

const when = (iso: string) =>
  formatDate(iso, { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });

export function ArchiveDetail({
  tenant,
  name,
  id,
  manage,
  remove,
  backHref,
  onBack,
}: {
  tenant: string;
  /** Le client, nommé par le retour. */
  name: string;
  id: number;
  manage: boolean;
  /** Supprimer l'archive : aussi l'administrateur de l'instance. */
  remove: boolean;
  backHref: string;
  onBack: () => void;
}) {
  const accounts = useAccounts(tenant);
  const archives = useArchives(tenant);
  const archive = archives.data?.find((a) => a.id === id);
  const account = accounts.data?.find((a) => a.id === archive?.account);
  const back = (
    <Link href={backHref} className={s.back}>
      ‹ {t.back(name)}
    </Link>
  );
  if (accounts.isError || archives.isError) {
    return (
      <Page title={t.title} lead={back}>
        <LoadError
          message={t.loadError}
          onRetry={() => void Promise.all([accounts.refetch(), archives.refetch()])}
        />
      </Page>
    );
  }
  if (!archive || !account) {
    return (
      <Page title={t.title} lead={back}>
        {accounts.isPending || archives.isPending ? (
          <SkeletonRows />
        ) : (
          <EmptyState icon={<IconMail />} title={t.notFound} />
        )}
      </Page>
    );
  }
  return (
    <Detail
      tenant={tenant}
      archive={archive}
      account={account}
      manage={manage}
      remove={remove}
      back={back}
      onBack={onBack}
    />
  );
}

function Detail({
  tenant,
  archive,
  account,
  manage,
  remove,
  back,
  onBack,
}: {
  tenant: string;
  archive: Archive;
  account: Account;
  manage: boolean;
  remove: boolean;
  back: React.ReactNode;
  onBack: () => void;
}) {
  const sync = useSyncStatuses(tenant, [archive])[0];
  const stats = useArchiveStats(tenant, [archive])[0];
  const actions = useArchiveActions(tenant);
  const [open, setOpen] = useState<'settings' | 'import' | 'delete' | null>(null);
  const state = archiveState(archive, sync?.data);
  const progress = sync?.data?.state === 'running' ? sync.data.progress : null;
  const last = lastSync(sync?.data);
  const imported = importOnly(archive);

  return (
    <Page
      title={archive.name}
      sub={imported ? `${account.address} · ${t.importOnly}` : account.address}
      lead={back}
      actions={
        <>
          {manage && archive.syncs && <SyncButton archive={archive} sync={sync?.data} actions={actions} />}
          {manage && <TextButton onPress={() => setOpen('import')}>{t.actions.import}</TextButton>}
          <MenuButton label={t.actions.export} actions={actions.exports(archive)} />
          {(manage || remove) && (
            <RowMenu
              label={t.more(archive.name)}
              actions={[
                ...(manage
                  ? [{ id: 'settings', label: t.actions.settings, onAction: () => setOpen('settings') }]
                  : []),
                ...(manage && !imported
                  ? [
                      {
                        id: 'pause',
                        label: archive.state === 'paused' ? t.actions.resume : t.actions.pause,
                        onAction: () => actions.pause(archive),
                      },
                    ]
                  : []),
                ...(remove
                  ? [
                      {
                        id: 'remove',
                        label: t.actions.remove,
                        danger: true,
                        onAction: () => setOpen('delete'),
                      },
                    ]
                  : []),
              ]}
            />
          )}
        </>
      }
    >
      <div className={s.columns}>
        <div className={s.groups}>
          <Mismatches tenant={tenant} archive={archive} manage={manage} />
          {!imported && (
            <Group title={t.detail.sync}>
              <Row label={t.detail.stateLabel} hint={state.detail}>
                <Status tone={state.tone} text>
                  {state.label}
                </Status>
              </Row>
              {progress && sync?.data && (
                <Row
                  label={t.detail.progress}
                  hint={[
                    progress.current[0]?.join('/'),
                    t.detail.counted(
                      progress.counters.stored,
                      progress.counters.present,
                      progress.counters.failed,
                    ),
                  ]
                    .filter(Boolean)
                    .join(' : ')}
                >
                  <span
                    role="progressbar"
                    aria-label={t.detail.progress}
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-valuenow={progressPercent(sync.data)}
                    className={s.bar}
                  >
                    <span style={{ width: `${progressPercent(sync.data)}%` }} />
                  </span>
                  <span className={s.value}>
                    {t.detail.folders(progress.folders_done, progress.folders_total)}
                  </span>
                </Row>
              )}
              <Row label={t.detail.lastSync}>
                <span className={s.value}>{last ? `${ago(last)} (${when(last)})` : t.detail.never}</span>
              </Row>
            </Group>
          )}
          <Failures tenant={tenant} archive={archive} manage={manage} />
          {account.imap && <Runs tenant={tenant} archive={archive} />}
        </div>
        <div className={s.groups}>
          <Group title={t.detail.content}>
            <Row label={t.detail.messages}>
              <span className={s.value}>{stats?.data ? formatNumber(stats.data.messages) : '…'}</span>
            </Row>
            <Row
              label={t.detail.size}
              hint={stats?.data && t.detail.stored(formatSize(stats.data.stored_bytes))}
            >
              <span className={s.value}>{stats?.data ? formatSize(stats.data.original_bytes) : '…'}</span>
            </Row>
            <Row label={t.detail.included}>
              <span className={s.value}>{archive.include_folders.join(', ') || t.detail.all}</span>
            </Row>
            <Row label={t.detail.excluded}>
              <span className={s.value}>{archive.exclude_folders.join(', ') || t.detail.nothing}</span>
            </Row>
          </Group>
          <Jobs tenant={tenant} archive={archive} />
        </div>
      </div>
      {open === 'settings' && (
        <ArchiveDialog tenant={tenant} account={account} archive={archive} onClose={() => setOpen(null)} />
      )}
      {open === 'import' && <ImportDialog tenant={tenant} archive={archive} onClose={() => setOpen(null)} />}
      {open === 'delete' && (
        <DeleteDialog
          tenant={tenant}
          target={{ kind: 'archive', id: archive.id, name: archive.name, account: account.id }}
          onClose={() => setOpen(null)}
          onDeleted={onBack}
        />
      )}
    </Page>
  );
}

/** L'écart de taille : une alerte gardée jusqu'à ce que quelqu'un dise l'avoir vue. */
function Mismatches({ tenant, archive, manage }: { tenant: string; archive: Archive; manage: boolean }) {
  const alerts = useTenantAlerts(tenant);
  const actions = useArchiveActions(tenant);
  const alert = alerts.data?.find((a) => a.kind === 'size_mismatch' && a.subject === String(archive.id));
  if (!alert) return null;
  return (
    <Group title={t.detail.mismatch} info={t.detail.mismatchInfo}>
      <Row label={t.detail.mismatchRow(alert.count)} hint={when(alert.last_at)}>
        <Status tone="warn">{t.detail.mismatch}</Status>
        {manage && (
          <TextButton
            onPress={() =>
              void actions.attempt(archive.name, () =>
                api('post', '/api/v1/tenants/{tenant}/archives/{archive}/size-mismatches/acknowledge', {
                  path: { tenant, archive: archive.id },
                  body: { seen: alert.count },
                }),
              )
            }
          >
            {t.detail.acknowledge}
          </TextButton>
        )}
      </Row>
    </Group>
  );
}

function Failures({ tenant, archive, manage }: { tenant: string; archive: Archive; manage: boolean }) {
  const failures = useFailures(tenant, [archive])[0];
  const actions = useArchiveActions(tenant);
  const folders = useQuery({
    queryKey: ['tenant', tenant, 'folders', archive.id],
    queryFn: ({ signal }) =>
      api('get', '/api/v1/tenants/{tenant}/archives/{archive}/folders', {
        path: { tenant, archive: archive.id },
        signal,
      }),
    enabled: (failures?.data?.length ?? 0) > 0,
  });
  const [retried, setRetried] = useState<number[]>([]);
  const folder = (id: number | null | undefined) =>
    id == null ? undefined : folders.data?.find((f) => f.id === id)?.path.join('/');
  const shown = (path: string | undefined) => (path === 'INBOX' ? t.detail.inbox : path);
  return (
    <Group title={t.detail.failures}>
      {failures?.isError ? (
        <LoadError message={errorMessage(failures.error)} onRetry={() => void failures.refetch()} />
      ) : !failures?.data ? (
        <SkeletonRows count={1} />
      ) : failures.data.length === 0 ? (
        <Row label={t.detail.noFailures} />
      ) : (
        <List label={t.detail.failures}>
          {failures.data.map((f) => (
            <li key={f.id}>
              <Row
                label={f.reason}
                info={[folder(f.folder), f.origin].filter(Boolean).join(', ')}
                hint={[
                  f.folder == null ? t.detail.unreadableFile : shown(folder(f.folder)),
                  t.detail.attempts(f.attempts),
                  ago(f.last_at),
                  f.permanent && t.detail.permanent,
                ]
                  .filter(Boolean)
                  .join(', ')}
              >
                {retried.includes(f.id) ? (
                  <Status tone="busy" live>
                    {t.detail.retried}
                  </Status>
                ) : (
                  manage && (
                    <TextButton
                      aria-label={t.detail.retryOf(f.origin)}
                      onPress={() =>
                        void actions.attempt(archive.name, async () => {
                          await api(
                            'post',
                            '/api/v1/tenants/{tenant}/archives/{archive}/failures/{failure}/retry',
                            {
                              path: { tenant, archive: archive.id, failure: f.id },
                            },
                          );
                          setRetried((r) => [...r, f.id]);
                        })
                      }
                    >
                      {t.detail.retry}
                    </TextButton>
                  )
                )}
              </Row>
            </li>
          ))}
        </List>
      )}
    </Group>
  );
}

function runLine(run: Schemas['SyncRun']) {
  const c = run.counters;
  return t.detail.counted(c.stored, c.present, c.failed);
}

function Runs({ tenant, archive }: { tenant: string; archive: Archive }) {
  const runs = useInfiniteQuery({
    queryKey: keys.runs(tenant, archive.id),
    queryFn: ({ pageParam, signal }) =>
      api('get', '/api/v1/tenants/{tenant}/archives/{archive}/sync/runs', {
        path: { tenant, archive: archive.id },
        query: { limit: RUNS, ...(pageParam ? { before: pageParam } : {}) },
        signal,
      }),
    initialPageParam: 0,
    getNextPageParam: (page) => (page.length < RUNS ? undefined : page.at(-1)?.id),
  });
  const list = runs.data?.pages.flat() ?? [];
  const [all, setAll] = useState(false);
  const visible = all ? list : list.slice(0, LAST);
  return (
    <Group title={t.detail.runs}>
      {runs.isError ? (
        <LoadError message={errorMessage(runs.error)} onRetry={() => void runs.refetch()} />
      ) : runs.isPending ? (
        <SkeletonRows count={2} />
      ) : list.length === 0 ? (
        <Row label={t.detail.noRuns} />
      ) : (
        <>
          <List label={t.detail.runs}>
            {visible.map((run) => (
              <li key={run.id}>
                <Row
                  label={when(run.started_at)}
                  hint={
                    run.failure
                      ? `${t.failure[run.failure.kind] ?? t.failure.other} ${runLine(run)}`
                      : runLine(run)
                  }
                >
                  <Status
                    tone={
                      !run.finished_at
                        ? 'busy'
                        : run.failure
                          ? run.failure.kind === 'partial'
                            ? 'warn'
                            : 'bad'
                          : 'ok'
                    }
                  >
                    {!run.finished_at ? t.state.running : run.failure ? t.state.failed : t.state.ok}
                  </Status>
                </Row>
              </li>
            ))}
          </List>
          {!all && list.length > LAST && (
            <TextButton onPress={() => setAll(true)}>{t.detail.allRuns}</TextButton>
          )}
          {all && runs.hasNextPage && (
            <TextButton onPress={() => void runs.fetchNextPage()} isDisabled={runs.isFetchingNextPage}>
              {t.detail.moreRuns}
            </TextButton>
          )}
        </>
      )}
    </Group>
  );
}

function Jobs({ tenant, archive }: { tenant: string; archive: Archive }) {
  const jobs = useJobs(tenant);
  const mine = (jobs.data ?? []).filter((j) => j.archive === archive.id && j.kind !== 'purge').slice(0, 10);
  if (mine.length === 0) return null;
  return (
    <Group title={t.detail.jobs}>
      <List label={t.detail.jobs}>
        {mine.map((j) => (
          <li key={j.id}>
            <Row
              label={t.detail.job[j.kind] ?? j.kind}
              hint={[
                when(j.created_at),
                j.progress && t.detail.imported(j.progress.stored, j.progress.failures),
                j.error,
              ]
                .filter(Boolean)
                .join(', ')}
            >
              <Status tone={j.state === 'done' ? 'ok' : j.state === 'failed' ? 'bad' : 'busy'}>
                {t.detail.jobState[j.state] ?? j.state}
              </Status>
            </Row>
          </li>
        ))}
      </List>
    </Group>
  );
}
