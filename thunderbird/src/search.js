// La petite fenêtre : l'adresse du serveur, la connexion, la recherche et son état. Les résultats, eux, sont
// dans la liste de Thunderbird.
import { cleartext, parseAddress, readServer } from "./lib/address.js";
import { pickClient } from "./lib/clients.js";
import { errorText, t, translate } from "./lib/i18n.js";
import { presentOrigin } from "./lib/origin.js";
import { Search } from "./lib/results.js";
import { Server } from "./lib/server.js";
import { signIn } from "./lib/session.js";

const $ = (id) => document.getElementById(id);
let server;
let search;
let forget;
let choice;
/** Vrai dans l'onglet de réglage ; faux dans la petite fenêtre de recherche. */
const settingUp = location.search === "?setup";

function view(name) {
  $("setup").hidden = name !== "setup";
  $("search").hidden = name !== "search";
  document.querySelector("footer").hidden = name !== "search";
  if (name !== "search") $("status").hidden = true;
}

function fail(kind) {
  $("status").hidden = false;
  $("error").hidden = false;
  $("error").textContent = errorText(kind);
  $("retry").hidden = false;
}

function show(state) {
  const busy = state.phase === "searching" || state.phase === "importing";
  $("status").hidden = state.phase === "idle";
  const count =
    state.phase === "searching" ? t("searching") : state.total === 0 ? t("noResult") : t("count", state.shown, state.total);
  $("count").textContent = state.client ? `${state.client} : ${count}` : count;
  $("progress").hidden = !busy;
  if (state.phase === "importing" && state.expected) {
    $("progress").max = state.expected;
    $("progress").value = state.shown;
  } else {
    $("progress").removeAttribute("value");
  }
  const notes = [];
  if (state.duplicates) notes.push(t("duplicates", state.duplicates));
  if (state.failed) notes.push(t("notImported", state.failed));
  if (state.warning) notes.push(t("partial"));
  if (state.hidden) notes.push(t("openFolder"));
  $("note").textContent = notes.join(" ");
  $("note").hidden = notes.length === 0;
  $("error").hidden = state.phase !== "error";
  $("error").textContent = state.phase === "error" ? errorText(state.error) : "";
  $("retry").hidden = state.phase !== "error";
  $("more").hidden = !(state.phase === "done" && state.more);
  $("stop").hidden = !busy;
  $("clear").hidden = busy || state.shown === 0;
  document.body.dataset.phase = state.phase;
}

const form = () => ({
  text: $("text").value,
  from: $("from").value,
  to: $("to").value,
  dateFrom: $("dateFrom").value,
  dateTo: $("dateTo").value,
  attachment: $("attachment").checked,
  archive: $("archive").value,
  folder: $("folder").value,
});

function options(select, entries, any) {
  select.replaceChildren(...(any ? [new Option(any, "")] : []), ...entries.map(([value, label]) => new Option(label, value)));
}

async function loadArchives() {
  const tenant = $("tenant").value;
  if (!tenant) {
    options($("archive"), [], t("allArchives"));
    return loadFolders();
  }
  const [accounts, archives] = await Promise.all([server.accounts(tenant), server.archives(tenant)]);
  const names = new Map(accounts.map((a) => [a.id, a.name]));
  options(
    $("archive"),
    archives.map((a) => [a.id, `${names.get(a.account) ?? ""} · ${a.name}`]),
    t("allArchives"),
  );
  await loadFolders();
}

async function loadFolders() {
  const archive = $("archive").value;
  const folders = archive ? await server.folders($("tenant").value, archive) : [];
  options($("folder"), folders.map((f) => [f.id, f.path.join(" / ")]), t("allFolders"));
  $("folder").disabled = !archive;
}

/** Ouvre la session si besoin, puis la recherche. */
async function connect() {
  server = new Server(choice.address.origin);
  forget?.();
  forget = presentOrigin(choice.address.origin, choice.address.pattern);
  view("none");
  $("status").hidden = false;
  $("count").textContent = t("signingIn");
  for (const id of ["more", "stop", "retry", "clear", "error", "note", "progress"]) $(id).hidden = true;
  const me = await signIn(server);
  if (!me) return view("setup");
  if (settingUp) {
    // Réglé : la recherche s'ouvre dans sa petite fenêtre, cet onglet n'a plus rien à dire.
    await messenger.runtime.sendMessage("search");
    const tab = await messenger.tabs.getCurrent();
    return messenger.tabs.remove(tab.id);
  }
  search = new Search(server, show);
  view("search");
  $("host").textContent = choice.address.origin;
  $("clearShort").hidden = !cleartext(choice.address);
  $("clearShort").title = t("cleartext");
  const several = me.tenants.length > 1;
  options($("tenant"), me.tenants.map((x) => [x.id, x.name]), several ? t("chooseClient") : "");
  const { client } = await messenger.storage.local.get("client");
  $("tenant").value = pickClient(me.tenants, client);
  $("tenantRow").hidden = !several;
  ($("tenant").value ? $("text") : $("tenant")).focus();
  await loadArchives();
}

const allowed = () => messenger.permissions.contains({ origins: [choice.address.pattern] });

async function open() {
  choice = await readServer();
  $("address").value = choice.address?.origin ?? "";
  $("address").disabled = choice.locked;
  $("locked").hidden = !choice.locked;
  warnCleartext();
  if (!settingUp) {
    if (choice.address && (await allowed())) return connect().catch((e) => fail(e.kind));
    return toSetup();
  }
  view("setup");
  if (choice.locked && !choice.address) fail("address");
  $("address").focus();
}

async function toSetup() {
  await messenger.runtime.sendMessage("setup");
  window.close();
}

const warnCleartext = () => ($("cleartext").hidden = !cleartext(parseAddress($("address").value)));
$("address").addEventListener("input", warnCleartext);

$("setup").addEventListener("submit", (event) => {
  event.preventDefault();
  const address = choice.locked ? choice.address : parseAddress($("address").value);
  if (!address) return fail("address");
  // Avant tout `await` : la demande de permission exige le geste de la personne.
  messenger.permissions.request({ origins: [address.pattern] }).then(async (granted) => {
    if (!granted) return fail("permission");
    if (!choice.locked) await messenger.storage.local.set({ server: address.origin });
    choice = { ...choice, address };
    await connect().catch((e) => fail(e.kind));
  });
});

async function run(action) {
  try {
    await action();
  } catch (e) {
    if (e.kind !== "unauthorized") return;
    // La session est finie : la page de connexion, puis la même demande.
    if (await signIn(server)) await action().catch(() => {});
  }
}

$("search").addEventListener("submit", (event) => {
  event.preventDefault();
  const request = form();
  const tenant = $("tenant").value;
  if (!tenant) {
    fail("no_client");
    $("retry").hidden = true;
    return $("tenant").focus();
  }
  const client = $("tenantRow").hidden ? "" : $("tenant").selectedOptions[0].textContent;
  run(() => search.start(tenant, request, client));
});
$("advancedToggle").addEventListener("click", () => {
  const open = $("advanced").hidden;
  $("advanced").hidden = !open;
  $("advancedToggle").setAttribute("aria-expanded", String(open));
});
$("tenant").addEventListener("change", () => {
  messenger.storage.local.set({ client: $("tenant").value });
  if ($("tenant").value) $("error").hidden = true;
  loadArchives().catch((e) => fail(e.kind));
});
$("archive").addEventListener("change", () => loadFolders().catch((e) => fail(e.kind)));
$("more").addEventListener("click", () => run(() => search.more()));
$("stop").addEventListener("click", () => search.stop().then(() => show({ ...search.state, phase: "done", more: false })));
$("retry").addEventListener("click", () => {
  if (!search) return open();
  if (search.form) run(() => search.start(search.tenant, search.form, search.state.client));
  else connect().catch((e) => fail(e.kind));
});
$("clear").addEventListener("click", () => search.clear());
$("settings").addEventListener("click", async () => {
  await search?.stop();
  await toSetup();
});

document.body.classList.toggle("tab", settingUp);
translate();
open();
