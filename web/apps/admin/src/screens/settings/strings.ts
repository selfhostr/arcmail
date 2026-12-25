export const t = {
  title: 'Réglages',
  restricted: 'Réservé à l’administrateur de l’instance',
  loadError: 'Impossible de lire les réglages.',
  saved: 'Enregistré',

  copy: 'Copie des mails',
  interval: 'Copier les boîtes toutes les',
  concurrent: 'Boîtes en même temps',
  maxSize: 'Taille maximale d’un mail',
  cleanup: 'Nettoyage des serveurs mail',
  cleanupInfo: 'Coupé : plus aucun mail n’est supprimé d’un serveur mail, chez aucun client.',
  allowed: 'Autorisé',
  cut: 'Coupé',

  backup: 'Sauvegarde',
  folder: 'Dossier',
  folderHint:
    'Chemin absolu d’un dossier existant du serveur, hors des données d’Arcmail. Les mails y sont chiffrés, mais les objets, adresses et noms de fichiers y sont en clair.',
  nightly: 'Chaque nuit à',
  nightlyHint: 'Heure du serveur. L’entretien commence à la même heure.',
  keep: 'Garder',

  access: 'Connexion',
  twoFactor: 'Double authentification obligatoire',
  twoFactorInfo:
    'Les personnes concernées l’activent à leur prochaine connexion. Les sessions ouvertes et les jetons continuent.',
  twoFactorChoices: [
    { value: 'off', label: 'Pour personne' },
    { value: 'admins', label: 'Les administrateurs' },
    { value: 'all', label: 'Tout le monde' },
  ] as const,
  session: 'Se reconnecter après',
  proxies: 'Adresse du reverse proxy',
  proxiesHint: 'Sans elle, tous les appelants partagent le compteur d’essais de connexion.',
  users: 'Utilisateurs de l’instance',
  manage: 'Gérer',

  advanced: 'Avancé',
  upkeep: 'Entretien',
  window: 'Travailler entre',
  from: 'Début',
  to: 'Fin',
  and: 'et',
  always: 'En permanence',
  period: 'Relire tous les mails en',
  recompression: 'Recompresser les fichiers pleins',

  network: 'Réseau',
  imap: 'Réseaux autorisés',
  imapHint:
    'Où un serveur mail peut se trouver. Vide : les adresses publiques. Pour un serveur interne, ajoutez son adresse (192.168.1.20/32), plus 0.0.0.0/0 et ::/0 pour garder les serveurs publics. Vaut aussi pour un service d’horodatage interne.',
  publicOnly: 'Adresses publiques',
  origins: 'Sites autorisés (API)',
  originsHint: 'Sites autorisés à appeler l’API : https://hote, sans chemin.',

  proof: 'Preuve',
  stamp: 'Service d’horodatage',
  stampHint:
    'Un service tiers (RFC 3161) date les sceaux du journal. Arcmail ne vérifie pas la signature de sa réponse et n’atteste aucune valeur légale.',
  stampUser: 'Identifiant du service',
  stampPassword: 'Mot de passe du service',
  passwordKept: 'Inchangé',
  erase: 'Effacer',
  eraseLabel: 'Effacer le mot de passe d’horodatage',
  eraseTitle: 'Effacer le mot de passe d’horodatage ?',
  eraseBody: 'Le service sera appelé sans mot de passe.',
  erased: 'Mot de passe effacé.',
  sealCopy: 'Copie des preuves dans',
  sealCopyHint:
    'Un dossier du serveur qui reçoit une copie de chaque sceau. Sur une autre machine, il protège mieux.',

  none: 'Aucun',
  noneFeminine: 'Aucune',
  noFolder: 'Aucun dossier',
  other: 'Autre…',
  otherOf: (label: string, unit: string) => `${label} (${unit})`,
  outOfRange: (min: number, max: number) => `Entre ${min} et ${max}.`,
  badNetwork: (v: string) => `Réseau illisible : ${v}`,
  badOrigin: (v: string) => `Origine illisible : ${v}`,
  badAddress: (v: string) => `Adresse illisible : ${v}`,
  badUrl: 'Adresse http:// ou https://.',

  minutes: (n: number) =>
    n >= 60 && n % 60 === 0
      ? n === 60
        ? '1 heure'
        : `${n / 60} heures`
      : n === 1
        ? '1 minute'
        : `${n} minutes`,
  hours: (n: number) => (n >= 48 && n % 24 === 0 ? `${n / 24} jours` : n === 1 ? '1 heure' : `${n} heures`),
  days: (n: number) => (n === 1 ? '1 jour' : `${n} jours`),
  hour: (h: number) => `${String(h).padStart(2, '0')}:00`,
  mib: (n: number) => `${n} Mo`,

  usersTitle: 'Utilisateurs de l’instance',
};
