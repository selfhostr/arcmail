// Remettre un résultat dans un dossier. En local, l'original est importé tel quel. Vers une boîte IMAP, un
// import direct daterait la réception d'aujourd'hui : l'original passe par un dossier local à nous, puis
// Thunderbird le copie, avec sa date. La copie de passage n'est effacée qu'une fois l'arrivée constatée ;
// après un échec elle reste, et la tentative suivante la reprend.
import { keyOf, listAll, stagingFolder, TAG } from "./folder.js";

/** Une copie IMAP rend la main avant que le dossier de destination la montre. */
const ARRIVAL = 120_000;

const failure = (kind, cause) => Object.assign(new Error(cause?.message ?? kind), { kind });
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/** Le message `source` dans ce dossier. Sans `Message-ID`, Thunderbird en invente un qui change en route. */
export async function findIn(api, folderId, source) {
  const time = new Date(source.date).getTime();
  let page = await api.messages.query({ folderId, fromDate: new Date(time - 1000), toDate: new Date(time + 1000) });
  const found = [...page.messages];
  while (page.id) {
    page = await api.messages.continueList(page.id);
    found.push(...page.messages);
  }
  return found.find(
    (m) =>
      new Date(m.date).getTime() === time &&
      m.subject === source.subject &&
      m.author === source.author &&
      (source.headerMessageId.startsWith("md5:") || m.headerMessageId === source.headerMessageId),
  );
}

async function staged(api) {
  return (await api.storage.local.get("staged")).staged ?? {};
}

/** Nos copies de passage de ce message : l'étiquette ET le registre, rien d'autre. */
async function ourCopies(api, folderId, key) {
  if (!(await staged(api))[key]) return [];
  return (await listAll(api, folderId)).filter((m) => m.tags.includes(TAG) && keyOf(m) === key);
}

async function drop(api, folderId, key) {
  const ours = await ourCopies(api, folderId, key);
  if (ours.length) await api.messages.delete(ours.map((m) => m.id), { deletePermanently: true, isUserAction: false });
  const known = await staged(api);
  delete known[key];
  await api.storage.local.set({ staged: known });
}

/**
 * Rend "done", ou "already" si le message y est déjà. `bytes` va chercher l'original au serveur.
 * `destination` : { id, imap }.
 */
export async function restoreMessage(api, source, destination, bytes, { arrival = ARRIVAL, pause = 1000, patient = (p) => p } = {}) {
  const file = async () => new File([await bytes()], "message.eml", { type: "message/rfc822" });
  if (!destination.imap) {
    try {
      await patient(api.messages.import(await file(), destination.id, { read: true }));
    } catch (e) {
      if (String(e.message).includes("already contains a message")) return "already";
      throw e;
    }
    return "done";
  }
  const stage = (await stagingFolder(api)).id;
  const key = keyOf(source);
  if (await findIn(api, destination.id, source)) {
    await drop(api, stage, key);
    return "already";
  }
  let [copy] = await ourCopies(api, stage, key);
  if (!copy) {
    const original = await file();
    // Au registre avant l'import : une coupure entre les deux ne laisse pas une copie que rien ne reconnaît.
    await api.storage.local.set({ staged: { ...(await staged(api)), [key]: true } });
    copy = await patient(api.messages.import(original, stage, { read: true, tags: [TAG] }));
  }
  try {
    await patient(api.messages.copy([copy.id], destination.id));
  } catch (e) {
    throw e.kind ? e : failure("copy_failed", e);
  }
  const until = Date.now() + arrival;
  let arrived = await findIn(api, destination.id, source);
  while (!arrived && Date.now() < until) {
    await wait(pause);
    arrived = await findIn(api, destination.id, source);
  }
  if (!arrived) throw failure("unverified");
  if (arrived.tags.includes(TAG)) {
    await api.messages.update(arrived.id, { tags: arrived.tags.filter((tag) => tag !== TAG) });
  }
  await drop(api, stage, key);
  return "done";
}
