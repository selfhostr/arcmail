import assert from "node:assert/strict";
import { test } from "node:test";
import { keyOf, stagingFolder, TAG } from "../src/lib/folder.js";
import { restoreMessage } from "../src/lib/restore.js";
import { fake } from "./fake.js";

const INBOX = { id: "imap://INBOX", imap: true };
const bytes = async () => new TextEncoder().encode("Subject: devis\r\nMessage-ID: <d@x>\r\n\r\nx\r\n").buffer;
const fast = { arrival: 30, pause: 5 };

async function setup() {
  const api = fake();
  const source = await api.messages.get(api.put("account1://r", { subject: "devis", mid: "d@x" }));
  const stage = (await stagingFolder(api)).id;
  return { api, source, stage };
}

test("vers IMAP : passage par notre dossier, effacé une fois l'arrivée constatée ; pas de doublon ensuite", async () => {
  const { api, source, stage } = await setup();
  assert.equal(await restoreMessage(api, source, INBOX, bytes, fast), "done");
  assert.deepEqual(api.in(INBOX.id), ["devis"]);
  assert.deepEqual(api.in(stage), []);
  assert.deepEqual(api.all().find((m) => m.folder.id === INBOX.id).tags, []);
  assert.equal(await restoreMessage(api, source, INBOX, bytes, fast), "already");
  assert.deepEqual(api.in(INBOX.id), ["devis"]);
});

test("copie refusée ou arrivée non constatée : la copie de passage reste, la relance la reprend", async () => {
  const { api, source, stage } = await setup();
  const copy = api.messages.copy;
  api.messages.copy = async () => {
    throw new Error("NO quota");
  };
  await assert.rejects(restoreMessage(api, source, INBOX, bytes, fast), { kind: "copy_failed" });
  api.messages.copy = async () => {};
  await assert.rejects(restoreMessage(api, source, INBOX, bytes, fast), { kind: "unverified" });
  assert.deepEqual(api.in(stage), ["devis"]);
  assert.equal(api.log.filter(([name]) => name === "delete").length, 0);
  api.messages.copy = copy;
  assert.equal(await restoreMessage(api, source, INBOX, bytes, fast), "done");
  assert.deepEqual([api.in(INBOX.id), api.in(stage)], [["devis"], []]);
  assert.equal(api.log.filter(([name]) => name === "import").length, 1);
});

test("arrivé malgré l'interruption : la relance le constate et efface la seule copie de passage à nous", async () => {
  const { api, source, stage } = await setup();
  api.put(stage, { subject: "devis", mid: "d@x", tags: [TAG] });
  api.put(stage, { subject: "le mien", mid: "d@x" });
  api.put(stage, { subject: "étiqueté à la main", mid: "autre@x", tags: [TAG] });
  api.put(INBOX.id, { subject: "devis", mid: "d@x" });
  await api.storage.local.set({ staged: { [keyOf(source)]: true } });
  assert.equal(await restoreMessage(api, source, INBOX, bytes, fast), "already");
  assert.deepEqual(api.in(stage), ["le mien", "étiqueté à la main"]);
  assert.deepEqual(api.in(INBOX.id), ["devis"]);
});

test("vers un dossier local : import direct, et « déjà là » n'est pas une erreur", async () => {
  const { api, source, stage } = await setup();
  const local = { id: "account1://Perso", imap: false };
  assert.equal(await restoreMessage(api, source, local, bytes, fast), "done");
  assert.equal(await restoreMessage(api, source, local, bytes, fast), "already");
  assert.deepEqual([api.in(local.id), api.in(stage)], [["devis"], []]);
});
