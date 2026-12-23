// La liste (d'un client, d'un compte, d'une archive, d'un dossier ou d'une recherche) et la lecture. L'adresse dit
// la liste et le message ouvert (`?m=`) ; le curseur et la sélection restent ici. L'écran reste monté d'une liste à
// l'autre : le champ de recherche garde le clavier.
import { errorMessage, useMe } from '@arcmail/api';
import { EmptyState, IconMail, IconSearch } from '@arcmail/ui';
import { useTitle } from '@arcmail/ui/app';
import { useQuery } from '@tanstack/react-query';
import { useRouter, useRouterState } from '@tanstack/react-router';
import { useEffect, useEffectEvent, useMemo, useRef, useState } from 'react';
import { accountsQuery, archivesQuery, foldersQuery } from '../../shell/data.ts';
import { folderName, folderRole } from '../../shell/folders.ts';
import { href, type ListScope, parsePath, scopePath } from '../../shell/paths.ts';
import { rememberTenant } from '../../shell/tenant.ts';
import { ReadingPane } from '../read/ReadingPane.tsx';
import { focusSearch, onSearchWanted } from '../search/focus.ts';
import { HighlightTerms } from '../search/highlight.tsx';
import {
  type Filters,
  filterParams,
  isEmpty,
  type Params,
  parseFilters,
  sortOf,
  termsOf,
  toRequest,
} from '../search/params.ts';
import { ResultsBar } from '../search/ResultsBar.tsx';
import { SearchBox } from '../search/SearchBox.tsx';
import { t as ts } from '../search/strings.ts';
import { Arrival } from './Arrival.tsx';
import { BulkBar } from './BulkBar.tsx';
import { downloadEml, type ExportFormat, startExport } from './export.ts';
import { listItems } from './items.ts';
import { listTarget, typingIn, useShortcuts } from './keyboard.ts';
import { ListResizer } from './ListResizer.tsx';
import { useListWidth } from './listWidth.ts';
import s from './MailScreen.module.css';
import { MessageList, type PickMode, type RowContext } from './MessageList.tsx';
import { type Row, useList } from './queries.ts';
import { emptySelection, extend, extendTo, only, type Selection, toggle } from './selection.ts';
import { t } from './strings.ts';

/** Le temps qu'une touche se repose avant que le message s'ouvre. */
const LIST_OPEN_MS = 150;

/** L'heure, avancée chaque minute pour que « Aujourd'hui » et « Hier » restent justes. */
function useNow(): Date {
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    const timer = setInterval(() => setNow(new Date()), 60_000);
    return () => clearInterval(timer);
  }, []);
  return now;
}

export function MailScreen() {
  const pathname = useRouterState({ select: (st) => st.location.pathname });
  const params = useRouterState({ select: (st) => st.location.search as Params });
  const found = parsePath(pathname);
  const me = useMe().data;
  if (!found) return null;
  // Un client qu'on ne voit pas : le serveur répondrait 404 à tout.
  if (me && !me.tenants.some((x) => x.id === found.tenant)) {
    return (
      <div className={s.readingEmpty}>
        <EmptyState level={1} icon={<IconMail />} title={t.listError} />
      </div>
    );
  }
  const { tenant, scope } = found;
  if (scope.kind === 'home') return <Arrival key={tenant} tenant={tenant} message={params.m} />;
  return <Mail key={tenant} tenant={tenant} scope={scope} params={params} />;
}

function Mail({ tenant, scope, params }: { tenant: string; scope: ListScope; params: Params }) {
  const router = useRouter();
  const now = useNow();
  const [listWidth, setListWidth] = useListWidth();
  const searching = scope.kind === 'search';
  const filters = parseFilters(searching ? params : {});
  const openId = params.m && /^\d+$/.test(params.m) ? Number(params.m) : null;
  const path = scopePath(tenant, scope);
  const listParams = searching ? filterParams(filters) : {};
  const listKey = href(path, listParams);
  useEffect(() => rememberTenant(tenant), [tenant]);

  const accounts = useQuery(accountsQuery(tenant)).data;
  const archives = useQuery(archivesQuery(tenant)).data;
  const shownArchive = scope.kind === 'archive' || scope.kind === 'folder' ? scope.archive : null;
  const folders = useQuery({
    ...foldersQuery(tenant, shownArchive ?? 0),
    enabled: shownArchive !== null,
  }).data;
  const folder = scope.kind === 'folder' ? folders?.find((f) => f.id === scope.folder) : undefined;
  const archive = archives?.find((a) => a.id === shownArchive);
  const account = accounts?.find(
    (a) => a.id === (scope.kind === 'account' ? scope.account : archive?.account),
  );
  const title =
    scope.kind === 'search'
      ? ts.search
      : scope.kind === 'folder'
        ? folder
          ? folderName(folder.path)
          : ''
        : scope.kind === 'account'
          ? (account?.name ?? '')
          : (archive?.name ?? '');
  useTitle(title || 'Archives');

  const list = useList(tenant, scope, filters);
  const rows = useMemo(() => list.data?.pages.flatMap((p) => p.rows) ?? [], [list.data]);
  const days = !searching || sortOf(filters) !== 'relevance';
  const today = now.toDateString();
  const items = useMemo(() => listItems(rows, new Date(today), { days }), [rows, today, days]);
  const order = useMemo(() => items.flatMap((i) => (i.kind === 'row' ? [i.row] : [])), [items]);
  const keys = useMemo(() => order.map((r) => r.key), [order]);

  const [cursorKey, setCursorKey] = useState<string>();
  const [focusRequest, setFocusRequest] = useState(0);
  const [selection, setSelection] = useState<Selection>(emptySelection);
  // Une autre liste : rien n'y reste coché.
  const [selectionOf, setSelectionOf] = useState(listKey);
  if (selectionOf !== listKey) {
    setSelectionOf(listKey);
    setSelection(emptySelection);
    setCursorKey(undefined);
  }
  const selected = order.filter((r) => selection.ids.has(r.key));
  const rowByKey = (key: string | undefined) => (key ? order.find((r) => r.key === key) : undefined);
  /** La ligne du message ouvert. */
  const openRow = () => order.find((r) => r.id === openId);

  const terms = useMemo(() => (searching ? termsOf(parseFilters(params)) : []), [searching, params]);
  const own = useMemo(() => new Set((accounts ?? []).map((a) => a.address.toLowerCase())), [accounts]);
  // Le compte d'une ligne n'est dit que là où plusieurs se mêlent : les résultats d'une recherche.
  const mixed = searching && (accounts?.length ?? 0) > 1;
  const sentFolder = !!folder && ['sent', 'drafts'].includes(folderRole(folder.path));
  const context = (row: Row): RowContext => {
    const of = mixed
      ? accounts?.find((a) => a.id === archives?.find((x) => x.id === row.archive)?.account)
      : undefined;
    return {
      own,
      sent: sentFolder,
      account: of?.name,
    };
  };

  const openTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(openTimer.current), []);
  const hrefFor = (id: number) => href(path, { ...listParams, m: String(id) });
  const openMessage = (id: number, replace = false) => {
    clearTimeout(openTimer.current);
    if (replace) router.history.replace(hrefFor(id));
    else router.history.push(hrefFor(id));
  };
  const closeMessage = () => {
    clearTimeout(openTimer.current);
    // Le focus revient à la ligne du message : le volet qui l'avait disparaît.
    moveCursor(openRow());
    router.history.push(listKey);
  };

  // La recherche porte sur tous les comptes ; vider le champ ramène à la liste quittée.
  const before = useRef<string>(undefined);
  const boxFilters: Filters = searching ? filters : parseFilters({});
  if (!searching) before.current = path;
  const search = (next: Filters) => {
    // Des filtres restés ceux d'avant la recherche ne la lancent pas.
    if (!searching && !next.q && JSON.stringify(next) === JSON.stringify(boxFilters)) return;
    // Plus de mots ni de filtre : on revient à la liste d'où la recherche est partie.
    if (searching && before.current && isEmpty(next)) return router.history.push(before.current);
    const to = href(scopePath(tenant, { kind: 'search' }), filterParams(next));
    if (searching) router.history.replace(to);
    else router.history.push(to);
  };

  const moveCursor = (row: Row | undefined) => {
    if (!row) return;
    setCursorKey(row.key);
    setFocusRequest((n) => n + 1);
  };

  const pick = (row: Row, mode: PickMode) => {
    setSelection((sel) => {
      // Rien d'ancré : la plage part du message ouvert.
      const open = openRow();
      const from = sel.anchor === undefined && open ? { ...sel, anchor: open.key } : sel;
      return mode === 'toggle' ? toggle(from, row.key) : extend(from, keys, row.key, mode === 'rangeAdd');
    });
  };

  // Le curseur d'avant que le focus ne l'ait rejoint, pour une touche tenue.
  const ahead = useRef<{ key: string; at: number }>(undefined);
  const onListKey = (key: string, from: string | undefined, page: number, extending: boolean) => {
    const last = ahead.current;
    const here = last && Date.now() - last.at < 400 ? last.key : (from ?? cursorKey);
    const to = order[listTarget(key, here ? keys.indexOf(here) : -1, keys.length, page) ?? -1];
    if (!to) return;
    clearTimeout(openTimer.current);
    ahead.current = { key: to.key, at: Date.now() };
    moveCursor(to);
    if (extending) {
      setSelection((sel) => extendTo(sel, keys, here ?? to.key, to.key));
      return;
    }
    setSelection(only(to.key));
    if (to.id !== openId) openTimer.current = setTimeout(() => openMessage(to.id, true), LIST_OPEN_MS);
  };

  const paneRef = useRef<HTMLElement>(null);
  useShortcuts((shortcut) => {
    const index = cursorKey ? keys.indexOf(cursorKey) : -1;
    switch (shortcut) {
      case 'next':
        moveCursor(order[index < 0 ? 0 : Math.min(index + 1, order.length - 1)]);
        return;
      case 'previous':
        moveCursor(order[index < 0 ? 0 : Math.max(index - 1, 0)]);
        return;
      case 'open': {
        const row = rowByKey(cursorKey);
        if (!row) return false;
        setSelection(only(row.key));
        openMessage(row.id);
        return;
      }
      case 'select': {
        const row = rowByKey(cursorKey) ?? openRow();
        if (!row) return false;
        pick(row, 'toggle');
        return;
      }
      case 'clear': {
        if (selected.length > 0) return void setSelection(emptySelection);
        // Depuis le message, Échap ramène à sa ligne ; le message reste ouvert à côté.
        const inList = paneRef.current?.contains(document.activeElement);
        const row = openRow();
        if (row && !inList) return void moveCursor(row);
        return false;
      }
      case 'back':
        if (openId === null) return false;
        closeMessage();
        return;
      case 'search':
        setSelection(emptySelection);
        focusSearch();
        return;
    }
  });

  // Ctrl ou ⌘ A dans la liste coche les lignes chargées ; ailleurs, il garde son sens.
  const selectAll = useEffectEvent((e: KeyboardEvent) => {
    if (e.defaultPrevented || typingIn(e.target)) return;
    if (!(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey || e.key.toLowerCase() !== 'a') return;
    if (!(e.target instanceof Node) || !paneRef.current?.contains(e.target)) return;
    e.preventDefault();
    setSelection({ ids: new Set(keys), anchor: keys[0] });
  });
  // « Rechercher » pendant une sélection : la barre rend sa place au champ.
  useEffect(() => onSearchWanted(() => setSelection(emptySelection)), []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => selectAll(e);
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, []);

  const exportSelection = (format: ExportFormat) => {
    const ids = [...new Set(selected.map((r) => r.id))];
    if (format === 'eml' && ids.length === 1) return downloadEml(tenant, ids[0] as number);
    void startExport({
      tenant,
      label: t.exporting.selection(ids.length),
      body: { format, messages: ids },
    });
  };
  const exportResults = (format: ExportFormat) => {
    const { limit, cursor, ...request } = toRequest(filters, null, 0);
    void startExport({
      tenant,
      label: ts.resultsLabel,
      body: { format, search: request as typeof request & { limit: number; cursor: null } },
    });
  };

  const first = list.data?.pages[0];
  const prompt = searching && isEmpty(filters);
  return (
    <HighlightTerms terms={terms}>
      <div className={s.screen}>
        <h1 className="sr-only">{title}</h1>
        <section ref={paneRef} aria-label={t.list} className={s.listPane} style={{ width: listWidth }}>
          <div className={s.searchWrap}>
            {selected.length > 0 ? (
              <BulkBar
                count={selected.length}
                tenant={tenant}
                ids={[...new Set(selected.map((r) => r.id))]}
                onClear={() => setSelection(emptySelection)}
                onExport={exportSelection}
              />
            ) : (
              <SearchBox tenant={tenant} filters={boxFilters} onSearch={search} />
            )}
          </div>
          {searching && !prompt && !list.isError && (
            <ResultsBar
              total={first?.total ?? null}
              warning={first && !first.complete ? (first.warning ?? ts.incomplete) : null}
              sort={sortOf(filters)}
              onSort={(sort) => search({ ...filters, sort })}
              onExport={exportResults}
            />
          )}
          {prompt ? (
            <EmptyState level={2} icon={<IconSearch />} title={ts.prompt} description={ts.promptHint} />
          ) : (
            <MessageList
              key={listKey}
              items={items}
              status={list.status}
              errorText={`${searching ? ts.error : t.listError} ${list.error ? errorMessage(list.error) : ''}`}
              onRetry={() => void list.refetch()}
              empty={
                searching
                  ? { title: ts.noResults, hint: ts.noResultsHint }
                  : { title: t.empty, hint: scope.kind === 'folder' ? t.emptyHint : t.emptyHintAll }
              }
              hasNextPage={list.hasNextPage}
              isFetchingNextPage={list.isFetchingNextPage}
              nextPageError={list.isFetchNextPageError}
              fetchNextPage={() => void list.fetchNextPage()}
              openId={openId}
              cursorKey={cursorKey}
              focusRequest={focusRequest}
              checked={selection.ids}
              context={context}
              hrefFor={hrefFor}
              onOpen={(row) => {
                setSelection(only(row.key));
                openMessage(row.id);
              }}
              onCursor={setCursorKey}
              onPick={pick}
              onListKey={onListKey}
              now={now}
            />
          )}
        </section>
        <ListResizer width={listWidth} onChange={setListWidth} />
        {/* Sans nom de région : le volet de lecture porte le sien. */}
        <div className={s.reading}>
          {openId === null ? (
            <EmptyState
              level={2}
              className={s.readingEmpty}
              icon={<IconMail />}
              title={t.noneOpen}
              description={t.noneOpenHint}
            />
          ) : (
            <ReadingPane key={openId} tenant={tenant} message={openId} terms={terms} onClose={closeMessage} />
          )}
        </div>
      </div>
    </HighlightTerms>
  );
}
