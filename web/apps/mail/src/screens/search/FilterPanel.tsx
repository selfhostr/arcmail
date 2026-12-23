// Les filtres sous le champ, repris de Plimail. Chacun écrit dans l'adresse.
import { IconClose } from '@arcmail/ui';
import { useQuery } from '@tanstack/react-query';
import { type ReactNode, useState } from 'react';
import { accountsQuery, archivesQuery, foldersQuery } from '../../shell/data.ts';
import { folderPathLabel } from '../../shell/folders.ts';
import { type Filters, KINDS, type Period, periodOf, withPeriod } from './params.ts';
import s from './Search.module.css';
import { t } from './strings.ts';

export function FilterPanel({
  tenant,
  filters: f,
  onChange,
  onApply,
  onReset,
  onClose,
}: {
  tenant: string;
  filters: Filters;
  /** `commit` est faux pendant la frappe (la recherche suit après une pause), vrai pour un choix. */
  onChange: (next: Filters, commit: boolean) => void;
  onApply: () => void;
  onReset: () => void;
  onClose: () => void;
}) {
  const accounts = useQuery(accountsQuery(tenant)).data ?? [];
  const archives = useQuery(archivesQuery(tenant)).data ?? [];
  const ofAccount = archives.filter((a) => !f.account || a.account === f.account);
  // Les dossiers sont ceux d'une archive : la choisie, ou la seule du compte.
  const folderArchive =
    f.archive ?? (f.account && ofAccount.length === 1 ? (ofAccount[0]?.id ?? null) : null);
  const folders = useQuery({
    ...foldersQuery(tenant, folderArchive ?? 0),
    enabled: folderArchive !== null,
  });
  // Un préréglage qui tombe sur les dates choisies se relirait comme lui : on retient le choix.
  const [custom, setCustom] = useState(false);
  const now = new Date();
  const period = custom ? 'custom' : periodOf(f, now);
  const set = (patch: Partial<Filters>, commit = true) => onChange({ ...f, ...patch }, commit);
  const accountName = (id: number) => accounts.find((a) => a.id === id)?.name ?? '';
  return (
    <section className={s.panel} aria-label={t.panel}>
      <div className={s.panelHead}>
        <h2 className={s.panelTitle}>{t.title}</h2>
        <button type="button" className={s.panelClose} aria-label={t.close} onClick={onClose}>
          <IconClose size="sm" />
        </button>
      </div>
      <form
        className={s.grid}
        onSubmit={(e) => {
          e.preventDefault();
          onApply();
        }}
      >
        <Input label={t.from} value={f.from} onChange={(from) => set({ from }, false)} />
        <Input label={t.to} value={f.to} onChange={(to) => set({ to }, false)} />
        <Select
          label={t.account}
          value={String(f.account ?? '')}
          onChange={(v) => set({ account: v ? Number(v) : null, archive: null, folder: null })}
        >
          <option value="">{t.allAccounts}</option>
          {accounts.map((a) => (
            <option key={a.id} value={a.id}>
              {a.name}
            </option>
          ))}
        </Select>
        <Select
          label={t.archive}
          value={String(f.archive ?? '')}
          onChange={(v) => set({ archive: v ? Number(v) : null, folder: null })}
        >
          <option value="">{t.allArchives}</option>
          {ofAccount.map((a) => (
            <option key={a.id} value={a.id}>
              {f.account ? a.name : `${accountName(a.account)} : ${a.name}`}
            </option>
          ))}
        </Select>
        <Select
          label={t.folder}
          value={String(f.folder ?? '')}
          disabled={folderArchive === null}
          onChange={(v) => set({ folder: v ? Number(v) : null, archive: folderArchive })}
        >
          <option value="">{t.allFolders}</option>
          {(folders.data ?? []).map((d) => (
            <option key={d.id} value={d.id}>
              {folderPathLabel(d.path)}
            </option>
          ))}
        </Select>
        <Select
          label={t.period}
          value={period}
          onChange={(p) => {
            setCustom(p === 'custom');
            onChange(withPeriod(f, p as Period, now), true);
          }}
        >
          {(['any', 'today', '7d', '30d', 'custom'] as const).map((p) => (
            <option key={p} value={p}>
              {t.periods[p]}
            </option>
          ))}
        </Select>
        <Input label={t.after} type="date" value={f.after} onChange={(after) => set({ after })} />
        <Input label={t.before} type="date" value={f.before} onChange={(before) => set({ before })} />
        <Input label={t.min} type="number" value={f.min} onChange={(min) => set({ min }, false)} />
        <Input label={t.max} type="number" value={f.max} onChange={(max) => set({ max }, false)} />
        <Select label={t.kind} value={f.kind} onChange={(kind) => set({ kind: kind as Filters['kind'] })}>
          <option value="">{t.anyKind}</option>
          {KINDS.map((k) => (
            <option key={k} value={k}>
              {t.kinds[k]}
            </option>
          ))}
        </Select>
        <label className={s.check}>
          <input
            type="checkbox"
            checked={f.attachment}
            onChange={(e) => set({ attachment: e.target.checked, ...(e.target.checked ? {} : { kind: '' }) })}
          />
          {t.attachment}
        </label>
        {/* Entrée dans un champ applique les filtres. */}
        <button type="submit" hidden aria-hidden="true" tabIndex={-1} />
      </form>
      <div className={s.foot}>
        <button type="button" className={s.link} onClick={onReset}>
          {t.reset}
        </button>
        <button type="button" className={s.apply} onClick={onApply}>
          {t.apply}
        </button>
      </div>
    </section>
  );
}

function Input({
  label,
  value,
  onChange,
  type = 'text',
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  type?: 'text' | 'date' | 'number';
}) {
  // Garde ce qui est en train d'être tapé (une espace à la fin) pendant que l'adresse en reçoit la version nette.
  const [draft, setDraft] = useState(value);
  const [last, setLast] = useState(value);
  if (value !== last) {
    setLast(value);
    if (value !== draft.trim()) setDraft(value);
  }
  return (
    <label className={s.field}>
      <span className={s.label}>{label}</span>
      <input
        className={s.input}
        type={type}
        {...(type === 'number' ? { min: 0, step: 'any' } : {})}
        value={draft}
        autoComplete="off"
        spellCheck={false}
        onChange={(e) => {
          setDraft(e.target.value);
          onChange(e.target.value.trim());
        }}
      />
    </label>
  );
}

function Select({
  label,
  value,
  onChange,
  disabled = false,
  children,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  disabled?: boolean;
  children: ReactNode;
}) {
  return (
    <label className={s.field}>
      <span className={s.label}>{label}</span>
      <select
        className={s.input}
        value={value}
        disabled={disabled}
        onChange={(e) => onChange(e.target.value)}
      >
        {children}
      </select>
    </label>
  );
}
