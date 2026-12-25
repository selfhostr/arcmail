// Ce que toute l'administration lit chez chaque client, et ce qui en demande une action : la pastille de la barre,
// les points de la liste des clients et la page Serveur disent la même chose parce qu'ils partent d'ici.
import { type Account, type Alert, type Archive, api, type Schemas, type Tenant, useMe } from '@arcmail/api';
import type { Tone } from '@arcmail/ui';
import { useQueries, useQuery } from '@tanstack/react-query';
import { archiveState, keys } from './screens/accounts/data.ts';
import { statsQuery, tenantsQuery } from './screens/tenants/api.ts';
import { rightsOn } from './shell/access.ts';

type ArchiveSync = Schemas['ArchiveSync'];

export type Client = {
  tenant: Tenant;
  rights: ReturnType<typeof rightsOn>;
  accounts: Account[] | undefined;
  archives: Archive[] | undefined;
  sync: ArchiveSync[] | undefined;
  alerts: Alert[] | undefined;
  stats: Schemas['Stats'] | undefined;
  statsFailed: boolean;
};

const busy = (sync: ArchiveSync[] | undefined) =>
  sync?.some((a) => a.sync.state === 'running' || a.sync.state === 'queued') ?? false;

/** Les clients visibles et ce qu'on lit chez chacun. */
export function useClients() {
  const me = useMe().data;
  const tenants = useQuery(tenantsQuery);
  const facts = me
    ? (tenants.data ?? [])
        .map((tenant) => ({ tenant, rights: rightsOn(me, tenant.id) }))
        // L'administrateur de l'instance les a tous ; les autres, ceux qu'ils administrent ou contrôlent.
        .filter((c) => c.rights.instance || c.rights.read)
    : [];
  const reads = (c: (typeof facts)[number]) => c.rights.read && !c.tenant.refused;
  const accounts = useQueries({
    queries: facts.map((c) => ({
      queryKey: keys.accounts(c.tenant.id),
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        api('get', '/api/v1/tenants/{tenant}/accounts', { path: { tenant: c.tenant.id }, signal }),
      enabled: reads(c),
    })),
  });
  const archives = useQueries({
    queries: facts.map((c) => ({
      queryKey: keys.archives(c.tenant.id),
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        api('get', '/api/v1/tenants/{tenant}/archives', { path: { tenant: c.tenant.id }, signal }),
      enabled: reads(c),
    })),
  });
  const sync = useQueries({
    queries: facts.map((c) => ({
      queryKey: keys.syncAll(c.tenant.id),
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        api('get', '/api/v1/tenants/{tenant}/sync', { path: { tenant: c.tenant.id }, signal }),
      enabled: reads(c),
      refetchInterval: (q: { state: { data?: ArchiveSync[] } }) => (busy(q.state.data) ? 5000 : 60_000),
    })),
  });
  const alerts = useQueries({
    queries: facts.map((c) => ({
      queryKey: keys.alerts(c.tenant.id),
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        api('get', '/api/v1/tenants/{tenant}/alerts', { path: { tenant: c.tenant.id }, signal }),
      enabled: (c.rights.read || c.rights.instance) && !c.tenant.refused,
      refetchInterval: 60_000,
    })),
  });
  const stats = useQueries({
    queries: facts.map((c) => ({ ...statsQuery(c.tenant.id), enabled: reads(c), refetchInterval: 60_000 })),
  });

  const clients: Client[] = facts.map((c, i) => ({
    ...c,
    accounts: accounts[i]?.data,
    archives: archives[i]?.data,
    sync: sync[i]?.data,
    alerts: alerts[i]?.data,
    stats: stats[i]?.data,
    statsFailed: stats[i]?.isError ?? false,
  }));
  const reading = [...accounts, ...archives, ...sync, ...alerts];
  return {
    clients,
    query: tenants,
    pending: tenants.isPending || reading.some((q) => q.isLoading),
    failed: tenants.isError || reading.some((q) => q.isError),
    retry: () => {
      for (const q of [tenants, ...reading]) if (q.isError) void q.refetch();
    },
  };
}

export type Target =
  | { kind: 'open'; to: string; search?: Record<string, unknown> }
  | { kind: 'retry'; tenant: string; archive: number }
  | { kind: 'clock'; tenant: string }
  | { kind: 'backup' }
  | { kind: 'resume' }
  | { kind: 'access' }
  | { kind: 'detail'; alert: Alert; title: string }
  | { kind: 'rules'; tenant: Tenant };

export type Item = {
  id: string;
  tone: Extract<Tone, 'bad' | 'warn' | 'muted'>;
  title: string;
  detail?: string | undefined;
  tenant?: string | undefined;
  action: { text: string; target: Target };
};

const order = { bad: 0, warn: 1, muted: 2 };

const s = {
  refusedClient: 'Client refusé',
  refused: 'Mot de passe refusé',
  failures: (n: number) => (n > 1 ? `${n} mails n’ont pas pu être copiés` : '1 mail n’a pas pu être copié'),
  rules: 'Suppressions à confirmer après une restauration',
  clock: 'Heure du serveur à confirmer',
  at: (what: string, tenant: string) => `${what}, chez ${tenant}`,
  fix: 'Corriger',
  see: 'Voir',
  retry: 'Réessayer',
  confirm: 'Confirmer',
  open: 'Ouvrir',
  again: 'Relancer',
  resume: 'Décider',
  review: 'Vérifier',
};

/** Les titres des lignes, au vocabulaire de l'écran. Un genre inconnu garde le texte du serveur. */
const titles: Record<string, (count: number) => string> = {
  expiry_held: () => 'Suppression des vieux mails suspendue',
  cleanup_held: () => 'Nettoyage du serveur mail suspendu',
  mail_server_rewound: () => 'Le serveur mail semble avoir été remis à une sauvegarde',
  cleanup_failed: () => 'Le nettoyage du serveur mail a échoué',
  message_damaged: () => 'Un mail archivé ne se relit plus à l’identique',
  backup_held: () => 'Sauvegardes arrêtées',
  access_restored: () => 'Accès revenus avec la restauration',
  message_unparsed: () => 'Un mail est introuvable par la recherche',
  size_mismatch: (n) =>
    n > 1 ? `${n} mails peut-être abîmés par le serveur mail` : '1 mail peut-être abîmé par le serveur mail',
};

const plain = (text: string) => text.replace(/\.$/, '');
const titleOf = (alert: Alert) => titles[alert.kind]?.(alert.count) ?? plain(alert.message);

/** Le geste d'une alerte : chaque ligne en a un. */
function targetOf(alert: Alert, tenant: string | undefined): Item['action'] {
  const kind = alert.kind;
  const open = (to: string, search?: Record<string, unknown>, text = s.see) => ({
    text,
    target: { kind: 'open' as const, to, ...(search ? { search } : {}) },
  });
  const detail = { text: s.see, target: { kind: 'detail' as const, alert, title: titleOf(alert) } };
  if (kind === 'backup_not_configured' || (kind === 'disk_low' && alert.subject === 'backup')) {
    return open('/settings', undefined, s.open);
  }
  if (kind === 'backup_held') return { text: s.resume, target: { kind: 'resume' } };
  if (kind === 'access_restored') return { text: s.review, target: { kind: 'access' } };
  if (kind === 'backup_failed' || kind === 'backup_late') {
    return { text: s.again, target: { kind: 'backup' } };
  }
  if (kind === 'message_unparsed' || !tenant) return detail;
  const client = `/clients/${tenant}`;
  // Le sujet est la boîte : sa fenêtre de nettoyage dit pourquoi et comment reprendre.
  if (kind === 'expiry_held') return open(client, { expiry: 1 });
  if (kind.startsWith('cleanup')) return open(client, { cleanup: Number(alert.subject) });
  if (kind === 'size_mismatch') return open(client, { archive: Number(alert.subject) });
  if (kind.startsWith('tenant')) return open(client);
  if (/^(pack|message_damaged|journal|database|anchor|maintenance)/.test(kind)) {
    return open(client, { view: 'checks' });
  }
  return detail;
}

const toneOf = (severity: string): Item['tone'] =>
  severity === 'critical' ? 'bad' : severity === 'warning' ? 'warn' : 'muted';

/** Ce qui demande une action chez un client. */
function clientItems(c: Client): Item[] {
  const id = c.tenant.id;
  const name = c.tenant.name;
  const items: Item[] = [];
  if (c.tenant.refused) {
    return [
      {
        id: `refused-client-${id}`,
        tone: 'bad',
        title: s.refusedClient,
        detail: s.at(c.tenant.refused, name),
        tenant: id,
        action: { text: s.see, target: { kind: 'open', to: `/clients/${id}` } },
      },
    ];
  }
  if (c.tenant.rules_unconfirmed) {
    items.push({
      id: `rules-${id}`,
      tone: 'warn',
      title: s.rules,
      detail: name,
      tenant: id,
      action: { text: s.confirm, target: { kind: 'rules', tenant: c.tenant } },
    });
  }
  const boxOf = (archive: Archive) => c.accounts?.find((a) => a.id === archive.account);
  for (const archive of c.archives ?? []) {
    const entry = c.sync?.find((x) => x.archive === archive.id);
    const box = boxOf(archive);
    const where = s.at(box?.name ?? archive.name, name);
    const state = archiveState(archive, entry?.sync);
    // Le mot de passe refusé est dit une fois, par sa boîte.
    if (entry?.sync.state === 'idle' && (state.tone === 'bad' || state.tone === 'warn')) {
      items.push({
        id: `sync-${id}-${archive.id}`,
        tone: state.tone,
        title: plain(state.detail ?? state.label),
        detail: where,
        tenant: id,
        action: c.rights.manage
          ? { text: s.retry, target: { kind: 'retry', tenant: id, archive: archive.id } }
          : { text: s.see, target: { kind: 'open', to: `/clients/${id}`, search: { archive: archive.id } } },
      });
    }
    if (entry?.failures) {
      items.push({
        id: `failures-${id}-${archive.id}`,
        tone: 'warn',
        title: s.failures(entry.failures),
        detail: where,
        tenant: id,
        action: {
          text: s.see,
          target: { kind: 'open', to: `/clients/${id}`, search: { archive: archive.id } },
        },
      });
    }
  }
  for (const box of c.accounts ?? []) {
    if (!box.credentials_refused) continue;
    items.push({
      id: `credentials-${id}-${box.id}`,
      tone: 'bad',
      title: s.refused,
      detail: s.at(box.name, name),
      tenant: id,
      action: c.rights.manage
        ? { text: s.fix, target: { kind: 'open', to: `/clients/${id}`, search: { fix: box.id } } }
        : { text: s.see, target: { kind: 'open', to: `/clients/${id}` } },
    });
  }
  return items;
}

const fromAlert = (alert: Alert, tenant: string | undefined, name: string | undefined): Item => ({
  id: `alert-${tenant ?? ''}-${alert.kind}-${alert.subject}`,
  tone: toneOf(alert.severity),
  title: titleOf(alert),
  detail: [alert.detail, name].filter(Boolean).join(', ') || undefined,
  tenant,
  action: targetOf(alert, tenant),
});

/** Ce qui est déjà dit par les boîtes, l'heure et les règles. */
const SAID = ['credentials_refused', 'clock_unconfirmed', 'rules_unconfirmed'];
/** Ce qui se règle seul (l'indexation qui rattrape) : la Place le montre, il n'y a rien à faire. */
const PASSIVE = ['backlog'];

export function useAttention() {
  const me = useMe().data;
  const instance = me?.instance_admin ?? false;
  const all = useClients();
  const alerts = useQuery({
    queryKey: ['instance', 'alerts'],
    queryFn: ({ signal }) => api('get', '/api/v1/alerts', { signal }),
    enabled: instance,
    refetchInterval: 60_000,
  });
  const clocks = useQuery({
    queryKey: ['admin', 'clocks'],
    queryFn: ({ signal }) => api('get', '/api/v1/clock', { signal }),
    enabled: instance,
    refetchInterval: 60_000,
  });
  const items = all.clients.flatMap(clientItems);
  const seen = new Set<string>();
  for (const a of alerts.data ?? []) {
    if (SAID.includes(a.kind) || PASSIVE.includes(a.kind)) continue;
    seen.add(`${a.kind}-${a.subject}`);
    const tenant = a.tenant ?? undefined;
    items.push(fromAlert(a, tenant, all.clients.find((c) => c.tenant.id === tenant)?.tenant.name));
  }
  for (const c of all.clients) {
    for (const a of c.alerts ?? []) {
      if (SAID.includes(a.kind) || PASSIVE.includes(a.kind) || seen.has(`${a.kind}-${a.subject}`)) continue;
      items.push(fromAlert(a, c.tenant.id, c.tenant.name));
    }
  }
  for (const c of clocks.data ?? []) {
    if (!c.clock || c.clock.status === 'sound') continue;
    items.push({
      id: `clock-${c.tenant}`,
      tone: 'warn',
      title: s.clock,
      detail: c.name,
      tenant: c.tenant,
      action: { text: s.confirm, target: { kind: 'clock', tenant: c.tenant } },
    });
  }
  items.sort((a, b) => order[a.tone] - order[b.tone]);
  const extra = [alerts, clocks];
  return {
    items,
    clients: all.clients,
    query: all.query,
    pending: all.pending || extra.some((q) => q.isLoading),
    failed: all.failed || extra.some((q) => q.isError),
    retry: () => {
      all.retry();
      for (const q of extra) if (q.isError) void q.refetch();
    },
  };
}
