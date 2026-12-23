import type { Action, Outcome } from './protocol.ts';

const many = (n: number) => (n > 1 ? `${n} messages remis` : 'Message remis');

const why: Record<Outcome, string> = {
  cancelled: 'Arrêté.',
  busy: 'Une autre action est en cours.',
  unauthorized: 'Session terminée : reconnectez-vous.',
  not_found: 'Message introuvable.',
  too_large: 'Message trop gros pour Outlook.',
  outlook: 'Outlook a refusé.',
  failed: 'Lecture du message impossible.',
};

export const t = {
  open: 'Ouvrir dans Outlook',
  reply: 'Répondre',
  forward: 'Transférer',
  restore: 'Remettre dans un dossier',
  close: 'Fermer',
  cancelled: 'Annulé.',
  waiting: (action: Action, total: number) =>
    action === 'restore' ? `Remise dans Outlook (${total})…` : 'Ouverture dans Outlook…',
  done: (action: Action, done: number) =>
    action === 'restore' ? `${many(done)} dans Outlook.` : 'Ouvert dans Outlook.',
  failed: (code: Outcome, done: number, total: number) =>
    total > 1 ? `${why[code] ?? why.failed} ${done} sur ${total} remis.` : (why[code] ?? why.failed),
};
