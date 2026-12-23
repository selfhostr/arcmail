// La recherche est un POST : le serveur exige que son en-tête `Origin` soit le sien, pour qu'aucune autre page
// web ne se serve de la session. Les requêtes de l'extension partent avec l'origine de l'extension : on la
// remplace, pour elles seules et pour ce seul serveur.

export function presentOrigin(origin, pattern, api = globalThis.browser) {
  const own = api.runtime.getURL("");
  const listener = (details) => {
    if (!details.originUrl?.startsWith(own) || new URL(details.url).origin !== origin) return {};
    const requestHeaders = details.requestHeaders.filter((h) => h.name.toLowerCase() !== "origin");
    requestHeaders.push({ name: "Origin", value: origin });
    return { requestHeaders };
  };
  api.webRequest.onBeforeSendHeaders.addListener(listener, { urls: [`${pattern.slice(0, -1)}api/*`] }, [
    "blocking",
    "requestHeaders",
  ]);
  return () => api.webRequest.onBeforeSendHeaders.removeListener(listener);
}
