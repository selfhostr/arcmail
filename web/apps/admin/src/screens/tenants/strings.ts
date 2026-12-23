import { formatNumber } from '@arcmail/ui';

const many = (n: number, one: string, more: string) => `${formatNumber(n)} ${n > 1 ? more : one}`;

export const s = {
  messages: (n: number) => many(n, 'mail', 'mails'),
  name: 'Nom',
  takeAdmin: 'M’en donner l’administration',
  takeAdminInfo: 'Sans ce rôle, vous ne pourrez ni y ajouter de boîtes ni lire ses mails.',
  createTitle: 'Nouveau client',
  createSubmit: 'Créer',
  renameTitle: (name: string) => `Renommer ${name}`,
  renameSubmit: 'Renommer',
  created: (name: string) => `${name} est créé.`,
  renamed: (name: string) => `Renommé en ${name}.`,
  removed: (name: string) => `${name} est supprimé.`,
  abandonedDone: (name: string) => `${name} est abandonné.`,
  deleteTitle: (name: string) => `Supprimer ${name} ?`,
  deleteBody: 'Le client, ses boîtes et toutes ses archives sont détruits. C’est définitif.',
  checking: 'Contrôle avant suppression…',
  checkError: 'La suppression n’a pas pu être contrôlée.',
  blocked: 'La suppression est bloquée :',
  blockedRules: 'Règles de suppression à confirmer après une restauration',
  blockedClock: 'Heure du serveur à confirmer',
  typeName: (name: string) => `Retapez « ${name} »`,
  onlyCopies: (n: number) =>
    n > 1
      ? `Perdre ${formatNumber(n)} mails qui n’existent plus que chez ce client`
      : 'Perdre 1 mail qui n’existe plus que chez ce client',
  delete: 'Supprimer',
  errors: {
    retained: 'Des mails sont encore sous conservation.',
    legal_hold: 'Un gel juridique est actif.',
    rules_unconfirmed: 'Les règles de suppression sont à confirmer d’abord.',
    no_destination: 'Aucun dossier de sauvegarde n’est réglé.',
    only_copies: 'Des mails n’existent plus que dans Arcmail : à confirmer.',
  } as Record<string, string>,
  restoreTitle: (name: string) => `Remettre ${name} ?`,
  restoreIntro:
    'La sauvegarde la plus récente qui contient ce client est contrôlée, puis prend sa place. L’ancien dossier est gardé sur le serveur. Ce qui a été supprimé depuis revient.',
  restoreSubmit: 'Remettre',
  reportTitle: (name: string) => `Restauration de ${name}`,
  reportSnapshot: 'Sauvegarde du',
  reportRestored: 'Remis le',
  reportContent: 'Contenu',
  reportDamaged: (n: number) => many(n, 'mail abîmé', 'mails abîmés'),
  reportWarnings: 'À vérifier',
  reportProblems: 'Problèmes',
  reportAside: 'Ancien dossier, à effacer à la main',
  rulesTitle: (name: string) => `Règles de ${name}`,
  rulesBody: 'Toute suppression attend votre confirmation.',
  rulesWhat:
    'Ce client a été remis depuis une sauvegarde, et ses blocages de suppression n’ont pas tous pu être relus. Vérifiez-les avant de confirmer.',
  rulesDetail: 'Détail',
  rulesCheck: 'Sur le serveur : arcmail holds list et arcmail retention show.',
  rulesRead: 'Lecture de la situation…',
  rulesSubmit: 'Confirmer les règles',
  rulesDone: (name: string) => `Règles de ${name} confirmées.`,
  rulesNothing: 'Il n’y a plus rien à confirmer.',
  abandonTitle: (name: string) => `Abandonner ${name} ?`,
  abandonRead: 'Lecture de la situation…',
  abandonConfirm: 'Abandonner',
};
