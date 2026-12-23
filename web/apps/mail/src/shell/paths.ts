// Les adresses de la consultation, stables et partageables :
//   /t/<client>                                    l'arrivée : renvoie à la boîte de réception (arrival.ts)
//   /t/<client>/accounts/<compte>
//   /t/<client>/archives/<archive>
//   /t/<client>/archives/<archive>/folders/<dossier>
//   /t/<client>/search?q=…&from=…
// et le message ouvert dans `?m=`.

export type Scope =
  | { kind: 'home' }
  | { kind: 'account'; account: number }
  | { kind: 'archive'; archive: number }
  | { kind: 'folder'; archive: number; folder: number }
  | { kind: 'search' };

/** Ce qui affiche une liste : l'arrivée n'en est pas une, elle renvoie ailleurs. */
export type ListScope = Exclude<Scope, { kind: 'home' }>;

export function scopePath(tenant: string, scope: Scope): string {
  const base = `/t/${encodeURIComponent(tenant)}`;
  switch (scope.kind) {
    case 'home':
      return base;
    case 'account':
      return `${base}/accounts/${scope.account}`;
    case 'archive':
      return `${base}/archives/${scope.archive}`;
    case 'folder':
      return `${base}/archives/${scope.archive}/folders/${scope.folder}`;
    case 'search':
      return `${base}/search`;
  }
}

export function parsePath(pathname: string): { tenant: string; scope: Scope } | null {
  const [, t, tenant, kind, a, sub, f] = pathname.replace(/\/+$/, '').split('/');
  if (t !== 't' || !tenant) return null;
  const num = (v: string | undefined) => (v && /^\d+$/.test(v) ? Number(v) : null);
  const found = (scope: Scope) => ({ tenant: decodeURIComponent(tenant), scope });
  if (kind === undefined) return found({ kind: 'home' });
  if (kind === 'search') return found({ kind: 'search' });
  const id = num(a);
  if (id === null) return null;
  if (kind === 'accounts') return found({ kind: 'account', account: id });
  if (kind !== 'archives') return null;
  if (sub === undefined) return found({ kind: 'archive', archive: id });
  const folder = num(f);
  return sub === 'folders' && folder !== null ? found({ kind: 'folder', archive: id, folder }) : null;
}

export function href(path: string, params: Record<string, string | undefined> = {}): string {
  const query = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== '') query.set(k, v);
  const text = query.toString();
  return text ? `${path}?${text}` : path;
}
