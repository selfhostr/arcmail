// Le champ de la liste (« Rechercher, Ctrl K »), repris de Plimail, avec les filtres dessous. La frappe cherche
// après une pause, Entrée tout de suite, Échap ferme les filtres puis vide le champ. L'adresse fait foi : le champ
// la suit quand elle change ailleurs.
import { cx, IconClose, IconSearch } from '@arcmail/ui';
import { useEffect, useEffectEvent, useId, useRef, useState } from 'react';
import { Button } from 'react-aria-components';
import { IconFilters } from '../list/icons.tsx';
import s from '../list/MailScreen.module.css';
import { FilterPanel } from './FilterPanel.tsx';
import { onOpenFilters, onSearchFocus } from './focus.ts';
import { activeCount, emptyFilters, type Filters } from './params.ts';
import f from './Search.module.css';
import { t } from './strings.ts';

export const PAUSE = 350;

export function SearchBox({
  tenant,
  filters,
  onSearch,
}: {
  tenant: string;
  filters: Filters;
  onSearch: (next: Filters) => void;
}) {
  const [draft, setDraft] = useState(filters);
  // Ce que ce champ a envoyé en dernier : revenu par l'adresse, ce n'est pas une nouvelle, et il ne doit pas
  // écraser ce qui a été tapé depuis.
  const sent = useRef(JSON.stringify(filters));
  const incoming = JSON.stringify(filters);
  const [panel, setPanel] = useState(false);
  const panelId = useId();
  const box = useRef<HTMLElement>(null);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (incoming === sent.current) return;
    sent.current = incoming;
    setDraft(JSON.parse(incoming) as Filters);
  }, [incoming]);
  useEffect(
    () =>
      onSearchFocus(() => {
        input.current?.focus();
        input.current?.select();
      }),
    [],
  );
  useEffect(() => onOpenFilters(() => setPanel(true)), []);
  const send = useEffectEvent((next: Filters) => {
    const clean = { ...next, q: next.q.trim() };
    const text = JSON.stringify(clean);
    if (text === sent.current) return;
    sent.current = text;
    onSearch(clean);
  });
  // Seule une saisie attend : un choix part tout de suite.
  const [typed, setTyped] = useState(0);
  useEffect(() => {
    if (!typed) return;
    const timer = setTimeout(() => send(draft), PAUSE);
    return () => clearTimeout(timer);
  }, [typed, draft]);
  useEffect(() => {
    if (!panel) return;
    const away = (e: MouseEvent) => {
      if (e.target instanceof Node && !box.current?.contains(e.target)) setPanel(false);
    };
    document.addEventListener('mousedown', away);
    return () => document.removeEventListener('mousedown', away);
  }, [panel]);

  const change = (next: Filters, commit: boolean) => {
    setDraft(next);
    if (commit) {
      setTyped(0);
      send(next);
    } else setTyped((n) => n + 1);
  };
  const count = activeCount(draft);
  return (
    <search
      ref={box}
      className={cx(s.search, f.bar)}
      onKeyDown={(e) => {
        if (e.key === 'Escape' && panel) {
          e.preventDefault();
          e.stopPropagation();
          setPanel(false);
          input.current?.focus();
        }
      }}
    >
      <IconSearch />
      <input
        ref={input}
        type="search"
        className={s.searchInput}
        aria-label={t.search}
        aria-keyshortcuts="Control+K Meta+K /"
        placeholder={t.search}
        value={draft.q}
        autoComplete="off"
        spellCheck={false}
        onChange={(e) => change({ ...draft, q: e.target.value }, false)}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            change(draft, true);
          } else if (e.key === 'Escape' && !panel) {
            e.preventDefault();
            if (draft.q) change({ ...draft, q: '' }, true);
            else input.current?.blur();
          }
        }}
      />
      {draft.q ? (
        <Button
          className={s.searchClear}
          aria-label={t.clear}
          onPress={() => change({ ...draft, q: '' }, true)}
        >
          <IconClose size="sm" />
        </Button>
      ) : (
        <span className={s.searchKey}>{t.shortcut}</span>
      )}
      <Button
        className={f.toggle}
        aria-label={count > 0 ? t.openFiltersCount(count) : t.openFilters}
        aria-expanded={panel}
        aria-controls={panel ? panelId : undefined}
        onPress={() => setPanel((o) => !o)}
      >
        <IconFilters />
        {count > 0 && (
          <span className={f.count} aria-hidden="true">
            {count}
          </span>
        )}
      </Button>
      {panel && (
        <div id={panelId}>
          <FilterPanel
            tenant={tenant}
            filters={draft}
            onChange={change}
            onApply={() => {
              setPanel(false);
              change(draft, true);
            }}
            onClose={() => setPanel(false)}
            onReset={() => change({ ...emptyFilters, q: draft.q }, true)}
          />
        </div>
      )}
    </search>
  );
}
