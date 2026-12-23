import assert from "node:assert/strict";
import { test } from "node:test";
import { clearResults, keyOf, releaseCopies, resultsFolder, TAG } from "../src/lib/folder.js";
import { fake } from "./fake.js";

test("le nettoyage n'efface que nos imports, dans notre dossier", async () => {
  const api = fake();
  const ours = await resultsFolder(api);
  const imported = {};
  const put = (folder, subject, tags, known) => {
    const id = api.put(folder, { subject, tags });
    if (known) imported[keyOf(api.all().find((m) => m.id === id))] = { tenant: "t", id };
  };
  put(ours.id, "résultat", [TAG], true);
  put(ours.id, "mail glissé par la personne", [], false);
  put(ours.id, "étiquette posée à la main", [TAG], false);
  put(ours.id, "connu mais sans étiquette", [], true);
  put("account1://Perso", "copie ailleurs", [TAG], true);
  await api.storage.local.set({ imported });

  assert.equal(await clearResults(api), 1);
  assert.deepEqual(api.in(ours.id), ["mail glissé par la personne", "étiquette posée à la main", "connu mais sans étiquette"]);
  assert.deepEqual(api.in("account1://Perso"), ["copie ailleurs"]);
  assert.deepEqual(api.log.map(([name]) => name), ["delete"]);
  assert.equal(api.log[0][2].deletePermanently, true);
});

test("un résultat copié ailleurs perd l'étiquette, donc revenu il reste", async () => {
  const api = fake();
  const ours = await resultsFolder(api);
  const original = { folder: { id: ours.id }, tags: [TAG] };
  const copy = api.put("account1://Perso", { tags: [TAG, "$label1"] });
  await releaseCopies([original], [{ id: copy, folder: { id: "account1://Perso" }, tags: [TAG, "$label1"] }], api);
  assert.deepEqual(api.all().find((m) => m.id === copy).tags, ["$label1"]);
});
