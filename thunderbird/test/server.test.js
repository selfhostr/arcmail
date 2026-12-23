import assert from "node:assert/strict";
import { test } from "node:test";
import { buildQuery } from "../src/lib/query.js";
import { Server } from "../src/lib/server.js";

test("un original coupé ou de mauvaise taille est refusé", async () => {
  const server = new Server("http://x");
  const answer = (body, headers) => (globalThis.fetch = async () => new Response(body, { headers }));
  answer("abc", { "content-length": "4" });
  await assert.rejects(server.raw("t", 1), { kind: "incomplete" });
  answer("abc", {});
  await assert.rejects(server.raw("t", 1, 4), { kind: "incomplete" });
  answer("abc", {});
  assert.equal((await server.raw("t", 1, 3)).byteLength, 3);
  globalThis.fetch = async () => new Response('{"error":{"code":"unauthorized"}}', { status: 401 });
  await assert.rejects(server.raw("t", 1), { kind: "unauthorized" });
});

test("le formulaire devient la requête", () => {
  const query = buildQuery({ text: " devis ", from: "a@b", dateTo: "2026-03-01", attachment: true, folder: "7" }, "c");
  assert.equal(query.text, "devis");
  assert.deepEqual([query.from, query.has_attachment, query.folders, query.limit, query.cursor], ["a@b", true, [7], 50, "c"]);
  assert.equal(new Date(query.date_to).getHours(), 23);
  assert.equal(buildQuery({}).sort, "newest");
});
