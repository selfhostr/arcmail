// L'arbre des dossiers d'une archive : leur rôle (d'après leur nom), leur libellé, leur ordre.
import type { Folder } from '@arcmail/api';

export type Role = 'inbox' | 'sent' | 'drafts' | 'archive' | 'junk' | 'trash' | 'other';

const names: Record<Exclude<Role, 'inbox' | 'other'>, readonly string[]> = {
  sent: ['sent', 'sent items', 'sent messages', 'sent mail', 'envoyes', 'elements envoyes', 'gesendet'],
  drafts: ['drafts', 'brouillons', 'entwurfe'],
  archive: ['archive', 'archives', 'all mail'],
  junk: ['junk', 'junk e-mail', 'spam', 'indesirables', 'courrier indesirable'],
  trash: ['trash', 'corbeille', 'deleted items', 'deleted messages', 'elements supprimes', 'papierkorb'],
};
const labels: Record<Role, string> = {
  inbox: 'Réception',
  sent: 'Envoyés',
  drafts: 'Brouillons',
  archive: 'Archives',
  junk: 'Indésirables',
  trash: 'Corbeille',
  other: '',
};
const order: Role[] = ['inbox', 'sent', 'drafts', 'archive', 'junk', 'trash', 'other'];

const fold = (s: string) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase().trim();

/** Un rôle ne vaut qu'à la racine, ou juste sous la boîte de réception (et le dossier « [Gmail] »). */
export function folderRole(path: readonly string[]): Role {
  const parent = path.length === 2 ? fold(path[0] ?? '') : null;
  if (path.length === 0 || (path.length > 1 && parent !== 'inbox' && parent !== '[gmail]')) return 'other';
  const name = fold(path.at(-1) ?? '');
  if (name === 'inbox') return 'inbox';
  for (const [role, list] of Object.entries(names)) if (list.includes(name)) return role as Role;
  return 'other';
}

export function folderName(path: readonly string[]): string {
  const role = folderRole(path);
  return role === 'other' ? (path.at(-1) ?? '') : labels[role];
}

export const folderPathLabel = (path: readonly string[]) =>
  path.map((_, i) => folderName(path.slice(0, i + 1))).join(' / ');

export type Node = {
  path: string[];
  /** Absent : un niveau qui n'est pas un dossier lui-même. */
  folder: Folder | undefined;
  children: Node[];
};

export function folderTree(folders: readonly Folder[]): Node[] {
  const root: Node = { path: [], folder: undefined, children: [] };
  for (const folder of folders) {
    let at = root;
    folder.path.forEach((part, i) => {
      let child = at.children.find((c) => c.path[i] === part);
      if (!child) {
        child = { path: folder.path.slice(0, i + 1), folder: undefined, children: [] };
        at.children.push(child);
      }
      at = child;
    });
    at.folder = folder;
  }
  const sort = (nodes: Node[]) => {
    nodes.sort(
      (a, b) =>
        order.indexOf(folderRole(a.path)) - order.indexOf(folderRole(b.path)) ||
        folderName(a.path).localeCompare(folderName(b.path), 'fr', { numeric: true }),
    );
    for (const n of nodes) sort(n.children);
    return nodes;
  };
  return sort(root.children);
}

export const contains = (node: Node, folder: number): boolean =>
  node.folder?.id === folder || node.children.some((c) => contains(c, folder));
