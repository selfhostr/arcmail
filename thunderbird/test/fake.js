// Un Thunderbird de papier : des dossiers, des messages, le stockage de l'extension.
export function fake() {
  let next = 0;
  const messages = new Map();
  const stored = {};
  const folders = new Map([["account1://", { id: "account1://", name: "root" }]]);
  const header = (id) => ({ ...messages.get(id) });
  const api = {
    stored,
    log: [],
    put(folderId, { subject = "", tags = [], mid = `m${next}@x`, date = new Date(1000), author = "a@x" } = {}) {
      next += 1;
      messages.set(next, { id: next, folder: { id: folderId }, subject, tags: [...tags], headerMessageId: mid, date, author });
      return next;
    },
    in: (folderId) => [...messages.values()].filter((m) => m.folder.id === folderId).map((m) => m.subject),
    i18n: { getMessage: (name) => name },
    storage: {
      local: {
        get: async (key) => (key in stored ? { [key]: structuredClone(stored[key]) } : {}),
        set: async (values) => void Object.assign(stored, structuredClone(values)),
      },
    },
    accounts: { list: async () => [{ type: "local", rootFolder: folders.get("account1://") }] },
    folders: {
      get: async (id) => folders.get(id) ?? Promise.reject(new Error("absent")),
      getSubFolders: async (parent) => [...folders.values()].filter((f) => f.parent === parent),
      create: async (parent, name) => {
        const folder = { id: `${parent}/${name}`, name, parent };
        folders.set(folder.id, folder);
        return folder;
      },
    },
    mailTabs: {
      query: async () => [{ tabId: 1 }],
      update: async (tabId, { displayedFolderId }) => {
        if (tabId !== 1) throw new Error(`Invalid mail tab ID: ${tabId}`);
        api.shownFolder = displayedFolderId;
      },
    },
  };
  api.messages = {
    tags: { list: async () => [], create: async () => {} },
    list: async (folderId) => ({
      id: null,
      messages: [...messages.values()].filter((m) => m.folder.id === folderId).map((m) => header(m.id)),
    }),
    delete: async (ids, options) => {
      api.log.push(["delete", ids, options]);
      for (const id of ids) messages.delete(id);
    },
    update: async (id, patch) => void Object.assign(messages.get(id), patch),
    get: async (id) => header(id),
    query: async ({ folderId, fromDate, toDate }) => ({
      id: null,
      messages: [...messages.values()]
        .filter((m) => m.folder.id === folderId && m.date >= fromDate && m.date <= toDate)
        .map((m) => header(m.id)),
    }),
    copy: async (ids, folderId) => {
      for (const id of ids) {
        const { subject, tags, headerMessageId: mid, date, author } = messages.get(id);
        api.put(folderId, { subject, tags, mid, date, author });
      }
    },
    import: async (file, folderId, properties) => {
      const text = await file.text();
      const mid = /^Message-ID: <(.*)>/m.exec(text)?.[1] ?? `gen${next}`;
      if ([...messages.values()].some((m) => m.folder.id === folderId && m.headerMessageId === mid)) {
        throw new Error("Destination folder already contains a message with id");
      }
      api.log.push(["import", text]);
      const id = api.put(folderId, { subject: /^Subject: (.*)$/m.exec(text)?.[1], tags: properties.tags, mid });
      return header(id);
    },
  };
  api.all = () => [...messages.values()];
  return api;
}
