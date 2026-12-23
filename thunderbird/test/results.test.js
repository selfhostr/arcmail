import assert from "node:assert/strict";
import { test } from "node:test";
import { pickClient } from "../src/lib/clients.js";
import { Search } from "../src/lib/results.js";
import { resultsFolder } from "../src/lib/folder.js";
import { ServerError } from "../src/lib/server.js";
import { fake } from "./fake.js";

const eml = (id) => new TextEncoder().encode(`Subject: s${id}\r\nMessage-ID: <${id}@x>\r\n\r\nx\r\n`).buffer;

function server({ fail = {}, delay = 0 } = {}) {
  return {
    search: async (_tenant, query) => ({
      total: 120,
      complete: true,
      next: query.cursor ? null : "suite",
      hits: (query.cursor ? [3] : [1, 2]).map((n) => ({ id: query.text === "b" ? n + 10 : n, subject: `s${n}`, size: 1 })),
    }),
    raw: async (_tenant, id) => {
      await new Promise((r) => setTimeout(r, delay));
      if (fail[id]) throw new ServerError(fail[id]);
      return eml(id);
    },
  };
}

test("page importée, puis la suivante ; un téléchargement incomplet n'entre pas dans la liste", async () => {
  const api = fake();
  const search = new Search(server({ fail: { 2: "incomplete" } }), () => {}, api);
  await search.start("t", { text: "a" });
  const folder = await resultsFolder(api);
  assert.deepEqual(api.in(folder.id), ["s1"]);
  assert.deepEqual([search.state.shown, search.state.failed, search.state.total, search.state.more], [1, 1, 120, true]);
  await search.more();
  assert.deepEqual(api.in(folder.id), ["s1", "s3"]);
  assert.equal(search.state.more, false);
});

test("une nouvelle recherche arrête la précédente et vide ses résultats", async () => {
  const api = fake();
  const search = new Search(server({ delay: 20 }), () => {}, api);
  const first = search.start("t", { text: "a" });
  await new Promise((r) => setTimeout(r, 30));
  const second = search.start("t", { text: "b" });
  await Promise.all([first, second]);
  const folder = await resultsFolder(api);
  assert.deepEqual(api.in(folder.id), ["s11", "s12"]);
  assert.equal(search.state.shown, 2);
});

test("session finie : arrêt et erreur dite", async () => {
  const api = fake();
  const search = new Search(server({ fail: { 1: "unauthorized" } }), () => {}, api);
  await assert.rejects(search.start("t", { text: "a" }));
  assert.deepEqual([search.state.phase, search.state.error], ["error", "unauthorized"]);
});

test("plusieurs clients : aucun n'est pris en silence", () => {
  const two = [{ id: "a" }, { id: "b" }];
  assert.equal(pickClient(two, undefined), "");
  assert.equal(pickClient(two, "disparu"), "");
  assert.equal(pickClient(two, "b"), "b");
  assert.equal(pickClient([{ id: "a" }], undefined), "a");
  const search = new Search(server(), () => {}, fake());
  assert.throws(() => search.start("", { text: "a" }), /no_client/);
});

test("le dossier des résultats est montré ; sans onglet de courrier, on le dit et la recherche continue", async () => {
  const api = fake();
  const search = new Search(server(), () => {}, api);
  await search.start("t", { text: "a" });
  assert.deepEqual([search.state.hidden, api.shownFolder], [false, (await resultsFolder(api)).id]);
  api.mailTabs.query = async () => [];
  await search.start("t", { text: "b" });
  assert.deepEqual([search.state.phase, search.state.shown, search.state.hidden], ["done", 2, true]);
});
