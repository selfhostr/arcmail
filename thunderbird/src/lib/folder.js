// Notre dossier dans les Dossiers locaux, et ce que nous y avons mis. Le nettoyage n'efface qu'un message qui
// porte notre étiquette ET figure dans notre registre : tout autre, même glissé là par la personne, reste.

export const TAG = "arcmail_resultat";

const t = (api, name) => api.i18n.getMessage(name);

/** Ce qui désigne un message importé, d'un lancement de Thunderbird à l'autre. */
export const keyOf = (header) => `${header.headerMessageId}|${new Date(header.date).getTime()}`;

export async function ledger(api = globalThis.messenger) {
  const { imported } = await api.storage.local.get("imported");
  return imported ?? {};
}

async function child(api, parent, name) {
  const found = (await api.folders.getSubFolders(parent)).find((f) => f.name === name);
  return found ?? api.folders.create(parent, name);
}

/** `Arcmail/<nom>`, retrouvé par son identifiant puis par son nom, créé au besoin. */
async function ownFolder(api, stored, name) {
  const { [stored]: folderId } = await api.storage.local.get(stored);
  if (folderId) {
    try {
      return await api.folders.get(folderId);
    } catch {
      // Renommé ou supprimé par la personne : on repart du nom.
    }
  }
  const local = (await api.accounts.list(true)).find((a) => a.type === "local" || a.type === "none");
  if (!local) throw new Error("no_local_folders");
  const root = await child(api, local.rootFolder.id, "Arcmail");
  const folder = await child(api, root.id, t(api, name));
  await api.storage.local.set({ [stored]: folder.id });
  return folder;
}

export const resultsFolder = (api = globalThis.messenger) => ownFolder(api, "folderId", "resultsFolder");

/** Le dossier par où passe une remise vers une boîte IMAP : jamais celui des résultats. */
export const stagingFolder = (api = globalThis.messenger) => ownFolder(api, "stagingId", "stagingFolder");

export async function ensureTag(api = globalThis.messenger) {
  const tags = await api.messages.tags.list();
  if (!tags.some((tag) => tag.key === TAG)) await api.messages.tags.create(TAG, "Arcmail", "#8a8f98");
}

export async function listAll(api, folderId) {
  let page = await api.messages.list(folderId);
  const messages = [...page.messages];
  while (page.id) {
    page = await api.messages.continueList(page.id);
    messages.push(...page.messages);
  }
  return messages;
}

/** Retire nos résultats du dossier. Rend le nombre de messages retirés. */
export async function clearResults(api = globalThis.messenger) {
  const folder = await resultsFolder(api);
  const known = await ledger(api);
  const messages = await listAll(api, folder.id);
  const ours = messages.filter((m) => m.tags.includes(TAG) && known[keyOf(m)]);
  for (let at = 0; at < ours.length; at += 100) {
    const ids = ours.slice(at, at + 100).map((m) => m.id);
    await api.messages.delete(ids, { deletePermanently: true, isUserAction: false });
  }
  await api.storage.local.set({ imported: {} });
  return ours.length;
}

/** Un résultat copié ou glissé ailleurs devient un message de la personne : il perd notre étiquette. */
export async function releaseCopies(originals, copies, api = globalThis.messenger) {
  const { folderId } = await api.storage.local.get("folderId");
  if (!folderId) return;
  for (let i = 0; i < copies.length; i += 1) {
    const from = originals[i];
    const to = copies[i];
    if (from?.folder?.id !== folderId || to.folder?.id === folderId || !from.tags.includes(TAG)) continue;
    await api.messages.update(to.id, { tags: to.tags.filter((tag) => tag !== TAG) });
  }
}
