import { formatNumber, formatSize } from '@arcmail/ui';

const many = (n: number, one: string, more: string) => `${formatNumber(n)} ${n > 1 ? more : one}`;

export const t = {
  title: 'Serveur',

  todo: 'À traiter',
  nothing: 'Rien à traiter',
  partial: 'Une partie de l’état n’a pas pu être lue.',
  severity: { bad: 'Critique', warn: 'Attention', muted: 'À savoir' },
  actionOf: (action: string, what: string, where: string | undefined) =>
    where ? `${action} : ${what}, ${where}` : `${action} : ${what}`,
  confirmAll: 'Confirmer toutes les heures',
  detail: 'Détail',
  since: 'Depuis',
  lastSeen: 'Dernière fois',

  running: 'Copies en cours',
  progress: (name: string) => `Copie de ${name}`,
  percent: (n: number) => `${n} %`,

  backups: 'Sauvegardes',
  backupNow: 'Sauvegarder maintenant',
  backupMenu: 'Autres actions des sauvegardes',
  keyAndRestore: 'Restauration et clé de secours',
  date: 'Date',
  state: 'État',
  restore: 'Restaurer',
  backupState: {
    ok: 'Réussie',
    incomplete: 'Incomplète',
    late: 'En retard',
    failed: 'Échec',
    next: 'Prévue',
    queued: 'En attente',
    running: (since: string) => `En cours depuis ${since}`,
  },
  now: 'Maintenant',
  soon: 'À venir',
  unset: 'Aucun dossier de sauvegarde réglé',
  never: 'Aucune sauvegarde réussie',
  setFolder: 'Régler',
  missing: (names: string) => `Sans : ${names}`,
  copiesDamaged: (n: number) =>
    many(n, 'copie abîmée sur le disque de sauvegarde', 'copies abîmées sur le disque de sauvegarde'),
  copiesDamagedLine: 'Le fichier d’origine ne permet pas de les refaire.',
  snapshotsDamaged: (n: number) =>
    many(n, 'ancienne sauvegarde abîmée sur le disque', 'anciennes sauvegardes abîmées sur le disque'),
  snapshotsDamagedLine: (names: string) => `${names} : ne comptez plus dessus, et changez de disque.`,
  copiesRepaired: (n: number, when: string) =>
    `${many(n, 'copie abîmée refaite', 'copies abîmées refaites')}, la dernière ${when.toLowerCase()}`,
  copiesTip: 'Le disque de sauvegarde s’use peut-être',
  copiesTipLine: 'Un fichier s’y était abîmé. Si cela se répète, changez de disque.',
  backupError: 'Les sauvegardes n’ont pas pu être lues.',

  accessTitle: 'Accès revenus avec la restauration',
  accessBody: (when: string) =>
    `Utilisateurs, mots de passe et droits sont ceux du ${when}. Ce qui a été retiré depuis est peut-être revenu.`,
  accessUsers: 'Peuvent se connecter',
  accessOpenUsers: 'Gérer',
  accessInstance: 'Administration de l’instance',
  accessNowhere: 'Aucun client',
  accessTokens: 'Jetons à garder',
  accessUsed: (tenant: string, when: string) => `${tenant}, dernier usage le ${when}`,
  accessConfirm: 'C’est vérifié',
  accessNone: 'Les accès ont déjà été vérifiés.',
  accessError: 'Les accès n’ont pas pu être lus.',
  accessDone: (revoked: number) =>
    revoked ? `Accès vérifiés, ${many(revoked, 'jeton révoqué', 'jetons révoqués')}.` : 'Accès vérifiés.',

  heldTitle: 'Sauvegardes arrêtées',
  held: {
    emptied: {
      body: 'Ce dossier a déjà servi et il est vide. Si son disque n’est pas monté, remontez-le : tout reprendra seul.',
      confirm: 'Repartir de zéro ici',
    },
    restored: {
      body: 'Cette instance vient d’une restauration. L’instance d’origine écrit peut-être encore dans ce dossier : arrêtez-la d’abord.',
      confirm: 'Elle est arrêtée',
    },
    taken: {
      body: 'Une instance restaurée sauvegarde maintenant dans ce dossier. Choisissez-en un autre, ou arrêtez-la d’abord.',
      confirm: 'Elle est arrêtée',
    },
  },
  heldNone: 'Les sauvegardes ont déjà repris.',
  resumed: 'Sauvegarde lancée.',

  restoreTitle: 'Restaurer',
  restoreLine: 'La restauration complète se fait sur la machine du serveur.',
  restoreCommand: 'arcmail backup restore <dossier> <dossier vide> --key-file <clé de secours>',
  keyTitle: 'Clé de secours',
  keyLine: 'Elle n’est pas dans la sauvegarde. Sans elle, rien ne se relit : gardez-la ailleurs.',
  keyCommand: 'arcmail key export',
  copy: 'Copier',
  copyOf: (what: string) => `Copier la commande : ${what}`,
  copyRefused: 'Copie refusée : sélectionnez le texte.',

  place: 'Place',
  data: 'Archives',
  backupDisk: 'Sauvegardes',
  free: (free: number, total: number) => `${formatSize(free)} libres sur ${formatSize(total)}`,
  low: 'Faible',
  mail: (messages: number, stored: number) =>
    `${many(messages, 'mail', 'mails')}, ${formatSize(stored)} sur le disque`,
  original: (bytes: number) => `${formatSize(bytes)} de courrier avant compression.`,
  originalLabel: 'Avant compression',
  diskError: 'La place n’a pas pu être lue.',
  pending: {
    index: (n: number) => `${many(n, 'mail', 'mails')} à indexer`,
    extraction: (n: number) => `${many(n, 'pièce', 'pièces')} à lire`,
    journal: (n: number) => `${many(n, 'ligne', 'lignes')} de journal en attente`,
  },

  integrity: 'Intégrité',
  files: {
    damaged: 'Fichiers abîmés',
    running: 'Relecture en cours',
    ok: 'Aucun fichier abîmé signalé',
    never: 'Fichiers jamais relus',
    last: (when: string) => `Dernier contrôle ${when}`,
    error: 'État des contrôles illisible',
  },
  journalBad: 'Journal à vérifier',
  journalOk: 'Journal sans anomalie signalée',
  verify: 'Vérifier',
  verifyFiles: 'Relire les fichiers',
  verifying: 'Relecture demandée.',
  open: 'Ouvrir',
  openJournal: 'Ouvrir le journal',
  see: 'Voir',
  seeDamaged: 'Voir les fichiers abîmés',

  clockTitle: (name: string) => `Confirmer l’heure : ${name}`,
  clockAllTitle: 'Confirmer l’heure pour tous',
  clockBody: (when: string) =>
    `Le serveur indique le ${when}. Vérifiez sur une autre horloge avant de confirmer.`,
  clockConfirm: 'L’heure est juste',
  clockSound: 'L’heure est déjà confirmée.',
  clockError: 'Impossible de lire l’heure.',
  gapAhead: (gap: string) => `Écart : ${gap} d’avance sur la dernière heure retenue.`,
  gapBehind: (gap: string) => `Écart : ${gap} de retard sur la dernière heure retenue.`,
  gapLine: (name: string, gap: string) => `${name} : ${gap}`,
  ahead: (gap: string) => `en avance de ${gap}`,
  behind: (gap: string) => `en retard de ${gap}`,
  accepted: (name: string, corrected: number) =>
    corrected ? `${name} : heure confirmée, ${corrected} dates corrigées.` : `${name} : heure confirmée.`,
  failed: (name: string, why: string) => `${name} : ${why}`,
};
