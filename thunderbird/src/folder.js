// Remettre des résultats dans un dossier : l'original est repris au serveur, à l'octet près, et importé lu.
import { readServer } from "./lib/address.js";
import { keyOf, ledger, resultsFolder, stagingFolder } from "./lib/folder.js";
import { errorText, t, translate } from "./lib/i18n.js";
import { restoreMessage } from "./lib/restore.js";
import { Server } from "./lib/server.js";
import { signIn } from "./lib/session.js";

const $ = (id) => document.getElementById(id);
/** Un envoi IMAP que le serveur refuse (octet nul) ne rend jamais la main : il faut le dire. */
const PATIENCE = 180_000;
const patient = (promise) =>
  Promise.race([
    promise,
    new Promise((_, reject) => setTimeout(() => reject(Object.assign(new Error("timeout"), { kind: "timeout" })), PATIENCE)),
  ]);
const ids = (new URLSearchParams(location.search).get("messages") ?? "").split(",").map(Number).filter((n) => n > 0);

async function restore(destination) {
  $("folders").hidden = $("filter").hidden = true;
  const { address } = await readServer();
  const server = new Server(address.origin);
  const known = await ledger();
  let done = 0;
  let duplicates = 0;
  let error = "";
  for (const id of ids) {
    $("status").textContent = t("restoring", done, ids.length);
    try {
      const source = await messenger.messages.get(id);
      const entry = known[keyOf(source)];
      if (!entry) throw new Error("not_ours");
      const original = async () => {
        try {
          return await server.raw(entry.tenant, entry.id);
        } catch (e) {
          if (e.kind !== "unauthorized" || !(await signIn(server))) throw e;
          return server.raw(entry.tenant, entry.id);
        }
      };
      if ((await restoreMessage(messenger, source, destination, original, { patient })) === "already") duplicates += 1;
      else done += 1;
    } catch (e) {
      console.error("Arcmail : message non remis", e.message);
      error = e.kind ?? "failed";
      if (["unauthorized", "unreachable", "timeout", "unverified"].includes(error)) break;
    }
  }
  const lines = [t("restored", done, ids.length)];
  if (duplicates) lines.push(t("alreadyThere", duplicates));
  if (error) lines.push(errorText(error));
  $("status").textContent = lines.join(" ");
  $("status").classList.toggle("error", !!error);
  document.body.dataset.done = String(done);
}

function folderButton(folder, depth, imap) {
  const item = document.createElement("li");
  const button = document.createElement("button");
  button.type = "button";
  button.textContent = folder.name;
  button.style.paddingLeft = `${10 + depth * 16}px`;
  button.dataset.folder = folder.id;
  button.addEventListener("click", () => restore({ id: folder.id, imap }));
  item.append(button);
  return item;
}

async function fill() {
  // Nos deux dossiers ne sont pas des destinations.
  const skip = [(await resultsFolder()).id, (await stagingFolder()).id];
  const items = [];
  const walk = (folders, depth, imap) => {
    for (const folder of folders) {
      if (folder.isVirtual || skip.includes(folder.id)) continue;
      items.push(folderButton(folder, depth, imap));
      walk(folder.subFolders ?? [], depth + 1, imap);
    }
  };
  for (const account of await messenger.accounts.list(true)) {
    if (!["imap", "pop3", "local", "none"].includes(account.type)) continue;
    const title = document.createElement("li");
    title.className = "account";
    title.textContent = account.name;
    items.push(title);
    walk(account.rootFolder.subFolders ?? [], 0, account.type === "imap");
  }
  $("folders").replaceChildren(...items);
}

$("filter").addEventListener("input", () => {
  const wanted = $("filter").value.toLowerCase();
  for (const item of $("folders").children) {
    item.hidden = !!wanted && !item.textContent.toLowerCase().includes(wanted);
  }
});

translate();
await fill();
$("filter").focus();
