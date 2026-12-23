// Le client ouvert : ses boîtes et ses utilisateurs ensemble, ou ce qu'on a ouvert chez lui.
import { type Account, api, errorMessage, type User, useMe } from '@arcmail/api';
import {
  Empty,
  EmptyState,
  FormDialog,
  IconMail,
  LoadError,
  type MenuAction,
  Page,
  PrimaryButton,
  RowMenu,
  Select,
  SkeletonRows,
  showToast,
  TextButton,
  Window,
} from '@arcmail/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate, useRouterState } from '@tanstack/react-router';
import { useState } from 'react';
import type { Client } from '../../attention.ts';
import { AccountDialog } from '../accounts/AccountDialog.tsx';
import { ArchiveDetail } from '../accounts/ArchiveDetail.tsx';
import { ArchiveDialog } from '../accounts/ArchiveDialog.tsx';
import { CleanupDialog } from '../accounts/cleanup/CleanupDialog.tsx';
import { DeleteDialog, type DeleteTarget } from '../accounts/DeleteDialog.tsx';
import { useTenantSync } from '../accounts/data.ts';
import { expiryQuery } from '../accounts/expiry/data.ts';
import { ExpiryDialog } from '../accounts/expiry/ExpiryDialog.tsx';
import { ImportDialog } from '../accounts/ImportDialog.tsx';
import { t as accountsText } from '../accounts/strings.ts';
import { IntegrityView } from '../integrity/IntegrityView.tsx';
import { notify, reportQuery, useRefresh } from '../tenants/api.ts';
import {
  AbandonDialog,
  DeleteDialog as DeleteTenantDialog,
  RenameDialog,
  ReportPanel,
  RestoreDialog,
  RulesDialog,
} from '../tenants/dialogs.tsx';
import { accountsQuery, usersQuery, why } from '../users/api.ts';
import {
  ConfirmAction,
  type Confirmed,
  CreateDialog,
  PasswordDialog,
  RoleDialog,
} from '../users/dialogs.tsx';
import { RemoveSecondFactorDialog } from '../users/SecondFactor.tsx';
import { Tokens } from '../users/Tokens.tsx';
import { useAccess } from './access.ts';
import { BoxTable } from './Boxes.tsx';
import css from './Clients.module.css';
import { People, type UserAsk } from './People.tsx';
import { t } from './strings.ts';

export type BoxAsk =
  | { kind: 'account'; account: Account | null }
  | { kind: 'cleanup'; account: Account }
  | { kind: 'archive'; account: Account; archive: number | null }
  | { kind: 'import'; archive: number }
  | { kind: 'delete'; target: DeleteTarget };

type Asked =
  | BoxAsk
  | { kind: 'pick-import' }
  | { kind: 'expiry' }
  | { kind: 'rename' | 'remove' | 'restore' | 'report' | 'abandon' | 'rules' | 'tokens' | 'existing' }
  | { kind: 'create-user' }
  | { kind: 'user'; ask: UserAsk; user: User };

type Search = { archive?: unknown; view?: unknown; fix?: unknown; cleanup?: unknown; expiry?: unknown };

export function ClientPane({
  client,
  failed,
  onRetry,
}: {
  client: Client;
  failed: boolean;
  onRetry: () => void;
}) {
  const search = useRouterState({ select: (s) => s.location.search as Search });
  const navigate = useNavigate();
  const { tenant, rights } = client;
  const path = `/clients/${tenant.id}`;
  const go = (next: Record<string, unknown>, replace = false) =>
    void navigate({ to: path, search: next, replace } as never);
  const archive = Number(search.archive) || null;
  const view = search.view === 'journal' || search.view === 'checks' ? search.view : null;
  // Tenu ici : une fois le client remis, l'écran « refusé » disparaît, pas son rapport.
  const [report, setReport] = useState(false);
  const restored = report && <ReportPanel tenant={tenant} onClose={() => setReport(false)} />;

  if (tenant.refused) {
    return (
      <>
        <Refused client={client} onRestored={() => setReport(true)} />
        {restored}
      </>
    );
  }
  if (view) {
    return <IntegrityView tenant={tenant.id} name={tenant.name} view={view} onBack={() => go({})} />;
  }
  if (archive && rights.read) {
    return (
      <ArchiveDetail
        key={archive}
        tenant={tenant.id}
        name={tenant.name}
        id={archive}
        manage={rights.manage}
        remove={rights.manage || rights.instance}
        backHref={path}
        onBack={() => go({})}
      />
    );
  }
  return (
    <>
      <Overview
        client={client}
        failed={failed}
        onRetry={onRetry}
        fix={Number(search.fix) || null}
        cleanup={Number(search.cleanup) || null}
        expiry={!!search.expiry}
        onFixed={() => go({}, true)}
        go={go}
      />
      {restored}
    </>
  );
}

function Refused({ client: { tenant }, onRestored }: { client: Client; onRestored: () => void }) {
  const [asked, setAsked] = useState<'restore' | 'abandon' | null>(null);
  const close = () => setAsked(null);
  return (
    <Page title={tenant.name}>
      <div className={css.centre}>
        <EmptyState
          title={t.refusedClient}
          description={tenant.refused ?? undefined}
          action={
            <span className={css.buttons}>
              <PrimaryButton aria-label={t.restoreLabel(tenant.name)} onPress={() => setAsked('restore')}>
                {t.restore}
              </PrimaryButton>
              <TextButton danger aria-label={t.abandonLabel(tenant.name)} onPress={() => setAsked('abandon')}>
                {t.abandon}
              </TextButton>
            </span>
          }
        />
      </div>
      {asked === 'restore' && <RestoreDialog tenant={tenant} onClose={close} onRestored={onRestored} />}
      {asked === 'abandon' && (
        <AbandonDialog
          tenant={tenant}
          onClose={close}
          onDone={(message) => {
            close();
            notify(message);
          }}
        />
      )}
    </Page>
  );
}

function Overview({
  client,
  failed,
  onRetry,
  fix,
  cleanup,
  expiry,
  onFixed,
  go,
}: {
  client: Client;
  failed: boolean;
  onRetry: () => void;
  fix: number | null;
  /** La boîte dont l'alerte de nettoyage a été suivie. */
  cleanup: number | null;
  /** L'alerte des vieux mails a été suivie. */
  expiry: boolean;
  onFixed: () => void;
  go: (search: Record<string, unknown>) => void;
}) {
  const me = useMe().data;
  const { tenant, rights } = client;
  // L'état des copies du client ouvert est relu plus souvent que celui des autres.
  useTenantSync(tenant.id, rights.read);
  const directory = useQuery({ ...accountsQuery(tenant.id), enabled: !rights.read && rights.people });
  const users = useQuery({ ...usersQuery(tenant.id), enabled: rights.people || rights.read });
  const report = useQuery({ ...reportQuery(tenant.id), enabled: rights.instance });
  const access = useAccess(tenant.id);
  // Ce qui supprime : l'administrateur du client, et celui de l'instance même sans rôle. L'auditeur lit.
  const remove = rights.manage || rights.instance;
  const oldMails = useQuery({ ...expiryQuery(tenant.id), enabled: remove || rights.read });
  const old = oldMails.data;
  const refresh = useRefresh();
  const queryClient = useQueryClient();
  const [asked, setAsked] = useState<Asked | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const close = () => setAsked(null);
  const done = (message: string) => {
    close();
    notify(message);
  };
  const take = useMutation({
    mutationFn: async () => {
      if (!me?.id) return;
      await api('put', '/api/v1/tenants/{tenant}/users/{user}/role', {
        path: { tenant: tenant.id, user: me.id },
        body: { role: 'admin' },
      });
    },
    onSuccess: async () => {
      await queryClient.invalidateQueries();
      notify(t.taken);
    },
    onError: (e) => notify(why(e), 'error'),
  });
  const enable = async (user: User) => {
    try {
      await api('patch', '/api/v1/users/{user}', { path: { user: user.id }, body: { disabled: false } });
      await queryClient.invalidateQueries({ queryKey: ['users'] });
      notify(t.enabled(user.login));
    } catch (e) {
      notify(why(e), 'error');
    }
  };
  const test = async (account: Account) => {
    const slot = `test-${account.id}`;
    const hide = { label: accountsText.remove.hide };
    showToast({ slot, text: t.testing(account.name), ms: null, close: hide });
    try {
      const r = await api('post', '/api/v1/tenants/{tenant}/accounts/{account}/test', {
        path: { tenant: tenant.id, account: account.id },
      });
      showToast({ slot, text: accountsText.testOk(account.name, r.folders.length), close: hide });
    } catch (e) {
      const code = (e as { code?: string }).code ?? '';
      const reason = accountsText.testError[code] ?? errorMessage(e);
      showToast({ slot, text: accountsText.actionFailed(account.name, reason), tone: 'error', close: hide });
    }
  };

  const tenantRef = {
    id: tenant.id,
    name: tenant.name,
    role: me?.tenants.find((x) => x.id === tenant.id)?.role,
  };
  const user = users.data?.find((u) => u.id === selected) ?? null;
  const boxes = rights.read ? client.accounts : directory.data;
  const archives = client.archives ?? [];
  const figures =
    rights.read && boxes && client.stats
      ? t.figures(boxes.length, client.stats.messages, client.stats.original_bytes)
      : tenant.accounts != null
        ? t.boxes(tenant.accounts)
        : '';
  const fixed = fix ? client.accounts?.find((a) => a.id === fix) : undefined;
  const cleaned = cleanup ? client.accounts?.find((a) => a.id === cleanup) : undefined;
  const followed: Asked | null =
    expiry && (remove || rights.read)
      ? { kind: 'expiry' }
      : !rights.manage
        ? null
        : fixed
          ? { kind: 'account', account: fixed }
          : cleaned?.server
            ? { kind: 'cleanup', account: cleaned }
            : null;
  const dialog: Asked | null = asked ?? followed;
  const archiveOf = (id: number) => archives.find((a) => a.id === id);

  const menu: MenuAction[] = [];
  const item = (id: string, label: string, onAction: () => void, danger = false) =>
    menu.push({ id, label, onAction, danger });
  if (rights.instance) item('rename', t.rename, () => setAsked({ kind: 'rename' }));
  if (rights.read) item('integrity', t.integrity, () => go({ view: 'checks' }));
  if (report.data) item('report', t.report, () => setAsked({ kind: 'report' }));
  if (remove) item('expiry', t.oldMails, () => setAsked({ kind: 'expiry' }));
  if (rights.instance) item('remove', t.remove, () => setAsked({ kind: 'remove' }), true);

  return (
    <>
      <header className={css.head}>
        <h1 className={css.title}>{tenant.name}</h1>
        <span className={css.figures}>{figures}</span>
        <div className={css.headActions}>
          {tenant.rules_unconfirmed && (
            <TextButton aria-label={t.rulesLabel(tenant.name)} onPress={() => setAsked({ kind: 'rules' })}>
              {t.rulesState}
            </TextButton>
          )}
          {rights.manage && (
            <>
              <PrimaryButton onPress={() => setAsked({ kind: 'account', account: null })}>
                {t.addBox}
              </PrimaryButton>
              {archives.length > 0 && (
                <TextButton
                  onPress={() =>
                    setAsked(
                      archives.length === 1
                        ? { kind: 'import', archive: (archives[0] as (typeof archives)[number]).id }
                        : { kind: 'pick-import' },
                    )
                  }
                >
                  {t.import}
                </TextButton>
              )}
            </>
          )}
          {!rights.manage && rights.read && (
            <TextButton onPress={() => go({ view: 'journal' })}>{t.integrity}</TextButton>
          )}
          {menu.length > 0 && <RowMenu label={t.menu} actions={menu} />}
        </div>
      </header>

      <div className={css.body}>
        <section className={css.boxes} aria-label={t.boxes(boxes?.length ?? 0)}>
          {!rights.read && (
            <div className={css.noRole}>
              <span>{t.noRole}</span>
              <TextButton isDisabled={take.isPending} onPress={() => take.mutate()}>
                {t.takeAdmin}
              </TextButton>
            </div>
          )}
          {failed && <LoadError message={t.boxesError} onRetry={onRetry} />}
          {!boxes ? (
            directory.isError ? (
              <LoadError message={t.boxesError} onRetry={() => void directory.refetch()} />
            ) : (
              !failed && <SkeletonRows count={5} />
            )
          ) : boxes.length === 0 ? (
            <div className={css.centre}>
              <EmptyState
                icon={<IconMail />}
                title={t.noBox}
                action={
                  rights.manage ? (
                    <PrimaryButton onPress={() => setAsked({ kind: 'account', account: null })}>
                      {t.firstBox}
                    </PrimaryButton>
                  ) : undefined
                }
              />
            </div>
          ) : (
            <BoxTable
              client={client}
              boxes={boxes}
              users={users.data}
              selected={user}
              access={access}
              onCloseAccess={() => setSelected(null)}
              onAsk={setAsked}
              onTest={(a) => void test(a)}
              onOpen={(id) => go({ archive: id })}
            />
          )}
        </section>
        {(rights.people || rights.read) && (
          <People
            users={users}
            access={access}
            manage={rights.people}
            instance={rights.instance}
            selected={user?.id ?? null}
            onSelect={setSelected}
            onCreate={() => setAsked({ kind: 'create-user' })}
            onExisting={() => setAsked({ kind: 'existing' })}
            onAsk={(ask, u) => (ask === 'enable' ? void enable(u) : setAsked({ kind: 'user', ask, user: u }))}
          />
        )}
      </div>

      {(rights.manage || old?.years != null) && (
        <footer className={css.foot}>
          {/* Le repère d'un client qui supprime ses vieux mails. Le reste du bas de page est à gauche aussi. */}
          {old?.years != null && (
            <TextButton onPress={() => setAsked({ kind: 'expiry' })}>
              {old.held ? t.oldHeld : t.oldOn(old.years)}
            </TextButton>
          )}
          <span className={css.spring} />
          {rights.manage && <TextButton onPress={() => setAsked({ kind: 'tokens' })}>{t.tokens}</TextButton>}
        </footer>
      )}

      {dialog?.kind === 'expiry' && (
        <ExpiryDialog
          tenant={tenant.id}
          edit={remove}
          onClose={() => {
            close();
            if (expiry) onFixed();
          }}
        />
      )}
      {dialog?.kind === 'account' && (
        <AccountDialog
          key={dialog.account?.id ?? 'new'}
          tenant={tenant.id}
          account={dialog.account}
          onClose={() => {
            close();
            if (fix) onFixed();
          }}
        />
      )}
      {dialog?.kind === 'cleanup' && (
        <CleanupDialog
          tenant={tenant.id}
          account={dialog.account.id}
          name={dialog.account.name}
          onClose={() => {
            close();
            if (cleanup) onFixed();
          }}
        />
      )}
      {dialog?.kind === 'archive' && (
        <ArchiveDialog
          tenant={tenant.id}
          account={dialog.account}
          archive={dialog.archive === null ? null : (archiveOf(dialog.archive) ?? null)}
          first={!archives.some((a) => a.account === dialog.account.id)}
          onClose={close}
        />
      )}
      {dialog?.kind === 'pick-import' && (
        <PickImport
          client={client}
          onClose={close}
          onPick={(id) => setAsked({ kind: 'import', archive: id })}
        />
      )}
      {dialog?.kind === 'import' && archiveOf(dialog.archive) && (
        <ImportDialog
          tenant={tenant.id}
          archive={archiveOf(dialog.archive) as NonNullable<ReturnType<typeof archiveOf>>}
          onClose={close}
        />
      )}
      {dialog?.kind === 'delete' && (
        <DeleteDialog tenant={tenant.id} target={dialog.target} onClose={close} />
      )}
      {dialog?.kind === 'rename' && <RenameDialog tenant={tenant} onClose={close} onDone={done} />}
      {dialog?.kind === 'remove' && <DeleteTenantDialog tenant={tenant} onClose={close} onDone={done} />}
      {dialog?.kind === 'restore' && (
        <RestoreDialog tenant={tenant} onClose={close} onRestored={() => setAsked({ kind: 'report' })} />
      )}
      {dialog?.kind === 'report' && <ReportPanel tenant={tenant} onClose={close} />}
      {dialog?.kind === 'rules' && (
        <RulesDialog
          tenant={tenant}
          onClose={close}
          onDone={(message) => {
            done(message);
            void refresh();
          }}
        />
      )}
      {dialog?.kind === 'tokens' && (
        <Window open title={t.tokens} onClose={close}>
          <Tokens tenant={tenantRef} />
        </Window>
      )}
      {dialog?.kind === 'create-user' && <CreateDialog tenant={tenantRef} onClose={close} onDone={done} />}
      {dialog?.kind === 'existing' && (
        <Existing
          users={users.data ?? []}
          onClose={close}
          onPick={(picked) => setAsked({ kind: 'user', ask: 'add', user: picked })}
        />
      )}
      {dialog?.kind === 'user' &&
        (dialog.ask === 'password' ? (
          <PasswordDialog user={dialog.user} onClose={close} onDone={done} />
        ) : dialog.ask === 'unfactor' ? (
          <RemoveSecondFactorDialog user={dialog.user} onClose={close} onDone={done} />
        ) : dialog.ask === 'role' || dialog.ask === 'add' ? (
          <RoleDialog
            user={dialog.user}
            tenant={tenantRef}
            adding={dialog.ask === 'add'}
            onClose={close}
            onDone={done}
          />
        ) : (
          <ConfirmAction
            kind={dialog.ask as Confirmed}
            user={dialog.user}
            tenant={tenantRef}
            onClose={close}
            onDone={done}
          />
        ))}
    </>
  );
}

/** Importer depuis l'en-tête : dans quelle boîte. */
function PickImport({
  client,
  onClose,
  onPick,
}: {
  client: Client;
  onClose: () => void;
  onPick: (archive: number) => void;
}) {
  const options = (client.archives ?? []).map((a) => ({
    value: a.id,
    label: t.importOption(client.accounts?.find((x) => x.id === a.account)?.name ?? '', a.name),
  }));
  const [chosen, setChosen] = useState(options[0]?.value ?? 0);
  return (
    <FormDialog
      open
      title={t.importTitle}
      submitLabel={t.importNext}
      onSubmit={() => onPick(chosen)}
      onClose={onClose}
    >
      <div className={css.labelled}>
        <span>{t.importTarget}</span>
        <Select aria-label={t.importTarget} value={chosen} options={options} onChange={setChosen} />
      </div>
    </FormDialog>
  );
}

/** Quelqu'un qui existe déjà sur l'instance, à faire entrer chez ce client. */
function Existing({
  users,
  onClose,
  onPick,
}: {
  users: readonly User[];
  onClose: () => void;
  onPick: (user: User) => void;
}) {
  const all = useQuery(usersQuery(null));
  const options = (all.data ?? [])
    .filter((u) => !users.some((x) => x.id === u.id))
    .map((u) => ({ value: u.id, label: u.login }));
  const [chosen, setChosen] = useState('');
  const id = chosen || options[0]?.value;
  const picked = all.data?.find((u) => u.id === id);
  return (
    <FormDialog
      open
      title={t.addExisting}
      submitLabel={t.addExistingNext}
      canSubmit={!!picked}
      error={all.error ? why(all.error) : null}
      // Le rôle choisi chez un autre client ne vaut pas ici.
      onSubmit={() => picked && onPick({ ...picked, role: null, accounts: [] })}
      onClose={onClose}
    >
      {all.isPending ? (
        <SkeletonRows count={1} />
      ) : options.length === 0 ? (
        <Empty>{t.addExistingNone}</Empty>
      ) : (
        <div className={css.labelled}>
          <span>{t.user}</span>
          <Select aria-label={t.user} value={id ?? ''} options={options} onChange={setChosen} />
        </div>
      )}
    </FormDialog>
  );
}
