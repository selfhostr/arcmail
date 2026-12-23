// « Rechercher » (la colonne, Ctrl K, /) amène au champ, même quand il n'est pas encore monté.
const EVENT = 'arcmail:search-focus';
let wanted = false;

export function focusSearch() {
  wanted = true;
  window.dispatchEvent(new Event(EVENT));
}

/** Prévient de la demande sans la prendre : de quoi faire revenir le champ. */
export function onSearchWanted(wake: () => void): () => void {
  window.addEventListener(EVENT, wake);
  return () => window.removeEventListener(EVENT, wake);
}

export function onSearchFocus(focus: () => void): () => void {
  const run = () => {
    wanted = false;
    focus();
  };
  if (wanted) run();
  window.addEventListener(EVENT, run);
  return () => window.removeEventListener(EVENT, run);
}

// « Recherche avancée » du ruban Outlook : ouvrir les filtres, même quand le champ n'est pas encore monté.
const FILTERS = 'arcmail:search-filters';
let filtersWanted = false;

export function openFilters() {
  filtersWanted = true;
  window.dispatchEvent(new Event(FILTERS));
}

export function onOpenFilters(open: () => void): () => void {
  const run = () => {
    filtersWanted = false;
    open();
  };
  if (filtersWanted) run();
  window.addEventListener(FILTERS, run);
  return () => window.removeEventListener(FILTERS, run);
}
