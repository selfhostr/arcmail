// La suppression : d'abord ce qui l'empêche, sinon le nom à retaper. L'archive part aussitôt de la liste,
// la purge se suit dans une notification.
import { ApiError, api, errorMessage, useMe } from '@arcmail/api';
import { Check, ConfirmDialog, ErrorText, Field, Loading, Note, Panel } from '@arcmail/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { Blockers } from './Blockers.tsx';
import { forget, keys } from './data.ts';
import { followPurge } from './purge.ts';
import { t } from './strings.ts';

export type DeleteTarget =
  | { kind: 'archive'; id: number; name: string; account?: number }
  | { kind: 'account'; id: number; name: string; archives: number[] };

export function DeleteDialog({
  tenant,
  target,
  onClose,
  onDeleted,
}: {
  tenant: string;
  target: DeleteTarget;
  onClose: () => void;
  onDeleted?: () => void;
}) {
  const client = useQueryClient();
  const role = useMe().data?.tenants.find((x) => x.id === tenant)?.role;
  const follows = role === 'admin' || role === 'auditor';
  const [typed, setTyped] = useState('');
  /** Combien de dernières copies la personne accepte de perdre. */
  const [lost, setLost] = useState(0);
  const check = useQuery({
    queryKey: ['tenant', tenant, 'deletion-check', target.kind, target.id],
    queryFn: ({ signal }) =>
      target.kind === 'archive'
        ? api('get', '/api/v1/tenants/{tenant}/archives/{archive}/deletion-check', {
            path: { tenant, archive: target.id },
            signal,
          })
        : api('get', '/api/v1/tenants/{tenant}/accounts/{account}/deletion-check', {
            path: { tenant, account: target.id },
            signal,
          }),
    staleTime: 0,
    gcTime: 0,
    retry: false,
  });
  const remove = useMutation({
    mutationFn: () =>
      target.kind === 'archive'
        ? api('delete', '/api/v1/tenants/{tenant}/archives/{archive}', {
            path: { tenant, archive: target.id },
            query: { confirm: target.name, only_copies: lost },
          })
        : api('delete', '/api/v1/tenants/{tenant}/accounts/{account}', {
            path: { tenant, account: target.id },
            query: { confirm: target.name, only_copies: lost },
          }),
    onSuccess: () => {
      const archives = target.kind === 'archive' ? [target.id] : target.archives;
      onDeleted?.();
      onClose();
      forget(client, tenant, { archives, ...(target.kind === 'account' ? { account: target.id } : {}) });
      void client.invalidateQueries({ queryKey: keys.jobs(tenant) });
      void followPurge(tenant, archives, target.name, follows);
    },
    // Un gel posé entre-temps : on relit ce qui bloque plutôt que d'afficher une erreur sèche.
    onError: () => void check.refetch(),
  });

  const title =
    target.kind === 'archive' ? t.remove.archiveTitle(target.name) : t.remove.accountTitle(target.name);
  const code = check.error instanceof ApiError ? check.error.code : null;

  if (check.isPending || check.isError || !check.data.allowed) {
    const data = check.data;
    return (
      <Panel open title={data || code ? t.remove.blockedTitle : title} onClose={onClose}>
        {check.isPending ? (
          <Loading />
        ) : check.isError ? (
          code === 'clock_unconfirmed' ? (
            <Note>{t.remove.clock}</Note>
          ) : code === 'rules_unconfirmed' ? (
            <Note>{t.remove.rules}</Note>
          ) : (
            <ErrorText>{errorMessage(check.error)}</ErrorText>
          )
        ) : data ? (
          <Blockers
            tenant={tenant}
            scope={target}
            held={data.held}
            blocked={data.blocked}
            total={data.total}
            until={data.first_possible}
            onLifted={() => check.refetch()}
          />
        ) : null}
      </Panel>
    );
  }
  const copies = check.data.only_copies;
  return (
    <ConfirmDialog
      open
      title={title}
      body={
        target.kind === 'archive'
          ? t.remove.body(check.data.total)
          : t.remove.accountBody(target.archives.length, check.data.total)
      }
      confirmLabel={t.remove.confirm}
      pending={remove.isPending}
      canConfirm={typed === target.name && lost === copies}
      error={remove.isError ? errorMessage(remove.error) : null}
      onConfirm={() => remove.mutate()}
      onCancel={onClose}
    >
      <Field label={t.remove.retype(target.name)} value={typed} onChange={setTyped} autoComplete="off" />
      {copies > 0 && (
        <Check
          label={t.remove.onlyCopies(copies, target.kind === 'archive' ? 'archive' : 'box')}
          checked={lost === copies}
          onChange={(accepted) => setLost(accepted ? copies : 0)}
        />
      )}
    </ConfirmDialog>
  );
}
