// Le bouton, le menu contextuel et l'entretien du dossier de résultats.
import { readServer } from "./lib/address.js";
import { clearResults, releaseCopies } from "./lib/folder.js";

const MENU = "arcmail-restore";

// L'adresse et la permission se règlent dans un onglet : Thunderbird n'affiche sa question de permission que
// dans sa fenêtre principale, et seulement si la demande en vient. Depuis la petite fenêtre, rien n'apparaît.
async function openSetup() {
  const url = messenger.runtime.getURL("search.html?setup");
  const [open] = (await messenger.tabs.query({})).filter((tab) => tab.url === url);
  if (open) {
    await messenger.tabs.update(open.id, { active: true });
    await messenger.windows.update(open.windowId, { focused: true });
  } else {
    await messenger.tabs.create({ url });
  }
}

async function openWindow() {
  const { searchWindow } = await messenger.storage.session.get("searchWindow");
  if (searchWindow !== undefined) {
    try {
      await messenger.windows.update(searchWindow, { focused: true });
      return;
    } catch {
      // Fermée depuis.
    }
  }
  const url = messenger.runtime.getURL("search.html");
  const opened = await messenger.windows.create({ type: "popup", url, width: 440, height: 660 });
  await messenger.storage.session.set({ searchWindow: opened.id });
}

async function ready() {
  const { address } = await readServer();
  return !!address && (await messenger.permissions.contains({ origins: [address.pattern] }));
}

messenger.action.onClicked.addListener(async () => ((await ready()) ? openWindow() : openSetup()));

messenger.runtime.onMessage.addListener((message) => {
  if (message === "search") return openWindow();
  if (message === "setup") return openSetup();
});

async function createMenu() {
  await messenger.menus.removeAll();
  messenger.menus.create({
    id: MENU,
    title: messenger.i18n.getMessage("restore"),
    contexts: ["message_list"],
    icons: { 16: "icons/icon-16.png", 32: "icons/icon-32.png" },
    visible: false,
  });
}

messenger.runtime.onInstalled.addListener(createMenu);
messenger.runtime.onStartup.addListener(async () => {
  await createMenu();
  // Les résultats de la séance précédente, qu'aucune fenêtre ne suit plus.
  await clearResults();
});

// « Remettre » ne concerne que nos résultats ; ailleurs, les menus de Thunderbird suffisent.
messenger.menus.onShown.addListener(async (info) => {
  if (!info.contexts.includes("message_list")) return;
  const { folderId } = await messenger.storage.local.get("folderId");
  await messenger.menus.update(MENU, { visible: !!folderId && info.displayedFolder?.id === folderId });
  await messenger.menus.refresh();
});

async function allMessages(list) {
  const messages = [...list.messages];
  let page = list;
  while (page.id) {
    page = await messenger.messages.continueList(page.id);
    messages.push(...page.messages);
  }
  return messages;
}

messenger.menus.onClicked.addListener(async (info) => {
  if (info.menuItemId !== MENU || !info.selectedMessages) return;
  const ids = (await allMessages(info.selectedMessages)).map((m) => m.id);
  await messenger.windows.create({ type: "popup", url: `folder.html?messages=${ids.join(",")}`, width: 420, height: 560 });
});

async function release(originals, copies) {
  await releaseCopies(await allMessages(originals), await allMessages(copies));
}
messenger.messages.onCopied.addListener(release);
messenger.messages.onMoved.addListener(release);
