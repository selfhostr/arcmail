// La connexion : la page de connexion du serveur, dans une petite fenêtre. La double authentification et le
// changement de mot de passe sont les siens ; l'extension attend seulement que la session soit ouverte.
import { ServerError } from "./server.js";

export async function signedIn(server) {
  try {
    return await server.me();
  } catch (e) {
    if (e.kind === "unauthorized") return null;
    throw e;
  }
}

/** Rend le profil, ou `null` si la personne ferme la fenêtre sans se connecter. */
export async function signIn(server, api = globalThis.messenger) {
  const already = await signedIn(server);
  if (already) return already;
  const popup = await api.windows.create({ type: "popup", url: `${server.origin}/`, width: 520, height: 640 });
  let closed = false;
  const gone = (id) => {
    if (id === popup.id) closed = true;
  };
  api.windows.onRemoved.addListener(gone);
  try {
    while (!closed) {
      await new Promise((resolve) => setTimeout(resolve, 700));
      const me = await signedIn(server).catch((e) => {
        if (e instanceof ServerError) return null;
        throw e;
      });
      if (me) {
        if (!closed) await api.windows.remove(popup.id);
        return me;
      }
    }
    return null;
  } finally {
    api.windows.onRemoved.removeListener(gone);
  }
}
