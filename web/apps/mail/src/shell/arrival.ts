// Où l'on arrive dans un client : la boîte de réception du premier compte visible, sinon son premier dossier non
// vide. L'archive qui se synchronise passe avant les autres, restées dans l'ordre de la colonne : on attend ses
// mails actuels, pas un ancien import. Un compte où rien n'est à montrer laisse la place au suivant.
import type { Archive } from '@arcmail/api';
import type { QueryClient } from '@tanstack/react-query';
import { accountsQuery, archivesQuery, foldersQuery } from './data.ts';
import { folderRole, folderTree, type Node } from './folders.ts';
import type { Scope } from './paths.ts';

const firstFilled = (nodes: Node[]): number | undefined => {
  for (const node of nodes) {
    if (node.folder && (node.folder.messages ?? 0) > 0) return node.folder.id;
    const below = firstFilled(node.children);
    if (below !== undefined) return below;
  }
  return undefined;
};

const syncing = (a: Archive) => a.state === 'active' && !a.import_only;

/** `null` : aucun compte. Des comptes sans rien à montrer : le premier, dont la liste dit qu'elle est vide. */
export async function arrivalScope(client: QueryClient, tenant: string): Promise<Scope | null> {
  const [accounts, archives] = await Promise.all([
    client.fetchQuery(accountsQuery(tenant)),
    client.fetchQuery(archivesQuery(tenant)),
  ]);
  for (const account of accounts) {
    const trees = await Promise.all(
      archives
        .filter((a) => a.account === account.id)
        // Le tri est stable : à égalité, l'ordre de la colonne.
        .sort((a, b) => Number(syncing(b)) - Number(syncing(a)))
        .map(async (a) => ({
          archive: a.id,
          tree: folderTree(await client.fetchQuery(foldersQuery(tenant, a.id))),
        })),
    );
    for (const { archive, tree } of trees) {
      const inbox = tree.find((n) => n.folder && folderRole(n.path) === 'inbox')?.folder;
      if (inbox) return { kind: 'folder', archive, folder: inbox.id };
    }
    for (const { archive, tree } of trees) {
      const folder = firstFilled(tree);
      if (folder !== undefined) return { kind: 'folder', archive, folder };
    }
  }
  const first = accounts[0];
  return first ? { kind: 'account', account: first.id } : null;
}
