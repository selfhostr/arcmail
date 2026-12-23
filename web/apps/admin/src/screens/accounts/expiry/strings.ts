import { formatNumber } from '@arcmail/ui';

const s = (count: number) => (count > 1 ? 's' : '');
const mails = (count: number) => `${formatNumber(count)} mail${s(count)}`;

export const t = {
  title: 'Vieux mails de l’archive',
  state: 'Suppression automatique',
  info: 'Un passage par jour. Les mails restent sur le serveur mail.',
  off: 'Coupée',
  on: (years: number) => `Plus de ${years} an${s(years)}`,
  held: 'Suspendue',
  waiting: 'En attente',
  disable: 'Couper',
  blockers: { clock: 'Heure du serveur à confirmer', rules: 'Suppressions à confirmer' } as Record<
    string,
    string
  >,
  blocked: 'Bloqué',
  failures: {
    unexpected: 'Beaucoup plus de mails que dans l’aperçu confirmé. Refaites un aperçu.',
    restored: 'Arcmail revient d’une sauvegarde. Refaites un aperçu.',
    clock: 'Heure du serveur à confirmer.',
  } as Record<string, string>,
  age: 'Supprimer après',
  years: 'ans',
  preview: 'Aperçu',
  previewTitle: (years: number) => `Aperçu à ${years} an${s(years)}`,
  enable: 'Activer',
  change: 'Changer',
  again: 'Confirmer à nouveau',
  toRemove: 'À supprimer',
  between: (from: string, to: string) => `Reçus du ${from} au ${to}`,
  onlyCopies: 'Dont introuvables ailleurs',
  onlyCopiesHint: 'Déjà retirés du serveur mail',
  kept: 'Gardés',
  reasons: {
    missing_date: 'Sans date',
    doubtful_date: 'Date douteuse',
    legal_hold: 'Sous gel',
    retention: 'Sous conservation',
    server_deletion: 'En cours de retrait du serveur mail',
  } as Record<string, string>,
  lastRun: 'Dernier passage',
  removed: (count: number) => `${mails(count)} supprimé${s(count)}`,
  running: 'En cours',
  done: 'Terminé',
  failed: 'Interrompu',
  mails,
  confirmTitle: (years: number) => `Supprimer les mails de plus de ${years} an${s(years)} ?`,
  confirmBody: (count: number, size: string, only: number) =>
    `${mails(count)} (${size}) seront effacés de l’archive, puis chaque jour ceux qui dépasseront cet âge.${
      only ? ` ${mails(only)} n’existent nulle part ailleurs.` : ''
    } Irréversible.`,
  retype: (name: string) => `Retapez « ${name} »`,
};
