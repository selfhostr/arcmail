// Le rôle chez un client et, pour un utilisateur, les comptes qu'il peut lire.
import type { Role } from '@arcmail/api';
import { Check, ErrorText, InfoTip, Loading, Select } from '@arcmail/ui';
import { useQuery } from '@tanstack/react-query';
import { accountsQuery } from './api.ts';
import { s } from './strings.ts';
import css from './Users.module.css';

const roles = (['admin', 'auditor', 'user'] as const).map((value) => ({ value, label: s.roles[value] }));

export function RoleSelect({
  role,
  onRole,
  label = s.role,
}: {
  role: Role;
  onRole: (role: Role) => void;
  label?: string;
}) {
  return (
    <div className={css.pick}>
      <span className={css.pickLabel}>
        {label}
        <InfoTip label={s.roleHelp}>
          <span className={css.roles}>
            {roles.map((r) => (
              <span key={r.value}>
                <b>{r.label}.</b> {s.roleInfo[r.value]}
              </span>
            ))}
          </span>
        </InfoTip>
      </span>
      <Select aria-label={label} value={role} options={roles} onChange={onRole} />
    </div>
  );
}

export function AccountPicks({
  tenant,
  value,
  onChange,
}: {
  tenant: string;
  value: number[];
  onChange: (value: number[]) => void;
}) {
  const accounts = useQuery(accountsQuery(tenant));
  if (accounts.isPending) return <Loading />;
  if (accounts.isError) return <ErrorText>{s.accountsError}</ErrorText>;
  if (accounts.data.length === 0) return <p className={css.note}>{s.accountsNone}</p>;
  return (
    <fieldset className={css.accounts}>
      <legend>{s.accounts}</legend>
      {accounts.data.map((a) => (
        <Check
          key={a.id}
          label={`${a.name} (${a.address})`}
          checked={value.includes(a.id)}
          onChange={(on) => onChange(on ? [...value, a.id] : value.filter((id) => id !== a.id))}
        />
      ))}
    </fieldset>
  );
}
