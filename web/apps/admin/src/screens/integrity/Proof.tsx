// La preuve : vérifications à lancer, entretien, sceaux, rapports passés, fichiers abîmés.
import { api, errorMessage, type JournalEntry, type Schemas, url } from '@arcmail/api';
import {
  ConfirmDialog,
  Empty,
  Field,
  formatNumber,
  Group,
  kit,
  List,
  Loading,
  Note,
  Row,
  RowMenu,
  Status,
  TextButton,
} from '@arcmail/ui';
import { useQueries, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import { calendarDay, dateTime, day, duration, useNow } from '../../format.ts';
import type { rightsOn } from '../../shell/access.ts';
import { active, taskState, useTasks } from '../../tasks.ts';
import { Column, Columns, ErrorLine, Query, Working } from './parts.tsx';
import { journalAll, useAlerts, useNames } from './queries.ts';
import { t } from './strings.ts';
import { Tasks } from './Tasks.tsx';

const daysAgo = (n: number) => new Date(Date.now() - n * 86_400_000).toISOString().slice(0, 10);

type Rights = ReturnType<typeof rightsOn>;

export function Proof({ tenant, name, rights }: { tenant: string; name: string; rights: Rights }) {
  return (
    <Columns>
      <Column>
        {(rights.read || rights.check) && <Checks tenant={tenant} rights={rights} />}
        {rights.check && <Tasks tenant={tenant} />}
        {rights.read && <Seals tenant={tenant} />}
      </Column>
      <Column>
        <Damaged tenant={tenant} name={name} rights={rights} />
        {rights.read && <Reports tenant={tenant} />}
      </Column>
    </Columns>
  );
}

/** Une vérification que le serveur ne rend qu'une fois finie. */
function useCheck<T>(run: () => Promise<T>) {
  const [state, setState] = useState<{ since: number | null; result?: T; failure?: string }>({ since: null });
  const now = useNow(state.since !== null);
  const start = async () => {
    setState({ since: Date.now() });
    try {
      setState({ since: null, result: await run() });
    } catch (e) {
      setState({ since: null, failure: errorMessage(e) });
    }
  };
  const elapsed = state.since === null ? null : duration((now - state.since) / 1000);
  return { ...state, elapsed, start };
}

function CheckRow({
  label,
  hint,
  busy,
  onRun,
  children,
}: {
  label: string;
  hint?: React.ReactNode;
  busy: boolean;
  onRun?: (() => void) | undefined;
  children?: React.ReactNode;
}) {
  return (
    <Row label={label} hint={hint}>
      {children}
      {onRun && (
        <TextButton aria-label={t.runLabel(label)} onPress={onRun} isDisabled={busy}>
          {t.run}
        </TextButton>
      )}
    </Row>
  );
}

function Checks({ tenant, rights }: { tenant: string; rights: Rights }) {
  const client = useQueryClient();
  const journal = useCheck(() =>
    api('post', '/api/v1/tenants/{tenant}/verify/journal', { path: { tenant } }),
  );
  const database = useCheck(() =>
    api('post', '/api/v1/tenants/{tenant}/verify/database', { path: { tenant } }),
  );
  const tasks = useTasks(tenant, rights.check);
  const scrub = tasks.data?.find((x) => x.task === 'scrub');
  const now = useNow(!!scrub?.running_since);
  const [failure, setFailure] = useState<string | null>(null);

  // Le contrôle fini, son rapport est au journal.
  const busy = active(scrub);
  const wasBusy = useRef(false);
  useEffect(() => {
    if (wasBusy.current && !busy) void client.invalidateQueries({ queryKey: ['admin', tenant] });
    wasBusy.current = busy;
  }, [busy, client, tenant]);

  const runScrub = async () => {
    setFailure(null);
    try {
      await api('post', '/api/v1/tenants/{tenant}/maintenance/{task}', { path: { tenant, task: 'scrub' } });
      await client.invalidateQueries({ queryKey: ['admin', tenant, 'maintenance'] });
    } catch (e) {
      setFailure(errorMessage(e));
    }
  };

  const j = journal.result;
  const d = database.result;
  return (
    <Group title={t.checks}>
      {rights.read && (
        <CheckRow
          label={t.checkJournal}
          busy={journal.elapsed !== null}
          onRun={() => void journal.start()}
          hint={journal.elapsed !== null && <Working label={t.runningFor(journal.elapsed)} />}
        >
          {j && (
            <Status tone={j.clean ? 'ok' : 'bad'} live>
              {j.clean
                ? t.journalClean(formatNumber(j.entries), formatNumber(j.seals))
                : t.journalBad(j.anomalies.length)}
            </Status>
          )}
        </CheckRow>
      )}
      {journal.failure && <ErrorLine>{journal.failure}</ErrorLine>}
      {j?.anomalies.map((a) => (
        <ErrorLine key={`${a.kind}-${a.file}-${a.line}-${a.seq}`}>
          {[a.kind, a.file, a.seq != null ? `n° ${a.seq}` : null].filter(Boolean).join(' · ')}
        </ErrorLine>
      ))}
      {j?.replaced.map((r) => (
        <Note key={r.seq}>{t.replaced(r.seq, r.reason)}</Note>
      ))}
      {rights.check && (
        <CheckRow
          label={t.checkDatabase}
          busy={database.elapsed !== null}
          onRun={() => void database.start()}
          hint={database.elapsed !== null && <Working label={t.runningFor(database.elapsed)} />}
        >
          {d && (
            <Status tone={d.clean ? 'ok' : 'bad'} live>
              {d.clean ? t.databaseClean : t.databaseBad(d.problems.length)}
            </Status>
          )}
        </CheckRow>
      )}
      {database.failure && <ErrorLine>{database.failure}</ErrorLine>}
      {d?.problems.map((p) => (
        <ErrorLine key={p}>{p}</ErrorLine>
      ))}
      {rights.check && (
        <CheckRow
          label={t.checkFiles}
          busy={busy || !tasks.data}
          onRun={() => void runScrub()}
          hint={
            scrub?.running_since ? (
              <Working label={t.runningFor(duration((now - Date.parse(scrub.running_since)) / 1000))} />
            ) : scrub?.requested ? (
              <Working label={t.queued} />
            ) : scrub?.last_finished_at ? (
              [t.lastCheck(dateTime(scrub.last_finished_at)), scrub.detail].filter(Boolean).join(' · ')
            ) : scrub ? (
              t.neverChecked
            ) : null
          }
        >
          {scrub && !busy && <Status tone={taskState(scrub).tone}>{taskState(scrub).label}</Status>}
        </CheckRow>
      )}
      {failure && <ErrorLine>{failure}</ErrorLine>}
    </Group>
  );
}

const dayOf = (e: JournalEntry) => (e.data as { day?: string } | null)?.day ?? '';

function Seals({ tenant }: { tenant: string }) {
  const seals = useQuery({
    queryKey: ['admin', tenant, 'seals'],
    queryFn: () => journalAll(tenant, { kind: 'seal,anchored', since: `${daysAgo(60)}T00:00:00Z` }),
  });
  const alerts = useAlerts(tenant);
  const pending = alerts.data?.find((a) => a.kind === 'anchor_pending');
  return (
    <Group title={t.seals} info={t.sealsInfo}>
      <Query query={seals} error={t.journalError}>
        {(entries) => {
          const last = entries.filter((e) => e.kind === 'seal').at(-1);
          if (!last) return <Empty>{t.noSeal}</Empty>;
          const stamped = entries.some((e) => e.kind === 'anchored' && dayOf(e) === dayOf(last));
          return (
            <Row label={t.lastSeal} hint={t.sealed(calendarDay(dayOf(last)))}>
              {stamped ? (
                <Status tone="ok">{t.stamped}</Status>
              ) : (
                <Status tone={pending ? 'warn' : 'muted'}>{pending ? t.stampPending : t.notStamped}</Status>
              )}
            </Row>
          );
        }}
      </Query>
      {pending && <Note>{pending.message}</Note>}
    </Group>
  );
}

function Reports({ tenant }: { tenant: string }) {
  const reports = useQuery({
    queryKey: ['admin', tenant, 'reports'],
    queryFn: () => journalAll(tenant, { kind: 'scrub', since: `${daysAgo(365)}T00:00:00Z` }),
  });
  return (
    <Group title={t.reports}>
      <Query query={reports} error={t.journalError}>
        {(entries) =>
          entries.length === 0 ? (
            <Empty>{t.noReports}</Empty>
          ) : (
            <List label={t.reports}>
              {[...entries].reverse().map((e) => {
                const data = (e.data ?? {}) as { report?: string; errors?: number };
                const when = dateTime(e.at);
                return (
                  <li key={e.seq}>
                    <Row label={when}>
                      <Status tone={data.errors ? 'bad' : 'ok'}>
                        {data.errors ? t.reportErrors(data.errors) : t.reportOk}
                      </Status>
                      {data.report && (
                        <a
                          className={kit.textBtn}
                          href={url('/api/v1/tenants/{tenant}/scrub-reports/{name}', {
                            tenant,
                            name: data.report,
                          })}
                          download={data.report}
                          aria-label={t.downloadLabel(when)}
                        >
                          {t.download}
                        </a>
                      )}
                    </Row>
                  </li>
                );
              })}
            </List>
          )
        }
      </Query>
    </Group>
  );
}

const PACK_KINDS = ['pack_missing', 'pack_damaged'];
const OTHER_KINDS = [
  'message_damaged',
  'journal_blocked',
  'journal_damaged',
  'database_damaged',
  'pack_unknown',
];

function Damaged({ tenant, name, rights }: { tenant: string; name: string; rights: Rights }) {
  const client = useQueryClient();
  const names = useNames(tenant);
  const alerts = useAlerts(tenant);
  const accepted = useQuery({
    queryKey: ['admin', tenant, 'accepted-losses'],
    queryFn: ({ signal }) =>
      api('get', '/api/v1/tenants/{tenant}/accepted-losses', { path: { tenant }, signal }),
    enabled: rights.instance,
  });
  const packs = (alerts.data ?? []).filter((a) => PACK_KINDS.includes(a.kind));
  const others = (alerts.data ?? []).filter((a) => OTHER_KINDS.includes(a.kind));
  // Relire un fichier coûte : une fois, et seulement pour qui peut l'accepter.
  const losses = useQueries({
    queries: packs.map((a) => ({
      queryKey: ['admin', tenant, 'loss', a.subject],
      queryFn: () =>
        api('get', '/api/v1/tenants/{tenant}/packs/{pack}/loss', { path: { tenant, pack: a.subject } }),
      enabled: rights.instance && a.subject !== 'autres',
      retry: false,
      staleTime: 300_000,
    })),
  });
  const [asked, setAsked] = useState<Schemas['PackLoss'] | null>(null);
  const [typed, setTyped] = useState('');
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const close = () => {
    setAsked(null);
    setTyped('');
    setFailure(null);
  };
  const accept = async () => {
    if (!asked) return;
    setPending(true);
    setFailure(null);
    try {
      await api('post', '/api/v1/tenants/{tenant}/packs/{pack}/loss/accept', {
        path: { tenant, pack: asked.pack },
        body: { confirmation: asked.confirmation },
      });
      close();
      await client.invalidateQueries({ queryKey: ['admin', tenant] });
    } catch (e) {
      setFailure(errorMessage(e));
    } finally {
      setPending(false);
    }
  };
  const gone = new Set(accepted.data?.map((l) => l.pack));
  const where = (archives: Schemas['ArchiveLoss'][]) =>
    archives.map((a) => t.inArchive(names.archive(a.archive), a.messages)).join(' · ');
  const empty = packs.length === 0 && others.length === 0 && !accepted.data?.length;

  return (
    <Group title={t.damaged} info={t.damagedInfo}>
      {alerts.isPending ? (
        <Loading />
      ) : alerts.isError ? (
        <ErrorLine>{t.loadError}</ErrorLine>
      ) : empty ? (
        <Empty>{t.noDamage}</Empty>
      ) : (
        <List label={t.damaged}>
          {packs.map((a, i) => {
            if (gone.has(a.subject)) return null;
            const loss = losses[i];
            const data = loss?.data;
            return (
              <li key={`${a.kind}-${a.subject}`}>
                <Row
                  label={a.subject === 'autres' ? a.message : t.pack(a.subject)}
                  hint={data ? where(data.archives) : null}
                >
                  {loss?.isError && <Status tone="muted">{errorMessage(loss.error)}</Status>}
                  <Status tone="bad">{data ? t.messages(data.messages) : a.message}</Status>
                  {data && (
                    <RowMenu
                      label={t.actions(t.pack(a.subject))}
                      actions={[
                        { id: 'accept', label: t.accept, danger: true, onAction: () => setAsked(data) },
                      ]}
                    />
                  )}
                </Row>
              </li>
            );
          })}
          {others.map((a) => (
            <li key={`${a.kind}-${a.subject}`}>
              <Row label={a.message} hint={dateTime(a.last_at)}>
                <Status tone={a.severity === 'critical' ? 'bad' : 'warn'}>{a.message}</Status>
              </Row>
            </li>
          ))}
          {accepted.data?.map((l) => (
            <li key={l.pack}>
              <Row
                label={t.pack(l.pack)}
                hint={`${t.accepted(day(l.accepted_at))} · ${t.messages(l.messages)} · ${where(l.archives)}`}
              >
                <Status tone="muted">{t.acceptedState}</Status>
              </Row>
            </li>
          ))}
        </List>
      )}
      <ConfirmDialog
        open={!!asked}
        title={t.acceptTitle}
        body={asked ? t.acceptBody(asked.messages) : ''}
        confirmLabel={t.acceptConfirm}
        pending={pending}
        canConfirm={typed === name}
        error={failure}
        onCancel={close}
        onConfirm={() => void accept()}
      >
        <Field label={t.typeName(name)} value={typed} onChange={setTyped} autoComplete="off" />
      </ConfirmDialog>
    </Group>
  );
}
