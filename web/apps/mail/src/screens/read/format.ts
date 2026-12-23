import type { EmailAddress, Message } from '@arcmail/api';
import { formatDate } from '@arcmail/ui';
import { t } from './strings.ts';

/** La date d'un message : celle de son en-tête, sinon sa réception, sinon son archivage. */
export function messageDate(m: Message): string | null {
  const first = m.instances[0];
  return first?.received_at ?? m.sent_at ?? first?.archived_at ?? null;
}

const time: Intl.DateTimeFormatOptions = { hour: '2-digit', minute: '2-digit' };

/** La date à côté de l'expéditeur : l'heure aujourd'hui, sinon le jour et l'heure (Plimail). */
export function readingDate(iso: string | null, now = new Date()): string {
  if (!iso) return '';
  const date = new Date(iso);
  if (date.toDateString() === now.toDateString()) return formatDate(date, time);
  const day = formatDate(date, {
    day: 'numeric',
    month: 'short',
    ...(date.getFullYear() === now.getFullYear() ? {} : { year: 'numeric' }),
  });
  return `${day}, ${formatDate(date, time)}`;
}

export const fullDate = (iso: string | null | undefined): string | undefined =>
  iso ? formatDate(iso, { dateStyle: 'full', timeStyle: 'short' }) : undefined;

export const longDate = (iso: string) => formatDate(iso, { day: 'numeric', month: 'long', year: 'numeric' });

/** La fin de conservation est un jour, fixé en temps universel : le fuseau du poste ne doit pas le décaler. */
export const retentionDate = (iso: string) =>
  formatDate(iso, { day: 'numeric', month: 'long', year: 'numeric', timeZone: 'UTC' });

/** Le nom sans les caractères qui changent le sens de lecture : ils retourneraient l'adresse écrite après. */
const givenName = (a: EmailAddress | undefined): string =>
  (a?.name ?? '').replace(/\p{Bidi_Control}/gu, '').trim();

export const personName = (a: EmailAddress | undefined): string => givenName(a) || a?.address || t.noSender;

/** « Nom <adresse> », pour la feuille imprimée. */
export const personFull = (a: EmailAddress): string =>
  givenName(a) ? `${givenName(a)} <${a.address}>` : a.address;
