// Ce qui retient une suppression et qu'on peut lever sur place : les gels et la conservation du client. Chaque
// levée est son propre bouton, jamais cochée d'avance ni enchaînée avec la suppression.
import { ApiError, api, errorMessage, type Schemas } from '@arcmail/api';
import { Check, ErrorText, formatDate, formatNumber, Row, TextButton } from '@arcmail/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';

type Hold = Schemas['Hold'];

export type Scope =
  | { kind: 'archive'; id: number; account?: number }
  | { kind: 'account'; id: number; archives: readonly number[] }
  | { kind: 'tenant' };

const n = formatNumber;
const t = {
  // Le titre d'une ligne est coupé s'il est long : la phrase va dessous.
  hold: 'Gel juridique',
  where: { tenant: 'Sur tout le client', account: 'Sur la boîte', archive: 'Sur l’archive' },
  release: 'Lever le gel',
  releaseOf: (reason: string) => `Lever le gel « ${reason} »`,
  retention: (years: number) => `Conservation de ${years} an${years > 1 ? 's' : ''}`,
  kept: 'Sous conservation',
  // La levée vaut pour toutes les boîtes du client, même demandée depuis une seule archive.
  everywhere: 'Sur tout le client. ',
  protects: (blocked: number, total: number, until: string | null | undefined) =>
    `Protège encore ${n(blocked)} mail${blocked > 1 ? 's' : ''} sur ${n(total)}${
      until ? `, jusqu’au ${formatDate(until)}` : ''
    }.`,
  lift: 'Lever la conservation',
  lost: (count: number) =>
    count > 1
      ? `Lever quand même : ${n(count)} mails n’existent plus que dans Arcmail`
      : 'Lever quand même : 1 mail n’existe plus que dans Arcmail',
};

const covers = (hold: Hold, scope: Scope) => {
  if (hold.tenant || scope.kind === 'tenant') return true;
  if (scope.kind === 'archive') {
    return hold.archive === scope.id || (hold.account != null && hold.account === scope.account);
  }
  return hold.account === scope.id || (hold.archive != null && scope.archives.includes(hold.archive));
};

export function Blockers({
  tenant,
  scope,
  held,
  blocked,
  total,
  until,
  onLifted,
}: {
  tenant: string;
  scope: Scope;
  held: boolean;
  blocked: number;
  total: number;
  until?: string | null | undefined;
  /** Relire ce qui bloque. */
  onLifted: () => unknown;
}) {
  const client = useQueryClient();
  const holds = useQuery({
    queryKey: ['tenant', tenant, 'holds'],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/holds', { path: { tenant }, signal }),
    enabled: held,
    staleTime: 0,
  });
  const retention = useQuery({
    queryKey: ['tenant', tenant, 'retention'],
    queryFn: ({ signal }) => api('get', '/api/v1/tenants/{tenant}/retention', { path: { tenant }, signal }),
    enabled: blocked > 0,
    staleTime: 0,
  });
  const after = async () => {
    await client.invalidateQueries({ queryKey: ['tenant', tenant] });
    await onLifted();
  };
  const release = useMutation({
    mutationFn: (hold: number) =>
      api('delete', '/api/v1/tenants/{tenant}/holds/{hold}', { path: { tenant, hold } }),
    onSuccess: after,
  });
  /** Combien de dernières copies la personne a reconnues : un autre nombre se redemande. */
  const [accepted, setAccepted] = useState(0);
  const lift = useMutation({
    mutationFn: (only_copies: number) =>
      api('put', '/api/v1/tenants/{tenant}/retention', {
        path: { tenant },
        body: { years: 0, fiscal_end_month: retention.data?.fiscal_end_month ?? 12, only_copies },
      }),
    onSuccess: after,
  });
  const lost =
    lift.error instanceof ApiError && lift.error.code === 'only_copies'
      ? Number(lift.error.details.only_copies) || 0
      : 0;
  const active = (holds.data ?? []).filter((h) => !h.released_at && covers(h, scope));
  const years = retention.data?.years ?? 0;
  const failed = holds.error ?? retention.error ?? release.error ?? (lost ? null : lift.error);
  return (
    <>
      {active.map((h) => (
        <Row
          key={h.id}
          label={t.hold}
          hint={`${t.where[h.tenant ? 'tenant' : h.account != null ? 'account' : 'archive']} : ${h.reason}`}
        >
          <TextButton
            aria-label={t.releaseOf(h.reason)}
            isDisabled={release.isPending}
            onPress={() => release.mutate(h.id)}
          >
            {t.release}
          </TextButton>
        </Row>
      ))}
      {blocked > 0 && (
        <Row
          label={years ? t.retention(years) : t.kept}
          hint={(scope.kind === 'tenant' ? '' : t.everywhere) + t.protects(blocked, total, until)}
        >
          {years > 0 && (
            <TextButton
              isDisabled={lift.isPending || (lost > 0 && accepted !== lost)}
              onPress={() => lift.mutate(lost)}
            >
              {t.lift}
            </TextButton>
          )}
        </Row>
      )}
      {lost > 0 && (
        <Check
          label={t.lost(lost)}
          checked={accepted === lost}
          onChange={(yes) => setAccepted(yes ? lost : 0)}
        />
      )}
      {failed && <ErrorText>{errorMessage(failed)}</ErrorText>}
    </>
  );
}
