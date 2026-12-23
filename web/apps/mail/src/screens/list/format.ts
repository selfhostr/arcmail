// Ce que la liste imprime : groupes de jour, heures et dates, noms. Repris de Plimail ; une archive couvre des
// années, la date d'une autre année la porte donc.
import type { EmailAddress } from '@arcmail/api';
import { t } from './strings.ts';

const LOCALE = 'fr-CH';
const time = new Intl.DateTimeFormat(LOCALE, { hour: '2-digit', minute: '2-digit' });
const dayMonth = new Intl.DateTimeFormat(LOCALE, { day: 'numeric', month: 'short' });
const dayMonthYear = new Intl.DateTimeFormat(LOCALE, { day: 'numeric', month: 'short', year: 'numeric' });
const month = new Intl.DateTimeFormat(LOCALE, { month: 'long' });
const monthYear = new Intl.DateTimeFormat(LOCALE, { month: 'long', year: 'numeric' });
const full = new Intl.DateTimeFormat(LOCALE, { dateStyle: 'full', timeStyle: 'short' });

/** Nombre de jours civils de `now` à `date` : 0 aujourd'hui, -1 hier. */
function dayDiff(date: Date, now: Date): number {
  const day = (d: Date) => Date.UTC(d.getFullYear(), d.getMonth(), d.getDate());
  return Math.round((day(date) - day(now)) / 86_400_000);
}

/** Le titre sous lequel un message se range : aujourd'hui, hier, la semaine en cours, puis son mois. */
export function groupLabel(iso: string, now: Date): string {
  const date = new Date(iso);
  const diff = dayDiff(date, now);
  if (diff >= 0) return t.today;
  if (diff === -1) return t.yesterday;
  // La semaine commence le lundi.
  if (-diff <= (now.getDay() + 6) % 7) return t.thisWeek;
  const label = (date.getFullYear() === now.getFullYear() ? month : monthYear).format(date);
  return label.charAt(0).toUpperCase() + label.slice(1);
}

export function rowTime(iso: string, now: Date): string {
  const date = new Date(iso);
  const diff = dayDiff(date, now);
  if (diff >= 0) return time.format(date);
  if (diff === -1) return t.yesterday;
  return (date.getFullYear() === now.getFullYear() ? dayMonth : dayMonthYear).format(date);
}

export function fullDate(iso: string): string {
  return full.format(new Date(iso));
}

export function nameOf(a: EmailAddress | undefined): string {
  return a?.name?.trim() || a?.address.trim() || '';
}

/**
 * Le nom et l'adresse d'une ligne. Un message envoyé (dossier d'envoi, ou expéditeur qui est le compte) montre ses
 * destinataires : sinon toutes les lignes des envoyés se liraient pareil.
 */
export function rowPeople(
  from: readonly EmailAddress[],
  to: readonly EmailAddress[] | undefined,
  own: ReadonlySet<string>,
  sentFolder: boolean,
): { label: string; address: string | null } {
  const sender = from[0];
  const sent = sentFolder || (!!sender && own.has(sender.address.trim().toLowerCase()));
  if (sent && to && to.length > 0) {
    const first = to[0] as EmailAddress;
    const label = to.map(nameOf).join(', ');
    return { label, address: to.length === 1 && label !== first.address ? first.address : null };
  }
  if (!sender) return { label: t.noSender, address: null };
  const label = nameOf(sender);
  return { label, address: label.toLowerCase() === sender.address.toLowerCase() ? null : sender.address };
}
