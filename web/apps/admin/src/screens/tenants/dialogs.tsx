import { ApiError, api, type Tenant, useMe } from '@arcmail/api';
import {
  Check,
  ConfirmDialog,
  ErrorText,
  Field,
  FormDialog,
  formatDate,
  InfoTip,
  Loading,
  Panel,
  Row,
} from '@arcmail/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { Blockers } from '../accounts/Blockers.tsx';
import { deletionQuery, reportQuery, useRefresh, why } from './api.ts';
import { s } from './strings.ts';
import css from './Tenants.module.css';

type Close = { onClose: () => void };
type Done = Close & { onDone: (message: string) => void };

export function CreateDialog({
  onClose,
  onDone,
}: {
  onClose: () => void;
  onDone: (message: string, id: string | undefined) => void;
}) {
  const me = useMe().data;
  const refresh = useRefresh();
  const [name, setName] = useState('');
  const [take, setTake] = useState(true);
  const create = useMutation({
    mutationFn: async () => {
      const made = await api('post', '/api/v1/tenants', { body: { name: name.trim() } });
      if (take && made && me?.id) {
        await api('put', '/api/v1/tenants/{tenant}/users/{user}/role', {
          path: { tenant: made.id, user: me.id },
          body: { role: 'admin' },
        });
      }
      return made?.id;
    },
    // Même après un échec du rôle, le client existe : la liste doit le montrer.
    onSettled: () => refresh(),
    onSuccess: (id) => onDone(s.created(name.trim()), id),
  });
  return (
    <FormDialog
      open
      title={s.createTitle}
      submitLabel={s.createSubmit}
      pending={create.isPending}
      canSubmit={name.trim() !== ''}
      error={create.error ? why(create.error) : null}
      onSubmit={() => create.mutate()}
      onClose={onClose}
    >
      <Field label={s.name} value={name} onChange={setName} autoComplete="off" autoFocus isRequired />
      <span className={css.checkLine}>
        <Check label={s.takeAdmin} checked={take} onChange={setTake} />
        <InfoTip>{s.takeAdminInfo}</InfoTip>
      </span>
    </FormDialog>
  );
}

export function RenameDialog({ tenant, onClose, onDone }: Done & { tenant: Tenant }) {
  const refresh = useRefresh();
  const [name, setName] = useState(tenant.name);
  const rename = useMutation({
    mutationFn: () =>
      api('patch', '/api/v1/tenants/{tenant}', { path: { tenant: tenant.id }, body: { name: name.trim() } }),
    onSuccess: async () => {
      await refresh();
      onDone(s.renamed(name.trim()));
    },
  });
  return (
    <FormDialog
      open
      title={s.renameTitle(tenant.name)}
      submitLabel={s.renameSubmit}
      pending={rename.isPending}
      canSubmit={name.trim() !== '' && name.trim() !== tenant.name}
      error={rename.error ? why(rename.error) : null}
      onSubmit={() => rename.mutate()}
      onClose={onClose}
    >
      <Field label={s.name} value={name} onChange={setName} autoComplete="off" autoFocus isRequired />
    </FormDialog>
  );
}

/** Ce qui bloque d'abord ; le nom à retaper ensuite, seulement si rien ne bloque. */
export function DeleteDialog({ tenant, onClose, onDone }: Done & { tenant: Tenant }) {
  const refresh = useRefresh();
  const check = useQuery(deletionQuery(tenant.id));
  const [typed, setTyped] = useState('');
  /** Combien de dernières copies la personne accepte de perdre. */
  const [lost, setLost] = useState(0);
  const remove = useMutation({
    mutationFn: () =>
      api('delete', '/api/v1/tenants/{tenant}', {
        path: { tenant: tenant.id },
        query: { confirm: tenant.name, only_copies: lost },
      }),
    onSuccess: async () => {
      await refresh(tenant.id);
      onDone(s.removed(tenant.name));
    },
  });
  const found = check.data;
  const blocked = !!found && !found.allowed;
  const ready = !!found && found.allowed;
  const copies = found?.only_copies ?? 0;
  return (
    <ConfirmDialog
      open
      title={s.deleteTitle(tenant.name)}
      body={s.deleteBody}
      confirmLabel={s.delete}
      pending={remove.isPending}
      canConfirm={ready && typed === tenant.name && lost === copies}
      error={remove.error ? why(remove.error) : null}
      onCancel={onClose}
      onConfirm={() => remove.mutate()}
    >
      {check.isPending && <p className={css.text}>{s.checking}</p>}
      {check.isError && <ErrorText>{s.checkError}</ErrorText>}
      {blocked && (found.rules_unconfirmed || found.clock_unconfirmed) && (
        <div className={css.blocked} role="alert">
          <p>{s.blocked}</p>
          <ul>
            {found.rules_unconfirmed && <li>{s.blockedRules}</li>}
            {found.clock_unconfirmed && <li>{s.blockedClock}</li>}
          </ul>
        </div>
      )}
      {blocked && (
        <Blockers
          tenant={tenant.id}
          scope={{ kind: 'tenant' }}
          held={found.held}
          // Une heure à confirmer retient sans que la conservation y soit pour quelque chose.
          blocked={found.clock_unconfirmed ? 0 : found.blocked}
          total={found.total}
          until={found.first_possible}
          onLifted={() => check.refetch()}
        />
      )}
      {ready && (
        <Field label={s.typeName(tenant.name)} value={typed} onChange={setTyped} autoComplete="off" />
      )}
      {ready && copies > 0 && (
        <Check
          label={s.onlyCopies(copies)}
          checked={lost === copies}
          onChange={(accepted) => setLost(accepted ? copies : 0)}
        />
      )}
    </ConfirmDialog>
  );
}

export function RestoreDialog({
  tenant,
  onClose,
  onRestored,
}: Close & { tenant: Tenant; onRestored: () => void }) {
  const refresh = useRefresh();
  const [accepted, setAccepted] = useState(false);
  const [older, setOlder] = useState<string | null>(null);
  const [snapshot, setSnapshot] = useState<string | null>(null);
  const restore = useMutation({
    mutationFn: () =>
      api('post', '/api/v1/tenants/{tenant}/restore', {
        path: { tenant: tenant.id },
        body: { accept_damage: accepted, snapshot },
      }),
    // La dernière ne se lit pas : une autre, plus ancienne, ne se prend que si on la choisit.
    onError: (e) => {
      if (e instanceof ApiError && e.code === 'backup_unusable')
        setOlder((e.details.other as string) ?? null);
    },
    onSuccess: async () => {
      await refresh();
      onRestored();
    },
  });
  // Proposé seulement après un refus : une sauvegarde saine n'a rien à accepter.
  const refused = restore.error instanceof ApiError && restore.error.code === 'backup_failed';
  return (
    <FormDialog
      open
      title={s.restoreTitle(tenant.name)}
      intro={s.restoreIntro}
      submitLabel={s.restoreSubmit}
      pending={restore.isPending}
      error={restore.error ? why(restore.error) : null}
      onSubmit={() => restore.mutate()}
      onClose={onClose}
    >
      {older && (
        <Check
          label={s.restoreOlder(older)}
          checked={snapshot !== null}
          onChange={(on) => setSnapshot(on ? older : null)}
        />
      )}
      {(refused || accepted) && <Check label={s.restoreDamaged} checked={accepted} onChange={setAccepted} />}
    </FormDialog>
  );
}

const stamp: Intl.DateTimeFormatOptions = { dateStyle: 'long', timeStyle: 'short' };

export function ReportPanel({ tenant, onClose }: Close & { tenant: Tenant }) {
  const report = useQuery(reportQuery(tenant.id));
  const r = report.data;
  return (
    <Panel open title={s.reportTitle(tenant.name)} onClose={onClose}>
      {report.isError ? (
        <ErrorText>{why(report.error)}</ErrorText>
      ) : !r ? (
        <Loading />
      ) : (
        <>
          <Row label={s.reportSnapshot}>{formatDate(r.created_at, stamp)}</Row>
          <Row label={s.reportRestored}>{formatDate(r.restored_at, stamp)}</Row>
          {r.verdict && (
            <Row label={s.reportVerdict}>
              {r.verdict.outcome === 'faithful' ? s.reportWhole : s.reportIncomplete}
            </Row>
          )}
          <Row label={s.reportContent}>
            {s.messages(r.messages)}
            {r.damaged_message_count > 0 && `, ${s.reportDamaged(r.damaged_message_count)}`}
          </Row>
          {r.verdict && r.verdict.reasons.length > 0 && (
            <Lines title={s.reportLacks} lines={r.verdict.reasons} />
          )}
          {r.warnings.length > 0 && <Lines title={s.reportWarnings} lines={r.warnings} />}
          {r.problems.length > 0 && <Lines title={s.reportProblems} lines={r.problems} />}
          {r.set_aside && <Lines title={s.reportAside} lines={[r.set_aside]} />}
        </>
      )}
    </Panel>
  );
}

function Lines({ title, lines }: { title: string; lines: string[] }) {
  return (
    <div className={css.lines}>
      <h3>{title}</h3>
      <ul>
        {lines.map((line) => (
          <li key={line}>{line}</li>
        ))}
      </ul>
    </div>
  );
}

/** Pourquoi les suppressions attendent, puis le nom retapé. */
export function RulesDialog({ tenant, onClose, onDone }: Done & { tenant: Tenant }) {
  const refresh = useRefresh();
  const [typed, setTyped] = useState('');
  const rules = useQuery({
    queryKey: ['tenants', tenant.id, 'rules'],
    queryFn: ({ signal }) =>
      api('get', '/api/v1/tenants/{tenant}/rules', { path: { tenant: tenant.id }, signal }),
    staleTime: 0,
    gcTime: 0,
  });
  const confirm = useMutation({
    mutationFn: (confirmation: string) =>
      api('post', '/api/v1/tenants/{tenant}/rules/confirm', {
        path: { tenant: tenant.id },
        body: { confirm: tenant.name, confirmation },
      }),
    onSuccess: async () => {
      await refresh();
      onDone(s.rulesDone(tenant.name));
    },
    onError: () => void rules.refetch(),
  });
  const print = rules.data?.confirmation;
  return (
    <FormDialog
      open
      title={s.rulesTitle(tenant.name)}
      intro={s.rulesBody}
      submitLabel={s.rulesSubmit}
      pending={confirm.isPending}
      canSubmit={!!print && typed === tenant.name}
      error={confirm.error ? why(confirm.error) : rules.error ? why(rules.error) : null}
      onSubmit={() => print && confirm.mutate(print)}
      onClose={onClose}
    >
      {rules.isPending && <p className={css.text}>{s.rulesRead}</p>}
      {rules.data &&
        (rules.data.unconfirmed ? (
          <>
            {/* La raison du serveur est écrite pour le journal : elle reste dans le détail. */}
            <p className={css.statement}>{s.rulesWhat}</p>
            <details className={css.detail}>
              <summary>{s.rulesDetail}</summary>
              <p>{rules.data.unconfirmed}</p>
              <p>{s.rulesCheck}</p>
            </details>
          </>
        ) : (
          <p className={css.statement}>{s.rulesNothing}</p>
        ))}
      {print && (
        <Field label={s.typeName(tenant.name)} value={typed} onChange={setTyped} autoComplete="off" />
      )}
    </FormDialog>
  );
}

/** La déclaration du serveur en entier, puis le nom retapé. */
export function AbandonDialog({ tenant, onClose, onDone }: Done & { tenant: Tenant }) {
  const refresh = useRefresh();
  const [typed, setTyped] = useState('');
  const loss = useQuery({
    queryKey: ['tenants', tenant.id, 'loss'],
    queryFn: ({ signal }) =>
      api('get', '/api/v1/tenants/{tenant}/loss', { path: { tenant: tenant.id }, signal }),
    staleTime: 0,
    gcTime: 0,
  });
  const abandon = useMutation({
    mutationFn: (confirmation: string) =>
      api('post', '/api/v1/tenants/{tenant}/abandon', {
        path: { tenant: tenant.id },
        body: { confirm: tenant.name, confirmation },
      }),
    onSuccess: async () => {
      await refresh();
      onDone(s.abandonedDone(tenant.name));
    },
    // La situation a pu changer depuis la lecture : la déclaration se relit.
    onError: () => void loss.refetch(),
  });
  return (
    <ConfirmDialog
      open
      wide
      title={s.abandonTitle(tenant.name)}
      body={loss.data ? loss.data.statement : loss.isPending ? s.abandonRead : ''}
      confirmLabel={s.abandonConfirm}
      pending={abandon.isPending}
      canConfirm={!!loss.data && typed === tenant.name}
      error={abandon.error ? why(abandon.error) : loss.error ? why(loss.error) : null}
      onCancel={onClose}
      onConfirm={() => loss.data && abandon.mutate(loss.data.confirmation)}
    >
      {loss.data && (
        <Field label={s.typeName(tenant.name)} value={typed} onChange={setTyped} autoComplete="off" />
      )}
    </ConfirmDialog>
  );
}
