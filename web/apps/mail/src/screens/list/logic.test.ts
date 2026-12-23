import { describe, expect, it } from 'vitest';
import { parseSearch, stringifySearch } from '../../router.tsx';
import { folderName, folderRole, folderTree } from '../../shell/folders.ts';
import { href, parsePath, type Scope, scopePath } from '../../shell/paths.ts';
import { emptyFilters, filterParams, parseFilters, sortOf, termsOf, toRequest } from '../search/params.ts';
import { groupLabel, rowPeople, rowTime } from './format.ts';
import { listItems } from './items.ts';
import { listTarget, shortcutOf } from './keyboard.ts';
import type { Row } from './queries.ts';
import { emptySelection, extend, extendTo, only, toggle } from './selection.ts';

const key = (k: string, more: Partial<KeyboardEvent> = {}) =>
  ({
    key: k,
    ctrlKey: false,
    metaKey: false,
    altKey: false,
    defaultPrevented: false,
    isComposing: false,
    target: null,
    ...more,
  }) as KeyboardEvent;

describe('adresses', () => {
  const scopes: Scope[] = [
    { kind: 'home' },
    { kind: 'account', account: 3 },
    { kind: 'archive', archive: 2 },
    { kind: 'folder', archive: 2, folder: 17 },
    { kind: 'search' },
  ];
  it('se relisent comme elles s’écrivent', () => {
    for (const scope of scopes) expect(parsePath(scopePath('t-1', scope))).toEqual({ tenant: 't-1', scope });
  });
  it('refuse ce qui n’est pas une adresse de liste', () => {
    for (const p of ['/', '/login', '/t/x/accounts/abc', '/t/x/archives/1/folders/', '/t/x/autre/1'])
      expect(parsePath(p)).toBeNull();
  });
  it('porte le message ouvert et la recherche en texte simple', () => {
    const url = href('/t/x/search', { q: 'facture "mars 2026"', m: '12' });
    expect(parseSearch(url.slice(url.indexOf('?')))).toEqual({ q: 'facture "mars 2026"', m: '12' });
    expect(stringifySearch({ m: '12', q: '' })).toBe('?m=12');
  });
});

describe('recherche', () => {
  it('passe de l’adresse à la requête', () => {
    const f = parseFilters({
      q: 'devis',
      from: 'sophie',
      after: '2026-01-01',
      att: '1',
      kind: 'pdf',
      min: '1.5',
      account: '2',
      folder: 'x',
    });
    expect(parseFilters(filterParams(f))).toEqual(f);
    expect(toRequest(f, '100', 50)).toMatchObject({
      text: 'devis',
      from: 'sophie',
      has_attachment: true,
      attachment_kinds: ['pdf'],
      size_min: 1_500_000,
      accounts: [2],
      sort: 'relevance',
      cursor: '100',
    });
    expect(toRequest(f, null, 50)).not.toHaveProperty('folders');
    expect(toRequest(f, null, 50).date_from).toBe(new Date('2026-01-01T00:00:00').toISOString());
  });
  it('ignore les valeurs abîmées', () => {
    expect(parseFilters({ account: '-1', after: 'hier', sort: 'x', kind: 'exe', min: 'a' })).toEqual(
      emptyFilters,
    );
  });
  it('trie par pertinence avec des mots, sinon par date', () => {
    expect(sortOf({ ...emptyFilters, q: 'a' })).toBe('relevance');
    expect(sortOf(emptyFilters)).toBe('newest');
  });
  it('ne surligne pas les mots exclus', () => {
    expect(termsOf({ ...emptyFilters, q: 'devis -facture "mars 2026" rénov*' })).toEqual([
      'devis',
      'mars 2026',
      'rénov',
    ]);
  });
});

describe('sélection', () => {
  const order = ['a', 'b', 'c', 'd', 'e'];
  it('simple, multiple, par plage', () => {
    let sel = only('b');
    sel = toggle(sel, 'd');
    expect([...sel.ids].sort()).toEqual(['b', 'd']);
    sel = extend(only('b'), order, 'd');
    expect([...sel.ids]).toEqual(['b', 'c', 'd']);
    // La suivante pivote autour de la même ancre.
    expect([...extend(sel, order, 'a').ids]).toEqual(['a', 'b']);
    expect([...extend(sel, order, 'e', true).ids]).toEqual(['b', 'c', 'd', 'e']);
    expect([...extendTo(emptySelection, order, 'c', 'e').ids]).toEqual(['c', 'd', 'e']);
  });
});

describe('clavier', () => {
  it('garde les raccourcis de Plimail qui lisent', () => {
    expect(['j', 'k', 'o', 'x', 'Escape', 'u', '/'].map((k) => shortcutOf(key(k)))).toEqual([
      'next',
      'previous',
      'open',
      'select',
      'clear',
      'back',
      'search',
    ]);
    expect(shortcutOf(key('k', { ctrlKey: true }))).toBe('search');
  });
  it('n’a aucun raccourci qui modifie un message', () => {
    for (const k of ['e', '#', 'Delete', 'Backspace', 's', '*', 'r', 'a', 'f', 'v', 'l', '!', 'I', 'U'])
      expect(shortcutOf(key(k))).toBeNull();
  });
  it('ne sort pas de la liste', () => {
    expect(listTarget('ArrowDown', 4, 5, 3)).toBe(4);
    expect(listTarget('PageUp', 1, 5, 3)).toBe(0);
    expect(listTarget('ArrowUp', -1, 5, 3)).toBe(4);
    expect(listTarget('End', 0, 0, 3)).toBeNull();
  });
});

describe('lignes', () => {
  const now = new Date('2026-12-22T12:00:00');
  const row = (k: string, date: string) => ({ key: k, date, archive: 1 }) as Row;
  const flat = { days: true };
  const shown = (items: ReturnType<typeof listItems>) =>
    items.map((i) => (i.kind === 'day' ? i.label : i.key));
  it('range par date et ne répète pas une ligne relue', () => {
    const rows = [
      row('1', '2026-12-22T08:00:00'),
      row('2', '2026-11-20T08:00:00'),
      row('2', '2026-11-20T08:00:00'),
    ];
    expect(shown(listItems(rows, now, flat))).toEqual(['Aujourd’hui', '1', 'Novembre', '2']);
    expect(listItems(rows.slice(0, 1), now, { ...flat, days: false })).toHaveLength(1);
  });
  it('dit hier, la semaine en cours puis le mois', () => {
    // Le 24 décembre 2026 est un jeudi.
    const thursday = new Date('2026-12-24T12:00:00');
    const labels = ['24', '23', '21', '20', '01'].map((d) => groupLabel(`2026-12-${d}T08:00:00`, thursday));
    expect(labels).toEqual(['Aujourd’hui', 'Hier', 'Cette semaine', 'Décembre', 'Décembre']);
    expect(groupLabel('2025-03-04T08:00:00', thursday)).toBe('Mars 2025');
  });
  it('date les autres années avec leur année', () => {
    expect(rowTime('2026-12-21T08:00:00', now)).toBe('Hier');
    expect(rowTime('2019-03-04T08:00:00', now)).toContain('2019');
    expect(rowTime('2026-03-04T08:00:00', now)).not.toContain('2026');
  });
  it('montre le destinataire d’un message envoyé', () => {
    const me = { name: 'Camille', address: 'camille@example.com' };
    const other = { name: 'Sophie', address: 'sophie@example.org' };
    const own = new Set([me.address]);
    expect(rowPeople([me], [other], own, false)).toEqual({ label: 'Sophie', address: other.address });
    expect(rowPeople([other], [me], own, false)).toEqual({ label: 'Sophie', address: other.address });
    expect(rowPeople([other], [me], new Set(), true).label).toBe('Camille');
    // Sans destinataires connus, l'expéditeur.
    expect(rowPeople([me], undefined, own, true).label).toBe('Camille');
  });
});

describe('dossiers', () => {
  it('reconnaît les rôles et range l’arbre', () => {
    expect(folderRole(['INBOX'])).toBe('inbox');
    expect(folderRole(['Éléments envoyés'])).toBe('sent');
    expect(folderRole(['Clients', 'Corbeille'])).toBe('other');
    expect(folderName(['INBOX'])).toBe('Réception');
    const tree = folderTree([
      { id: 1, messages: 0, path: ['Zèbre'] },
      { id: 2, messages: 0, path: ['Projets', 'Été'] },
      { id: 3, messages: 0, path: ['Envoyés'] },
      { id: 4, messages: 0, path: ['INBOX'] },
    ]);
    expect(tree.map((n) => n.path[0])).toEqual(['INBOX', 'Envoyés', 'Projets', 'Zèbre']);
    expect(tree[2]?.folder).toBeUndefined();
    expect(tree[2]?.children[0]?.folder?.id).toBe(2);
  });
});
