// Les jetons d'intégration d'un client. Le secret n'existe qu'à la création : il reste dans la fenêtre qui le
// montre et disparaît avec elle.
import { type ApiToken, api, type Membership, type Role, secondFactorQuery } from '@arcmail/api';
import {
  ago,
  ConfirmDialog,
  CopyBox,
  Empty,
  Field,
  FormDialog,
  formatDate,
  Group,
  kit,
  List,
  LoadError,
  PrimaryButton,
  Row,
  RowMenu,
  Select,
  SkeletonRows,
  Status,
  TextButton,
} from '@arcmail/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { Dialog, Heading, Modal, ModalOverlay } from 'react-aria-components';
import { notify, tokensQuery, why } from './api.ts';
import { AccountPicks, RoleSelect } from './RoleFields.tsx';
import { k, s } from './strings.ts';
import css from './Users.module.css';

export function Tokens({ tenant }: { tenant: Membership }) {
  const tokens = useQuery(tokensQuery(tenant.id));
  const [creating, setCreating] = useState(false);
  const [secret, setSecret] = useState<string | null>(null);
  const [revoking, setRevoking] = useState<ApiToken | null>(null);
  return (
    <Group
      title={k.title}
      info={k.info}
      wide
      action={<TextButton onPress={() => setCreating(true)}>{k.create}</TextButton>}
    >
      {tokens.isPending ? (
        <SkeletonRows count={2} />
      ) : tokens.isError ? (
        <LoadError message={k.loadError} onRetry={() => void tokens.refetch()} />
      ) : tokens.data.length === 0 ? (
        <Empty>{k.none}</Empty>
      ) : (
        <List label={k.title}>
          {tokens.data.map((token) => (
            <li key={token.id}>
              <TokenRow token={token} onRevoke={() => setRevoking(token)} />
            </li>
          ))}
        </List>
      )}
      {creating && (
        <NewToken
          tenant={tenant}
          onClose={() => setCreating(false)}
          onCreated={(value) => {
            setCreating(false);
            setSecret(value);
          }}
        />
      )}
      {secret && <Secret secret={secret} onClose={() => setSecret(null)} />}
      {revoking && <Revoke tenant={tenant} token={revoking} onClose={() => setRevoking(null)} />}
    </Group>
  );
}

function TokenRow({ token, onRevoke }: { token: ApiToken; onRevoke: () => void }) {
  const [now] = useState(Date.now);
  const revoked = !!token.revoked_at;
  const expired = !!token.expires_at && Date.parse(token.expires_at) < now;
  const used = ago(token.last_used_at);
  const hint = [
    s.roles[token.role],
    token.role === 'user' ? k.someAccounts(token.accounts.length) : k.allAccounts,
    k.createdBy(formatDate(token.created_at), token.created_by),
    token.expires_at ? k.expires(formatDate(token.expires_at)) : null,
    used ? k.used(used) : k.unused,
  ]
    .filter(Boolean)
    .join(' · ');
  return (
    <Row label={token.name} hint={hint}>
      <Status tone={revoked ? 'muted' : expired || token.suspended ? 'warn' : 'ok'}>
        {revoked ? k.revoked : expired ? k.expired : token.suspended ? k.suspended : k.active}
      </Status>
      <RowMenu
        label={k.actions(token.name)}
        actions={[{ id: 'revoke', label: k.revoke, danger: true, disabled: revoked, onAction: onRevoke }]}
      />
    </Row>
  );
}

function NewToken({
  tenant,
  onClose,
  onCreated,
}: {
  tenant: Membership;
  onClose: () => void;
  onCreated: (secret: string) => void;
}) {
  const queryClient = useQueryClient();
  const [name, setName] = useState('');
  const [role, setRole] = useState<Role>('auditor');
  const [accounts, setAccounts] = useState<number[]>([]);
  // Un an : un jeton oublié finit par s'éteindre. « Jamais » reste un choix.
  const [days, setDays] = useState(365);
  const [code, setCode] = useState('');
  const secondFactor = useQuery(secondFactorQuery).data?.enabled ?? false;
  const create = useMutation({
    mutationFn: () =>
      api('post', '/api/v1/tenants/{tenant}/tokens', {
        path: { tenant: tenant.id },
        body: {
          name: name.trim(),
          role,
          accounts: role === 'user' ? accounts : [],
          expires_at: days ? new Date(Date.now() + days * 86_400_000).toISOString() : null,
          code: secondFactor ? code.replace(/\s/g, '') : null,
        },
      }),
    // Le secret ne reste pas dans le cache des requêtes.
    gcTime: 0,
    onError: () => setCode(''),
    onSuccess: (made) => {
      void queryClient.invalidateQueries({ queryKey: ['tokens', tenant.id] });
      if (made) onCreated(made.token);
    },
  });
  return (
    <FormDialog
      open
      title={k.create}
      submitLabel={k.submit}
      pending={create.isPending}
      canSubmit={
        name.trim() !== '' &&
        (role !== 'user' || accounts.length > 0) &&
        (!secondFactor || code.trim() !== '')
      }
      error={create.error ? why(create.error) : null}
      onSubmit={() => create.mutate()}
      onClose={onClose}
    >
      <Field label={k.name} value={name} onChange={setName} autoComplete="off" autoFocus isRequired />
      <RoleSelect role={role} onRole={setRole} label={k.rights} />
      {role === 'user' && <AccountPicks tenant={tenant.id} value={accounts} onChange={setAccounts} />}
      <div className={css.pick}>
        <span className={css.pickLabel}>{k.expiry}</span>
        <Select aria-label={k.expiry} value={days} options={k.expiries} onChange={setDays} />
      </div>
      {secondFactor && (
        <Field
          label={k.code}
          value={code}
          onChange={setCode}
          autoComplete="one-time-code"
          inputMode="numeric"
          isRequired
        />
      )}
    </FormDialog>
  );
}

/** Ni Échap ni un clic à côté ne la ferment : le jeton ne se retrouve pas. */
function Secret({ secret, onClose }: { secret: string; onClose: () => void }) {
  return (
    <ModalOverlay className={kit.overlay} isOpen isKeyboardDismissDisabled>
      <Modal className={`${kit.modal} ${kit.modalWide}`}>
        <Dialog role="alertdialog" className={kit.dialog}>
          <Heading slot="title" className={kit.dialogTitle}>
            {k.secretTitle}
          </Heading>
          <p className={kit.dialogText}>{k.secretBody}</p>
          <CopyBox text={secret} label={k.secretLabel} />
          <div className={kit.formActions}>
            <PrimaryButton onPress={onClose}>{k.close}</PrimaryButton>
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}

function Revoke({ tenant, token, onClose }: { tenant: Membership; token: ApiToken; onClose: () => void }) {
  const queryClient = useQueryClient();
  const revoke = useMutation({
    mutationFn: () =>
      api('delete', '/api/v1/tenants/{tenant}/tokens/{token}', {
        path: { tenant: tenant.id, token: token.id },
      }),
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: ['tokens', tenant.id] });
      notify(k.revokedDone(token.name));
      onClose();
    },
  });
  return (
    <ConfirmDialog
      open
      title={k.revokeTitle(token.name)}
      body={k.revokeBody}
      confirmLabel={k.revokeAction}
      pending={revoke.isPending}
      error={revoke.error ? why(revoke.error) : null}
      onCancel={onClose}
      onConfirm={() => revoke.mutate()}
    />
  );
}
