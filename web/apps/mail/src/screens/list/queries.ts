// Les pages de la liste et de la recherche, ramenées à une même ligne.
import { api, type EmailAddress, type MessageSummary, type SearchHit } from '@arcmail/api';
import { type InfiniteData, useInfiniteQuery } from '@tanstack/react-query';
import type { ListScope } from '../../shell/paths.ts';
import { type Filters, isEmpty, toRequest } from '../search/params.ts';

export const PAGE = 100;
/** Chaque résultat fait relire son corps pour l'extrait : la moitié d'une page de liste. */
export const SEARCH_PAGE = 50;

export type Row = {
  /** La présence dans la liste : un message rangé à deux endroits y est deux fois. */
  key: string;
  id: number;
  date: string;
  subject: string;
  from: EmailAddress[];
  to: EmailAddress[] | undefined;
  archive: number | undefined;
  folder: number | undefined;
  flags: readonly string[];
  attachments: boolean;
  excerpt: NonNullable<SearchHit['excerpt']> | null;
};

export type Page = {
  rows: Row[];
  next: string | null;
  /** Recherche seulement. */
  total: number | null;
  warning: string | null;
  complete: boolean;
};

export function summaryRow(m: MessageSummary): Row {
  return {
    key: String(m.instance),
    id: m.id,
    date: m.date,
    subject: m.subject,
    from: m.from,
    to: m.to,
    archive: m.archive,
    folder: m.folder,
    flags: m.flags,
    attachments: m.has_attachments,
    excerpt: null,
  };
}

export async function fetchMessages(
  tenant: string,
  scope: Exclude<ListScope, { kind: 'search' }>,
  cursor: string | null,
  signal: AbortSignal,
): Promise<Page> {
  const query = { limit: PAGE, ...(cursor ? { cursor } : {}) };
  const listed =
    scope.kind === 'account'
      ? await api('get', '/api/v1/tenants/{tenant}/messages', {
          path: { tenant },
          query: { ...query, account: scope.account },
          signal,
        })
      : await api('get', '/api/v1/tenants/{tenant}/archives/{archive}/messages', {
          path: { tenant, archive: scope.archive },
          query: { ...query, ...(scope.kind === 'folder' ? { folder: scope.folder } : {}) },
          signal,
        });
  return {
    rows: listed.items.map(summaryRow),
    next: listed.next ?? null,
    total: null,
    warning: null,
    complete: true,
  };
}

export async function fetchResults(
  tenant: string,
  filters: Filters,
  cursor: string | null,
  signal: AbortSignal,
): Promise<Page> {
  const found = await api('post', '/api/v1/tenants/{tenant}/search', {
    path: { tenant },
    body: toRequest(filters, cursor, SEARCH_PAGE),
    signal,
  });
  return {
    rows: found.hits.map((hit) => {
      // Un message rangé à plusieurs endroits : celui que les filtres ont demandé.
      const at =
        hit.instances.find(
          (i) =>
            (!filters.folder || i.folder === filters.folder) &&
            (!filters.archive || i.archive === filters.archive),
        ) ?? hit.instances[0];
      return {
        key: String(hit.id),
        id: hit.id,
        date: hit.date,
        subject: hit.subject,
        from: hit.from,
        to: (hit as { to?: EmailAddress[] }).to,
        archive: at?.archive,
        folder: at?.folder,
        flags: at?.flags ?? [],
        attachments: hit.has_attachments,
        excerpt: hit.excerpt ?? null,
      };
    }),
    next: found.next ?? null,
    total: found.total,
    warning: found.warning ?? null,
    complete: found.complete,
  };
}

/** La liste affichée, page après page par le curseur. */
export function useList(tenant: string, scope: ListScope, filters: Filters) {
  const searching = scope.kind === 'search';
  return useInfiniteQuery({
    queryKey: searching ? ['search', tenant, filters] : ['messages', tenant, scope],
    queryFn: ({ pageParam, signal }) =>
      scope.kind === 'search'
        ? fetchResults(tenant, filters, pageParam, signal)
        : fetchMessages(tenant, scope, pageParam, signal),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next,
    enabled: !searching || !isEmpty(filters),
    // Loin dans la liste, tout relire coûterait autant de requêtes que de pages lues.
    staleTime: (query) =>
      ((query.state.data as InfiniteData<Page> | undefined)?.pages.length ?? 0) > 3
        ? Number.POSITIVE_INFINITY
        : 30_000,
  });
}
