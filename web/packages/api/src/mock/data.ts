// Les données d'essai : deux clients, six comptes dont un à trois archives, des années de courrier inventé.
// Tout est tiré d'une graine fixe : les mêmes messages à chaque chargement, donc des captures comparables.
// Personnes et entreprises inventées, domaines réservés (example.*).
import type {
  Account,
  Alert,
  ApiToken,
  Archive,
  Attachment,
  AttachmentKind,
  EmailAddress,
  Folder,
  Hold,
  Job,
  JournalEntry,
  Message,
  Settings,
  SyncRun,
  Tenant,
  User,
} from '../types.ts';

export const NOW = Date.parse('2026-12-22T09:30:00Z');
const DAY = 86_400_000;
const iso = (ms: number) => new Date(ms).toISOString();

/** mulberry32 : court, déterministe. */
function random(seed: number) {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export type MockMessage = Message & {
  tenant: string;
  account: number;
  archive: number;
  folder: number;
  date: string;
  flags: string[];
  text: string;
  html: string | null;
};

// `imap` se déduit de `server` à la lecture.
export type MockAccount = Omit<Account, 'imap'> & { tenant: string };
export type MockArchive = Archive & { tenant: string };
// `tenant` dit ici à quel client appartient la ligne ; le champ de l'API du même nom est `whole`.
export type MockHold = Omit<Hold, 'tenant'> & { tenant: string; whole?: boolean };
// Le nombre de messages est compté à la demande par les routes.
export type MockFolder = Omit<Folder, 'messages'> & { tenant: string; archive: number };
// `manageable` dépend de l'appelant : calculé à la lecture.
export type MockUser = Omit<User, 'manageable'> & { password: string; tenants: string[] };

export const PASSWORD = 'arcmail-demo';
const CABINET = 'b1f0c2a4-0000-4000-8000-000000000001';
const ATELIER = 'b1f0c2a4-0000-4000-8000-000000000002';

const accountSeeds = [
  // id, client, nom, adresse, messages
  [1, CABINET, 'Camille Aubert', 'camille.aubert@cabinet.example.com', 820],
  [2, CABINET, 'Julien Morel', 'julien.morel@cabinet.example.com', 340],
  [3, CABINET, 'Comptabilité', 'compta@cabinet.example.com', 260],
  [4, CABINET, 'Accueil', 'accueil@cabinet.example.com', 180],
  [5, ATELIER, 'Léa Fontanel', 'lea@atelier.example.org', 260],
  [6, ATELIER, 'Atelier', 'contact@atelier.example.org', 140],
] as const;

// Le compte 1 a trois archives (l'ancienne boîte, l'actuelle, un import) ; les autres une seule.
const archiveSeeds = [
  [1, 1, 'Messagerie actuelle', 'active', 520],
  [2, 1, 'Ancien serveur (2018-2021)', 'paused', 240],
  [3, 1, 'Import Thunderbird', 'active', 60],
  [4, 2, 'Messagerie', 'active', 340],
  [5, 3, 'Messagerie', 'active', 260],
  [6, 4, 'Messagerie', 'active', 180],
  [7, 5, 'Messagerie', 'active', 260],
  [8, 6, 'Messagerie', 'active', 140],
] as const;

const folderPaths: [string[], number][] = [
  [['INBOX'], 40],
  [['Envoyés'], 22],
  [['Archives'], 2],
  [['Archives', '2023'], 5],
  [['Archives', '2024'], 6],
  [['Clients'], 1],
  [['Clients', 'Dupré & Fils'], 5],
  [['Clients', 'Régie des Tilleuls'], 4],
  [['Comptabilité'], 1],
  [['Comptabilité', 'Factures'], 7],
  [['Comptabilité', 'Relevés'], 3],
  [['Ressources humaines'], 2],
  [['Projets', 'Rénovation du siège'], 3],
  [['Projets', 'Été 2024'], 2],
];

const people: EmailAddress[] = [
  ['Sophie Gaillard', 'sophie.gaillard@dupre-fils.example.com'],
  ['Marc Vuillemin', 'marc.vuillemin@regie-tilleuls.example.net'],
  ['Hélène Roussel', 'helene.roussel@etude-roussel.example.org'],
  ['Thomas Besson', 't.besson@fiduciaire-lac.example.com'],
  ['Inès Carpentier', 'ines@carpentier-archi.example.net'],
  ['Nicolas Ferrand', 'nicolas.ferrand@assurances-nord.example.com'],
  ['Amélie Perrin', 'amelie.perrin@mairie.example.org'],
  ['Service facturation', 'facturation@hebergeur.example.net'],
  ['Banque du Lac', 'ne-pas-repondre@banque-lac.example.com'],
  ['Maxime Delorme', 'maxime.delorme@imprimerie.example.org'],
  ['Clara Boissier', 'clara.boissier@example.net'],
  ['Olivier Sandoz', 'o.sandoz@transports-sandoz.example.com'],
].map(([name, address]) => ({ name: name as string, address: address as string }));

const subjects = [
  'Devis pour la rénovation des bureaux',
  'Facture {n} du mois de {m}',
  'Compte rendu de la séance du {d} {m}',
  'Contrat de maintenance : reconduction',
  'Planning des congés d’été',
  'Relevé de compte {m}',
  'Plans modifiés du deuxième étage',
  'Attestation d’assurance {y}',
  'Demande de rendez-vous',
  'Dossier fiscal {y} : pièces manquantes',
  'Livraison prévue jeudi',
  'Procès-verbal de l’assemblée générale',
  'Offre révisée après notre entretien',
  'Accès au nouveau serveur de fichiers',
  'Invitation : présentation des résultats',
  'Résiliation du bail au 31 {m}',
  'Photos du chantier',
  'Question sur la TVA du trimestre',
  'Candidature au poste d’assistant',
  'Mise à jour des conditions générales',
];
const months = [
  'janvier',
  'février',
  'mars',
  'avril',
  'mai',
  'juin',
  'juillet',
  'août',
  'septembre',
  'octobre',
  'novembre',
  'décembre',
];
const openings = ['Bonjour,', 'Madame, Monsieur,', 'Bonjour à tous,', 'Chère collègue,', 'Salut,'];
const paragraphs = [
  'Vous trouverez ci-joint le document dont nous avons parlé au téléphone. N’hésitez pas à me dire si un point reste à préciser.',
  'Après relecture, deux montants diffèrent de notre dernière version. Je les ai signalés en marge pour que vous puissiez les vérifier.',
  'Nous vous proposons de nous retrouver mardi prochain en fin de matinée. La salle du rez-de-chaussée est réservée jusqu’à midi.',
  'Le délai annoncé par le fournisseur est de trois semaines. Je vous tiens au courant dès que la date est confirmée.',
  'Merci pour votre retour rapide. J’ai transmis votre demande à la comptabilité, qui reviendra vers vous avant la fin du mois.',
  'Comme convenu, les travaux commenceront après les vacances. L’accès au parking sera limité pendant les deux premiers jours.',
  'Je reste à votre disposition pour tout complément et vous souhaite une excellente semaine.',
];
const closings = ['Cordialement,', 'Bien à vous,', 'Meilleures salutations,', 'À bientôt,'];

export const attachmentTypes: { kind: AttachmentKind; type: string; name: string; size: number }[] = [
  { kind: 'pdf', type: 'application/pdf', name: 'Facture {n}.pdf', size: 184_000 },
  {
    kind: 'document',
    type: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
    name: 'Contrat de maintenance.docx',
    size: 62_000,
  },
  {
    kind: 'spreadsheet',
    type: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
    name: 'Budget {y}.xlsx',
    size: 41_000,
  },
  {
    kind: 'presentation',
    type: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
    name: 'Résultats {y}.pptx',
    size: 2_400_000,
  },
  { kind: 'image', type: 'image/png', name: 'Plan étage 2.png', size: 890_000 },
  { kind: 'image', type: 'image/jpeg', name: 'Chantier {n}.jpg', size: 3_200_000 },
  { kind: 'audio', type: 'audio/mpeg', name: 'Message vocal.mp3', size: 740_000 },
  { kind: 'video', type: 'video/mp4', name: 'Visite des locaux.mp4', size: 18_600_000 },
  { kind: 'archive', type: 'application/zip', name: 'Pièces {y}.zip', size: 7_100_000 },
  { kind: 'email', type: 'message/rfc822', name: 'Message transféré.eml', size: 22_000 },
  { kind: 'calendar', type: 'text/calendar', name: 'invitation.ics', size: 1_800 },
  { kind: 'other', type: 'application/octet-stream', name: 'sauvegarde.dat', size: 512_000 },
];

export type Data = ReturnType<typeof buildData>;

export function buildData() {
  const rand = random(20261222);
  const int = (n: number) => Math.floor(rand() * n);
  const pick = <T>(list: readonly T[]) => list[int(list.length)] as T;

  const tenants: Tenant[] = [
    { id: CABINET, name: 'Cabinet Exemple', created_at: '2024-02-05T08:00:00Z' },
    { id: ATELIER, name: 'Atelier Démonstration', created_at: '2025-06-17T13:20:00Z' },
  ];

  const accounts: MockAccount[] = accountSeeds.map(([id, tenant, name, address]) => ({
    id,
    tenant,
    name,
    address,
    created_at: '2024-02-05T08:10:00Z',
    updated_at: iso(NOW - 12 * DAY),
    credentials_refused: id === 4,
    server: { host: 'imap.example.com', port: 993, tls: 'tls', username: address },
  }));

  const archives: MockArchive[] = archiveSeeds.map(([id, account, name, state]) => ({
    id,
    account,
    name,
    state,
    // L'import Thunderbird n'a rien à voir avec la boîte : jamais synchronisé.
    import_only: id === 3,
    syncs: id !== 3 && state === 'active' && Boolean(accounts.find((a) => a.id === account)?.server),
    tenant: accounts.find((a) => a.id === account)?.tenant ?? CABINET,
    include_folders: [],
    exclude_folders: id === 1 ? ['Indésirables', 'Corbeille'] : [],
    created_at: '2024-02-05T08:12:00Z',
  }));

  const folders: MockFolder[] = [];
  for (const archive of archives) {
    for (const [path] of folderPaths) {
      folders.push({
        id: folders.length + 1,
        archive: archive.id,
        tenant: archive.tenant,
        path,
        ...(path[1] === '2023' && archive.id === 1 ? { gone_at: '2025-01-09T10:00:00Z' } : {}),
      });
    }
  }

  const weight = folderPaths.reduce((n, [, w]) => n + w, 0);
  const pickFolder = (archive: number) => {
    let at = rand() * weight;
    let index = 0;
    while (index < folderPaths.length - 1 && at >= (folderPaths[index]?.[1] ?? 0)) {
      at -= folderPaths[index]?.[1] ?? 0;
      index += 1;
    }
    return (archive - 1) * folderPaths.length + index + 1;
  };

  const messages: MockMessage[] = [];
  for (const [archiveId, accountId, , , count] of archiveSeeds) {
    const account = accounts.find((a) => a.id === accountId) as MockAccount;
    const me: EmailAddress = { name: account.name, address: account.address };
    let made = 0;
    let threadIndex = 0;
    while (made < count) {
      const length = Math.min(count - made, rand() < 0.7 ? 1 : 2 + int(5));
      const span = archiveId === 2 ? [2018, 2021] : [2021, 2026];
      const from = Date.UTC(span[0] as number, 0, 4);
      const to = Math.min(NOW - 3 * 3_600_000, Date.UTC(span[1] as number, 11, 30));
      // Plus de courrier récent que d'ancien ; les premiers fils de l'archive actuelle sont de ces derniers jours.
      const recent = archiveId !== 2 && threadIndex < 12;
      let time = recent ? NOW - int(9 * DAY) - 4 * DAY : from + Math.floor((to - from) * Math.sqrt(rand()));
      const other = pick(people);
      const year = new Date(time).getUTCFullYear();
      const subject = pick(subjects)
        .replace('{n}', `${year}-${100 + int(900)}`)
        .replace('{m}', pick(months))
        .replace('{d}', String(1 + int(28)))
        .replace('{y}', String(year));
      const folder = pickFolder(archiveId);
      const threadKey = `fil-${archiveId}-${threadIndex}`;
      let previous: string | null = null;
      for (let i = 0; i < length; i += 1) {
        const id = messages.length + 1;
        const sent = folder % folderPaths.length === 2 ? i % 2 === 0 : i % 2 === 1;
        const sender = sent ? me : other;
        const recipient = sent ? other : me;
        const attachments: Attachment[] = [];
        if (rand() < 0.22) {
          const n = 1 + (rand() < 0.2 ? 1 + int(3) : 0);
          for (let a = 0; a < n; a += 1) {
            const type =
              rand() < 0.45
                ? (attachmentTypes[0] as (typeof attachmentTypes)[number])
                : pick(attachmentTypes);
            attachments.push({
              ordinal: a,
              kind: type.kind,
              content_type: type.type,
              filename: type.name.replace('{n}', `${year}-${100 + int(900)}`).replace('{y}', String(year)),
              size: Math.round(type.size * (0.4 + rand())),
              hash: `h${id}-${a}`,
            });
          }
        }
        const body = [pick(openings), pick(paragraphs), ...(rand() < 0.5 ? [pick(paragraphs)] : [])];
        const sign = `${pick(closings)}\n${sender.name}`;
        const text = `${body.join('\n\n')}\n\n${sign}`;
        const html =
          rand() < 0.6
            ? `${body.map((p) => `<p>${p}</p>`).join('')}<p>${sign.replace('\n', '<br>')}</p>${
                rand() < 0.2
                  ? '<p><img src="https://suivi.example.com/logo.png" alt="Logo" width="160" height="40"></p>'
                  : ''
              }`
            : null;
        const messageId: string = `<${id}.${archiveId}@mail.example.com>`;
        const date = iso(time);
        messages.push({
          id,
          tenant: account.tenant,
          account: accountId,
          archive: archiveId,
          folder,
          date,
          sent_at: date,
          subject: i === 0 ? subject : `Re: ${subject}`,
          from: [sender],
          to: [recipient],
          cc: rand() < 0.15 ? [pick(people)] : [],
          bcc: [],
          size: text.length + 2_400 + attachments.reduce((n, a) => n + Math.round(a.size * 1.37), 0),
          message_id: messageId,
          in_reply_to: previous,
          thread_key: threadKey,
          raw_hash: `${id.toString(16).padStart(8, '0')}c3a1e9`,
          attachments,
          // Sans le drapeau « lu » d'origine pour certains : ils s'affichent comme les autres.
          flags: [
            ...(id % 5 === 0 ? [] : ['\\Seen']),
            ...(rand() < 0.06 ? ['\\Flagged'] : []),
            ...(i < length - 1 ? ['\\Answered'] : []),
          ],
          instances: [
            {
              id,
              archive: archiveId,
              folder,
              flags: ['\\Seen'],
              received_at: date,
              archived_at: iso(Math.max(time + 60_000, Date.parse('2024-02-05T09:00:00Z'))),
              retained_until: `${year + 10}-12-31T23:59:59Z`,
              removed_from_server: null,
            },
          ],
          text,
          html,
        });
        previous = messageId;
        made += 1;
        time = Math.min(NOW - 60_000, time + 3_600_000 + int(3 * DAY));
      }
      threadIndex += 1;
    }
  }

  const user = (
    n: number,
    login: string,
    role: User['role'],
    memberOf: string[],
    accountsAllowed: number[] = [],
    instanceAdmin = false,
  ): MockUser => ({
    id: `u-0000-${n}`,
    login,
    role,
    tenants: memberOf,
    accounts: accountsAllowed,
    instance_admin: instanceAdmin,
    disabled: n === 6,
    two_factor: n === 4,
    created_at: iso(NOW - (400 - n * 30) * DAY),
    password: PASSWORD,
  });
  const users: MockUser[] = [
    user(1, 'admin', 'admin', [CABINET, ATELIER], [], true),
    user(2, 'camille.aubert', 'admin', [CABINET]),
    user(3, 'controle', 'auditor', [CABINET]),
    user(4, 'julien.morel', 'user', [CABINET], [2]),
    user(5, 'lea', 'user', [ATELIER], [5, 6]),
    user(6, 'ancien.stagiaire', 'user', [CABINET], [4]),
  ];

  const alert = (
    tenant: string | null,
    severity: string,
    kind: string,
    subject: string,
    message: string,
    daysAgo: number,
    count = 1,
  ): Alert => ({
    tenant,
    severity,
    kind,
    subject,
    message,
    detail: '',
    count,
    first_at: iso(NOW - daysAgo * DAY),
    last_at: iso(NOW - 40 * 60_000),
  });
  const alerts: Alert[] = [
    alert(
      CABINET,
      'warning',
      'credentials_refused',
      // Comme le serveur : l'identifiant du compte.
      '4',
      'Mot de passe IMAP refusé.',
      3,
      72,
    ),
    alert(
      CABINET,
      'warning',
      'size_mismatch',
      // L'archive « Messagerie actuelle », à confirmer depuis son détail.
      '1',
      '2 messages à une taille différente de celle annoncée.',
      2,
      2,
    ),
    alert(
      CABINET,
      'warning',
      'message_unparsed',
      'Messagerie actuelle',
      'Un message n’a pas pu être analysé.',
      19,
    ),
    alert(ATELIER, 'info', 'backlog', 'Atelier Démonstration', 'Indexation en retard de 12 messages.', 1),
  ];

  const holds: MockHold[] = [
    {
      id: 1,
      tenant: CABINET,
      account: 2,
      archive: null,
      reason: 'Contrôle fiscal 2023',
      created_at: iso(NOW - 90 * DAY),
    },
    {
      id: 2,
      tenant: CABINET,
      account: null,
      archive: 2,
      reason: 'Litige Régie des Tilleuls',
      created_at: iso(NOW - 400 * DAY),
      released_at: iso(NOW - 40 * DAY),
    },
  ];

  const kinds = [
    'login',
    'search',
    'message_read',
    'export',
    'sync_finished',
    'settings_changed',
    'hold_placed',
  ];
  const journal: (JournalEntry & { tenant: string })[] = [];
  for (const tenant of tenants) {
    for (let seq = 1; seq <= 120; seq += 1) {
      const who = pick(users.filter((u) => u.tenants.includes(tenant.id)));
      const kind = pick(kinds);
      const system = kind === 'sync_finished';
      journal.push({
        tenant: tenant.id,
        seq,
        at: iso(NOW - (121 - seq) * 7 * 3_600_000),
        kind,
        actor_kind: system ? 'system' : 'user',
        actor_id: system ? null : who.login,
        data: kind === 'search' ? { results: int(80) } : {},
        hash: `${(seq * 2654435761).toString(16).slice(0, 12).padStart(12, '0')}`,
      });
    }
  }

  const tokens: (ApiToken & { tenant: string })[] = [
    {
      id: 'tok-1',
      tenant: CABINET,
      name: 'Sauvegarde externe',
      role: 'auditor',
      accounts: [],
      suspended: false,
      created_by: 'admin',
      created_at: iso(NOW - 200 * DAY),
      last_used_at: iso(NOW - 2 * 3_600_000),
    },
    {
      id: 'tok-2',
      tenant: CABINET,
      name: 'Script de migration',
      role: 'admin',
      accounts: [],
      suspended: false,
      created_by: 'admin',
      created_at: iso(NOW - 320 * DAY),
      expires_at: iso(NOW - 250 * DAY),
      revoked_at: iso(NOW - 280 * DAY),
    },
  ];

  const syncRuns: (SyncRun & { archive: number })[] = archives.flatMap((a) =>
    Array.from({ length: 12 }, (_, i) => {
      const start = NOW - (i + 1) * 3_600_000;
      const refused = a.account === 4 && i < 6;
      return {
        archive: a.id,
        id: a.id * 100 - i,
        started_at: iso(start),
        finished_at: iso(start + 40_000),
        counters: {
          stored: refused ? 0 : int(6),
          deduplicated: int(2),
          present: 120 + int(500),
          failed: 0,
          size_mismatches: 0,
          bytes: refused ? 0 : int(900_000),
        },
        failure: refused ? { kind: 'credentials_refused', message: 'Mot de passe refusé.' } : null,
      };
    }),
  );

  const jobs: (Job & { tenant: string })[] = [
    {
      id: 3,
      tenant: CABINET,
      archive: 3,
      kind: 'import',
      state: 'done',
      detail: '60 messages importés',
      created_at: iso(NOW - 30 * DAY),
      updated_at: iso(NOW - 30 * DAY + 90_000),
    },
    {
      id: 2,
      tenant: CABINET,
      kind: 'export',
      state: 'failed',
      detail: 'Export MBOX',
      error: 'Espace disque insuffisant.',
      created_at: iso(NOW - 60 * DAY),
      updated_at: iso(NOW - 60 * DAY + 5_000),
    },
  ];

  const settings: Settings = {
    cors_origins: [],
    imap_allowed_networks: ['192.0.2.0/24'],
    mailbox_cleanup: true,
    max_concurrent_syncs: 4,
    max_message_bytes: 104_857_600,
    scrub_hour: 2,
    session_lifetime_hours: 12,
    sync_interval_secs: 900,
    timestamp_url: '',
    trusted_proxies: [],
    require_two_factor: 'off',
  };

  const retention = new Map(tenants.map((t) => [t.id, { years: 10, fiscal_end_month: 12 }]));

  return {
    tenants,
    accounts,
    archives,
    folders,
    messages,
    users,
    alerts,
    holds,
    journal,
    tokens,
    syncRuns,
    jobs,
    settings,
    retention,
  };
}
