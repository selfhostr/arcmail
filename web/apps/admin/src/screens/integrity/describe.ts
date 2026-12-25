// Le détail d'une entrée du journal en quelques mots. Un type inconnu reste lisible par ses données.
import type { JournalEntry } from '@arcmail/api';
import { calendarDay } from '../../format.ts';
import { t } from './strings.ts';

export type Names = {
  account: (id: number) => string;
  archive: (id: number) => string;
  /** L'identifiant d'un utilisateur ; celui d'un supprimé n'est plus connu. */
  user?: (id: string) => string;
};

const ROLES: Record<string, string> = {
  admin: 'administrateur',
  auditor: 'auditeur',
  user: 'utilisateur',
  none: 'aucun droit',
};

export function describe(entry: JournalEntry, names: Names): string {
  const d = (entry.data ?? {}) as Record<string, unknown>;
  const num = (key: string) => (typeof d[key] === 'number' ? (d[key] as number) : null);
  const text = (key: string) => (typeof d[key] === 'string' ? (d[key] as string) : null);
  const counted = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
  const parts: (string | null)[] = [];
  const archive = num('archive');
  const account = num('account');
  const user = text('user');
  // L'auteur d'une connexion est déjà dans sa colonne.
  if (user && entry.kind !== 'connection') parts.push(names.user?.(user) ?? user);
  if (account !== null) parts.push(names.account(account));
  if (archive !== null) parts.push(names.archive(archive));
  switch (entry.kind) {
    case 'retention_changed':
      parts.push(`${t.yearsValue(num('years_before') ?? 0)} → ${t.yearsValue(num('years_after') ?? 0)}`);
      break;
    case 'batch_archived':
    case 'export':
    case 'restore':
      parts.push(counted(num('count') ?? 0, 'mail'), text('format'));
      break;
    case 'import':
      parts.push(counted(num('imported') ?? 0, 'mail'), num('failed') ? `${num('failed')} en échec` : null);
      break;
    case 'access':
      parts.push(counted(num('count') ?? 0, d.kind === 'search' ? 'recherche' : 'consultation'));
      break;
    case 'connection':
      parts.push(
        d.success === false ? 'refusée' : 'réussie',
        text('ip'),
        d.port === 'admin' ? 'administration' : null,
      );
      break;
    case 'hold_placed':
      // Ni compte ni archive : le client entier.
      if (account === null && archive === null) parts.push(t.wholeTenant);
      break;
    case 'expiry_enabled':
    case 'expiry_changed':
    case 'expiry_confirmed':
      parts.push(`plus de ${t.yearsValue(num('years') ?? 0)}`, counted(num('messages') ?? 0, 'mail'));
      break;
    case 'expiry_removed':
      parts.push(counted(num('count') ?? 0, 'mail'));
      break;
    case 'size_mismatches_acknowledged':
      parts.push(counted(num('count') ?? 0, 'mail'));
      break;
    case 'account_deletion_refused':
    case 'deletion_refused': {
      const reason = d.reason as { code?: string; until?: string } | undefined;
      if (reason?.code === 'legal_hold') parts.push('gel en cours');
      else if (reason?.code === 'retention')
        parts.push(`conservé jusqu’au ${reason.until ? calendarDay(reason.until) : ''}`);
      else if (reason) parts.push('interdit');
      break;
    }
    case 'deletion_completed':
      parts.push(counted(num('messages') ?? 0, 'mail'));
      break;
    case 'account_modified':
    case 'archive_modified':
      parts.push(Array.isArray(d.fields) ? d.fields.join(', ') : null);
      break;
    case 'scrub':
      parts.push(num('errors') ? t.reportErrors(num('errors') as number) : t.reportOk);
      break;
    case 'seal':
    case 'anchored': {
      const sealed = text('day');
      parts.push(sealed && calendarDay(sealed));
      break;
    }
    case 'rights_changed': {
      const role = (key: string) => ROLES[text(key) ?? ''] ?? text(key);
      const boxes = Array.isArray(d.accounts) ? d.accounts.map((id) => names.account(id as number)) : [];
      const before = role('role_before');
      parts.push(
        before && before !== role('role') ? `${before} → ${role('role')}` : role('role'),
        boxes.join(', '),
      );
      break;
    }
    case 'instance_rights_changed':
      parts.push(d.admin ? 'donnée' : 'retirée');
      break;
    case 'token_created':
    case 'token_revoked':
      parts.push(text('name'), text('role') ? (ROLES[text('role') ?? ''] ?? text('role')) : null);
      break;
  }
  return parts.filter(Boolean).join(' · ');
}
