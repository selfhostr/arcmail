// L'adresse du serveur : ce qu'on accepte d'écrire, l'origine qu'elle désigne et le choix entre la stratégie
// d'entreprise et le réglage de la personne. Mêmes règles que le complément Outlook.

/** `arcmail:8484` vaut `http://arcmail:8484`. Ni identifiant, ni chemin, ni paramètres. */
export function parseAddress(input) {
  let text = typeof input === "string" ? input.trim() : "";
  if (!text || text.length > 512 || text.includes("\\")) return null;
  if (!text.includes("://")) text = `http://${text}`;
  let url;
  try {
    url = new URL(text);
  } catch {
    return null;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return null;
  if (url.username || url.password || !url.hostname) return null;
  if (url.pathname !== "/" || url.search || url.hash || text.includes("?") || text.includes("#")) return null;
  // Un motif de permission ne porte pas de port : l'origine exacte reste vérifiée par l'extension.
  return { origin: url.origin, pattern: `${url.protocol}//${url.hostname}/*` };
}

/** Une stratégie illisible ne laisse pas la main au réglage : la faute de l'administrateur doit se voir. */
export function chooseAddress(policy, setting) {
  const locked = typeof policy === "string" && policy.trim() !== "";
  return { address: parseAddress(locked ? policy : setting), locked };
}

export async function readServer(api = globalThis.messenger) {
  let policy;
  try {
    ({ ServerUrl: policy } = await api.storage.managed.get("ServerUrl"));
  } catch {
    // Aucune stratégie : Thunderbird lève au lieu de rendre un objet vide.
  }
  const { server } = await api.storage.local.get("server");
  return chooseAddress(policy, server);
}
