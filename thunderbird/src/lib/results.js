// Une recherche : ses résultats sont téléchargés entiers puis importés un par un dans notre dossier, où
// Thunderbird les montre comme n'importe quel courrier. Une recherche plus récente arrête la précédente.
import { clearResults, ensureTag, keyOf, ledger, resultsFolder, TAG } from "./folder.js";
import { buildQuery } from "./query.js";

/** Téléchargements menés de front ; les imports, eux, se suivent. */
const AHEAD = 4;

export class Search {
  constructor(server, onChange, api = globalThis.messenger) {
    this.server = server;
    this.onChange = onChange;
    this.api = api;
    this.running = Promise.resolve();
    this.abort = null;
    this.state = { phase: "idle" };
  }

  publish(patch) {
    this.state = { ...this.state, ...patch };
    this.onChange(this.state);
  }

  /** Arrête ce qui tourne et attend que ce soit fait : deux recherches n'écrivent jamais à la fois. */
  async stop() {
    this.abort?.abort();
    await this.running.catch(() => {});
  }

  /** `client` : son nom, montré avec l'état quand la personne en voit plusieurs. */
  start(tenant, form, client = "") {
    if (!tenant) throw new Error("no_client");
    return this.enqueue(async (signal) => {
      this.tenant = tenant;
      this.form = form;
      this.cursor = null;
      this.publish({ phase: "searching", client, total: 0, shown: 0, expected: 0, duplicates: 0, failed: 0, hidden: false, more: false, warning: "", error: "" });
      await ensureTag(this.api);
      await clearResults(this.api);
      await this.page(signal);
    });
  }

  more() {
    if (!this.cursor) return this.running;
    return this.enqueue(async (signal) => {
      this.publish({ phase: "searching", error: "" });
      await this.page(signal);
    });
  }

  clear() {
    return this.enqueue(async () => {
      await clearResults(this.api);
      this.cursor = null;
      this.publish({ phase: "idle", total: 0, shown: 0, more: false, error: "" });
    });
  }

  enqueue(job) {
    this.abort?.abort();
    const abort = new AbortController();
    this.abort = abort;
    const before = this.running;
    this.running = before
      .catch(() => {})
      .then(async () => {
        if (abort.signal.aborted) return;
        try {
          await job(abort.signal);
        } catch (e) {
          if (abort.signal.aborted) return;
          console.error("Arcmail : recherche interrompue", e.message, e.stack);
          this.publish({ phase: "error", error: e.kind ?? e.message });
          throw e;
        }
      });
    return this.running;
  }

  async page(signal) {
    const folder = await resultsFolder(this.api);
    const found = await this.server.search(this.tenant, buildQuery(this.form, this.cursor), signal);
    if (signal.aborted) return;
    const { hits } = found;
    this.publish({
      phase: "importing",
      total: found.total,
      expected: (this.state.shown ?? 0) + hits.length,
      warning: found.complete ? "" : (found.warning ?? "incomplete"),
    });
    this.publish({ hidden: !(await this.show(folder)) });

    const downloads = [];
    const fetch = (hit) => {
      const download = this.server.raw(this.tenant, hit.id, hit.size, signal);
      // Une erreur est lue à son tour ; elle ne doit pas passer pour oubliée d'ici là.
      download.catch(() => {});
      return download;
    };
    for (let at = 0; at < hits.length; at += 1) {
      while (downloads.length < Math.min(at + AHEAD, hits.length)) downloads.push(fetch(hits[downloads.length]));
      try {
        const bytes = await downloads[at];
        downloads[at] = null;
        if (signal.aborted) return;
        await this.add(folder, hits[at], bytes);
        this.publish({ shown: this.state.shown + 1 });
      } catch (e) {
        if (signal.aborted) return;
        if (e.kind === "unauthorized" || e.kind === "unreachable") throw e;
        if (String(e.message).includes("already contains a message")) {
          this.publish({ duplicates: this.state.duplicates + 1 });
        } else {
          console.error("Arcmail : message non importé", hits[at].id, e.message);
          this.publish({ failed: this.state.failed + 1 });
        }
      }
    }
    // Le curseur n'avance qu'une page entière importée : « Afficher plus » ne saute rien.
    this.cursor = found.next ?? null;
    this.publish({ phase: "done", more: !!this.cursor });
  }

  async add(folder, hit, bytes) {
    const file = new File([bytes], "message.eml", { type: "message/rfc822" });
    const header = await this.api.messages.import(file, folder.id, { read: true, tags: [TAG] });
    const known = await ledger(this.api);
    known[keyOf(header)] = { tenant: this.tenant, id: hit.id };
    await this.api.storage.local.set({ imported: known });
  }

  /** Montre le dossier dans la liste. Sans onglet de courrier, on dit où sont les résultats ; la recherche continue. */
  async show(folder) {
    // Un onglet de courrier se désigne par `tabId`, pas par `id` comme les autres onglets.
    const [tab] = await this.api.mailTabs.query({});
    if (!tab) return false;
    try {
      await this.api.mailTabs.update(tab.tabId, { displayedFolderId: folder.id });
      return true;
    } catch (e) {
      console.error("Arcmail : dossier non montré", e.message);
      return false;
    }
  }
}
