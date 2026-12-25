"""Les essais dans un vrai Thunderbird, contre `dev/demo --name thunderbird` (serveur et Dovecot d'essai).

    run.py <thunderbird> <paquet.xpi> <version> [--policy]

Lancé par `dev/thunderbird e2e <version>`. Captures dans shots/<version>/.
"""

import contextlib
import email
import email.policy
import hashlib
import imaplib
import json
import os
import socket
import subprocess
import sys
import threading
import time
import traceback
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from harness import Thunderbird  # noqa: E402

BINARY, XPI, VERSION = sys.argv[1:4]
ID = "arcmail@selfhostr.io"
API, ADMIN_API = "http://127.0.0.1:21476", "http://127.0.0.1:21477"
PROXY = 21478
LOGIN, PASSWORD = "admin@example.com", "arcmail-demo"
USER = f"essai-{VERSION.split('.')[0]}@thunderbird.test"
DOVECOT = os.environ["DOVECOT"]


def bridge_address():
    """L'adresse de la VM vers le Dovecot d'essai. Jamais 127.0.0.1 : Thunderbird y tolère le HTTP qu'il
    réécrit en HTTPS partout ailleurs, et l'essai passerait à côté du cas réel."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.connect((DOVECOT, 143))
        address = s.getsockname()[0]
    assert not address.startswith("127."), address
    return address


HOST = bridge_address()
SERVER = f"http://{HOST}:{PROXY}"
SHOTS = f"/w/shots/{VERSION.split('.')[0]}"
RESULTS = []


def ok(what, condition, detail=""):
    RESULTS.append((what, bool(condition)))
    print(f"{'ok ' if condition else 'ÉCHEC'} {what} {detail}", flush=True)


# ----- un relais, pour arrêter « le serveur » sans toucher à la démonstration -----


class Proxy:
    def __init__(self):
        self.listener = None
        self.open = []

    def start(self):
        self.listener = socket.create_server((HOST, PROXY))
        threading.Thread(target=self.accept, args=(self.listener,), daemon=True).start()

    def accept(self, listener):
        while True:
            try:
                client, _ = listener.accept()
                upstream = socket.create_connection(("127.0.0.1", 21476))
            except OSError:
                return
            self.open += [client, upstream]
            for a, b in ((client, upstream), (upstream, client)):
                threading.Thread(target=self.pipe, args=(a, b), daemon=True).start()

    @staticmethod
    def pipe(a, b):
        try:
            while data := a.recv(65536):
                b.sendall(data)
        except OSError:
            pass
        for s in (a, b):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def stop(self):
        # `shutdown` avant `close` : sinon l'écoute survit dans le fil qui attend.
        for s in [self.listener, *self.open]:
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            s.close()
        self.open = []


# ----- l'API, avec un jeton, pour savoir ce qu'on doit retrouver -----


def call(base, path, body=None, token=None, raw=None):
    headers = {"authorization": f"Bearer {token}"} if token else {}
    data = raw
    if body is not None:
        data = json.dumps(body).encode()
        headers["content-type"] = "application/json"
    elif raw is not None:
        headers["content-type"] = "application/octet-stream"
    with urllib.request.urlopen(urllib.request.Request(base + "/api/v1" + path, data, headers), timeout=300) as answer:
        content = answer.read()
        return content if path.endswith("/raw") else json.loads(content or b"null")


TOKEN = call(API, "/auth/login", {"login": LOGIN, "password": PASSWORD})["token"]
TENANT = call(API, "/auth/me", token=TOKEN)["tenants"][0]["id"]


def server_hits(**query):
    return call(API, f"/tenants/{TENANT}/search", {"limit": 50, "sort": "relevance", **query}, TOKEN)


def original(message):
    return call(API, f"/tenants/{TENANT}/messages/{message}/raw", token=TOKEN)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def big_message():
    """Un original de 30 Mio dans une archive d'import du serveur d'essai, une fois."""
    if server_hits(text="tardigrade")["total"]:
        return
    admin = call(ADMIN_API, "/auth/login", {"login": LOGIN, "password": PASSWORD})["token"]
    archive = call(ADMIN_API, f"/tenants/{TENANT}/archives", token=admin)[0]
    target = call(ADMIN_API, f"/tenants/{TENANT}/accounts/{archive['account']}/archives",
                  {"name": "Gros", "import_only": True}, admin)["id"]  # fmt: skip
    message = email.message.EmailMessage()
    message["From"], message["To"] = "scan@example.com", "bob@example.com"
    message["Subject"] = "Plans tardigrade"
    message["Date"] = "Tue, 03 Mar 2015 10:11:12 +0100"
    message["Message-ID"] = "<tardigrade@example.com>"
    message.set_content("Les plans en pièce jointe : tardigrade.")
    message.add_attachment(os.urandom(30 * 1024 * 1024), maintype="application", subtype="octet-stream", filename="plans.bin")
    call(ADMIN_API, f"/tenants/{TENANT}/archives/{target}/import?format=eml", token=admin,
         raw=message.as_bytes(policy=email.policy.SMTP))  # fmt: skip
    deadline = time.monotonic() + 300
    while not server_hits(text="tardigrade")["total"]:
        assert time.monotonic() < deadline, "le gros message n'est pas indexé"
        time.sleep(1)


# ----- le Dovecot d'essai -----


def imap():
    box = imaplib.IMAP4(DOVECOT, 143, timeout=60)
    box.login(USER, "imap-demo")
    return box


def server_folder(name):
    """(drapeaux, date interne, octets) de chaque message du dossier, lus sur le serveur."""
    box = imap()
    count = int(box.select(f'"{name}"')[1][0])
    found = []
    for n in range(1, count + 1):
        answer = box.fetch(str(n), "(FLAGS INTERNALDATE BODY.PEEK[])")[1]
        found.append((imaplib.ParseFlags(answer[0][0]), imaplib.Internaldate2tuple(answer[0][0]), answer[0][1]))
    box.logout()
    return found


def empty_server():
    box = imap()
    for name in ("INBOX", "Sent", "Trash", "Essai"):
        box.create(name)
        # Thunderbird ne montre que les dossiers abonnés.
        box.subscribe(name)
        if int(box.select(f'"{name}"')[1][0] or 0):
            box.store("1:*", "+FLAGS", "\\Deleted")
            box.expunge()
    message = (b"From: moi@example.com\r\nTo: " + USER.encode() + b"\r\nSubject: Mon propre courrier\r\n"
               b"Date: Tue, 01 Dec 2026 09:00:00 +0100\r\nMessage-ID: <perso@example.com>\r\n\r\nA moi.\r\n")  # fmt: skip
    box.append("INBOX", None, None, message)
    box.logout()


# ----- Thunderbird -----

EXT_PAGE = """[...Services.wm.getEnumerator(null)].flatMap(w => [...w.document.querySelectorAll('browser')])
  .find(b => b.currentURI?.spec.startsWith('moz-extension:') && b.currentURI.filePath === '/%s')"""
# L'onglet de réglage et la fenêtre de recherche sont la même page : l'un porte `?setup`.
def ext_search(query):
    return f"""[...Services.wm.getEnumerator(null)].flatMap(w => [...w.document.querySelectorAll('browser')])
      .find(b => b.currentURI?.spec.startsWith('moz-extension:') && b.currentURI.spec.endsWith('/search.html{query}'))"""


SEARCH = ext_search("")
SETUP = ext_search("?setup")
PICKER = EXT_PAGE % "folder.html"
LOGIN_PAGE = f"""[...Services.wm.getEnumerator(null)].flatMap(w => [...w.document.querySelectorAll('browser')])
  .find(b => b.currentURI?.spec.startsWith('{SERVER}'))"""

FOLDERS = """
const { MailServices } = ChromeUtils.importESModule("resource:///modules/MailServices.sys.mjs");
const { MailUtils } = ChromeUtils.importESModule("resource:///modules/MailUtils.sys.mjs");
const find = (path) => {
  const [server, ...names] = path.split("/");
  let folder = server === "local" ? MailServices.accounts.localFoldersServer.rootFolder
    : MailServices.accounts.accounts.map(a => a.incomingServer).find(s => s.type === "imap").rootFolder;
  for (const name of names) { folder = folder.containsChildNamed(name) ? folder.getChildNamed(name) : null; if (!folder) break; }
  return folder;
};
const headers = (folder) => [...folder.messages];
"""


class Run:
    def __init__(self, tb):
        self.tb = tb

    def js(self, body, *args):
        return self.tb.m.js(FOLDERS + body, *args)

    def results_path(self):
        return self.js("""
          const root = find("local/Arcmail");
          return root ? "local/Arcmail/" + [...root.subFolders][0]?.name : null;""")

    def list(self, path):
        return self.js("""
          const folder = find(args[0]);
          return folder ? headers(folder).map(h => ({ subject: h.mime2DecodedSubject, id: h.messageId, read: h.isRead })) : [];""", path)

    def local_bytes(self, path):
        """Les octets gardés dans le dossier local, sans les lignes X-Mozilla que Thunderbird y ajoute."""
        import base64

        found = self.js("""
          const folder = find(args[0]);
          const out = [];
          for (const h of headers(folder)) {
            const stream = folder.getMsgInputStream(h, {});
            const binary = Cc["@mozilla.org/binaryinputstream;1"].createInstance(Ci.nsIBinaryInputStream);
            binary.setInputStream(stream);
            let left = h.messageSize, data = "";
            while (left > 0) { const n = Math.min(left, binary.available(), 65536); if (!n) break; data += binary.readBytes(n); left -= n; }
            stream.close();
            out.push(btoa(data));
          }
          return out;""", path)
        messages = []
        for text in found:
            data = base64.b64decode(text)
            while data.startswith(b"X-Mozilla-"):
                data = data[data.index(b"\n") + 1 :]
            messages.append(data)
        return messages

    # La fenêtre de l'extension.
    def state(self):
        return self.tb.page(SEARCH, """(w) => ({ phase: w.document.body.dataset.phase ?? "",
          count: w.document.getElementById("count").textContent, error: w.document.getElementById("error").textContent,
          note: w.document.getElementById("note").textContent })""")

    def phase(self, wanted="done", seconds=240):
        try:
            self.tb.wait(lambda: self.state()["phase"] == wanted, f"recherche {wanted}", seconds)
        except AssertionError as e:
            raise AssertionError(f"{e} : {self.state()}") from None
        return self.state()

    def fill(self, field, text, page=SEARCH):
        self.tb.click(page, f"#{field}")
        self.tb.key("ctrl+a")
        if text:
            self.tb.type(text)
        else:
            self.tb.key("Delete")

    def search(self, text):
        self.tb.page(SEARCH, "(w) => { w.document.body.dataset.phase = ''; }")
        self.fill("text", text)
        self.tb.key("Return")

    def choose_client(self):
        self.tb.page(SEARCH, """(w, id) => { const s = w.document.getElementById("tenant"); s.value = id;
          s.dispatchEvent(new w.Event("change", { bubbles: true })); }""", TENANT)
        time.sleep(1)

    def open_window(self):
        self.tb.wait(lambda: self.js("""
          const b = Services.wm.getMostRecentWindow("mail:3pane").document.querySelector('[extension="arcmail@selfhostr.io"] button, button[extension="arcmail@selfhostr.io"], [data-extensionid="arcmail@selfhostr.io"]');
          if (!b) return false; const r = b.getBoundingClientRect(); return r.width > 0;"""), "bouton Arcmail")
        x, y = self.js("""
          const w = Services.wm.getMostRecentWindow("mail:3pane"); w.focus();
          const b = w.document.querySelector('[extension="arcmail@selfhostr.io"] button, button[extension="arcmail@selfhostr.io"], [data-extensionid="arcmail@selfhostr.io"]');
          const r = b.getBoundingClientRect(); return [w.mozInnerScreenX + r.x + r.width / 2, w.mozInnerScreenY + r.y + r.height / 2];""")
        self.tb.xdo("mousemove", int(x), int(y), "click", 1)
        self.tb.wait(lambda: self.js(f"return !!({SEARCH}) || !!({SETUP})"), "Arcmail")
        time.sleep(1)

    def place(self):
        """La fenêtre d'Arcmail à droite, pour voir la liste à côté."""
        self.js(f"""const b = {SEARCH}; const w = (b?.documentGlobal ?? b?.ownerGlobal)?.top; w?.moveTo(990, 90); w?.resizeTo(440, 700);""")

    def allow(self):
        """Le bouton « Autoriser » de la demande de permission."""
        script = """
          for (const w of Services.wm.getEnumerator(null)) {
            const b = w.document.querySelector("popupnotification .popup-notification-primary-button, #addon-webext-permissions-notification .popup-notification-primary-button");
            const r = b?.getBoundingClientRect();
            if (r?.width) return [b.screenX + r.width / 2, b.screenY + r.height / 2];
          }
          return null;"""
        x, y = self.tb.wait(lambda: self.js(script), "demande de permission")
        self.tb.shot(f"{SHOTS}/permission.png")
        self.tb.xdo("mousemove", int(x), int(y), "click", 1)

    def sign_in(self, shot=None):
        self.tb.wait(lambda: self.tb.locate(LOGIN_PAGE, "input"), "page de connexion")
        time.sleep(0.5)
        if shot:
            self.tb.shot(shot)
        self.tb.click(LOGIN_PAGE, "input")
        self.tb.type(LOGIN)
        self.tb.key("Tab")
        self.tb.type(PASSWORD)
        self.tb.key("Return")

    # La fenêtre principale.
    def show(self, path):
        self.js("""
          const w = Services.wm.getMostRecentWindow("mail:3pane"); w.focus();
          w.document.getElementById("tabmail").currentAbout3Pane.displayFolder(find(args[0]).URI);""", path)
        time.sleep(1.5)

    def rows(self):
        """Centre à l'écran des lignes de la liste des messages."""
        return self.js("""
          const about = Services.wm.getMostRecentWindow("mail:3pane").document.getElementById("tabmail").currentAbout3Pane;
          return [...about.threadTree.table.body.rows].map(row => { const r = row.getBoundingClientRect();
            return [about.mozInnerScreenX + Math.min(r.x + 200, r.right - 20), about.mozInnerScreenY + r.y + r.height / 2]; });""")

    def tree_row(self, path):
        return self.js("""
          const about = Services.wm.getMostRecentWindow("mail:3pane").document.getElementById("tabmail").currentAbout3Pane;
          const uri = find(args[0]).URI;
          const row = [...about.folderTree.querySelectorAll("li")].find(li => li.uri === uri);
          row.scrollIntoView({ block: "nearest" });
          const r = row.querySelector(".container").getBoundingClientRect();
          return [about.mozInnerScreenX + r.x + r.width / 2, about.mozInnerScreenY + r.y + r.height / 2];""", path)

    def click_row(self, index, button=1, modifier=None):
        x, y = self.rows()[index]
        self.tb.xdo("mousemove", int(x), int(y))
        time.sleep(0.2)
        if modifier:
            self.tb.xdo("keydown", modifier)
        self.tb.xdo("click", button)
        if modifier:
            self.tb.xdo("keyup", modifier)
        time.sleep(0.8)

    def drag(self, index, path):
        """Un vrai glisser à la souris d'une ligne de la liste vers un dossier."""
        x, y = self.rows()[index]
        tx, ty = self.tree_row(path)
        self.tb.xdo("mousemove", int(x), int(y), "mousedown", 1)
        for step in range(1, 16):
            self.tb.xdo("mousemove", int(x + (tx - x) * step / 15), int(y + (ty - y) * step / 15))
            time.sleep(0.05)
        time.sleep(0.5)
        self.tb.xdo("mouseup", 1)
        time.sleep(3)

    def list_shown(self):
        """Les objets des lignes affichées, dans l'ordre de la liste."""
        return self.js("""
          const about = Services.wm.getMostRecentWindow("mail:3pane").document.getElementById("tabmail").currentAbout3Pane;
          return Array.from({ length: about.gDBView.rowCount }, (_, i) => about.gDBView.getMsgHdrAt(i).mime2DecodedSubject);""")

    def menu_restore(self, index):
        self.click_row(index, button=3)
        script = """
          const about = Services.wm.getMostRecentWindow("mail:3pane").document.getElementById("tabmail").currentAbout3Pane;
          const item = [...about.document.querySelectorAll("menuitem")].find(m => m.label === args[0] && !m.hidden);
          if (!item) return null;
          const popup = item.closest("menupopup");
          if (popup.state !== "open") return null;
          const r = item.getBoundingClientRect();
          return [item.screenX + r.width / 2, item.screenY + r.height / 2];"""
        x, y = self.tb.wait(lambda: self.js(script, "Remettre dans un dossier"), "entrée « Remettre dans un dossier »", 15)
        self.tb.shot(f"{SHOTS}/menu.png")
        self.tb.xdo("mousemove", int(x), int(y), "click", 1)

    def pick(self, account_folder):
        self.tb.wait(lambda: self.js(f"return !!({PICKER})"), "choix du dossier")
        time.sleep(1)
        kind, name = account_folder
        x, y = self.tb.wait(lambda: self.tb.page(PICKER, """(w, kind, name) => {
            let account = null;
            for (const li of w.document.querySelectorAll("#folders li")) {
              if (li.className === "account") { account = li.textContent; continue; }
              const button = li.firstChild;
              if ((account.includes("@") ? "imap" : "local") === kind && button.textContent === name) {
                button.scrollIntoView({ block: "nearest" });
                const r = button.getBoundingClientRect();
                return [w.mozInnerScreenX + r.x + 30, w.mozInnerScreenY + r.y + r.height / 2];
              }
            }
            return null; }""", kind, name), f"dossier {name}")
        self.tb.shot(f"{SHOTS}/choix-dossier.png")
        self.tb.xdo("mousemove", int(x), int(y), "click", 1)
        self.tb.wait(lambda: self.tb.page(PICKER, "(w) => w.document.body.dataset.done !== undefined"), "remise", 120)
        text = self.tb.page(PICKER, "(w) => w.document.getElementById('status').textContent")
        self.js(f"(({PICKER}).documentGlobal ?? ({PICKER}).ownerGlobal).top.close();")
        time.sleep(1.5)
        return text

    def compose(self, key):
        self.tb.key(key)
        value = self.tb.wait(lambda: self.js("""
          const w = [...Services.wm.getEnumerator("msgcompose")][0];
          if (!w?.gMsgCompose || !w.document.getElementById("messageEditor")?.contentDocument?.body?.textContent) return null;
          const f = w.gMsgCompose.compFields;
          return { to: f.to, subject: w.document.getElementById("msgSubject").value,
            body: w.document.getElementById("messageEditor").contentDocument.body.textContent,
            attachments: [...w.document.querySelectorAll("#attachmentBucket richlistitem")].map(i => i.attachment.name) };"""), "rédaction")
        time.sleep(1)
        value["to"] = self.js("""const w = [...Services.wm.getEnumerator("msgcompose")][0];
          return [...w.document.querySelectorAll("#toAddrContainer mail-address-pill")].map(p => p.fullAddress).join(", ");""")
        self.tb.shot(f"{SHOTS}/{key.replace('+', '-')}.png")
        self.js("""for (const w of Services.wm.getEnumerator("msgcompose")) { w.gContentChanged = false; w.gMsgCompose.bodyModified = false; w.close(); }""")
        time.sleep(1.5)
        return value


def accounts(tb):
    tb.m.js("""
      const { MailServices } = ChromeUtils.importESModule("resource:///modules/MailServices.sys.mjs");
      if (!MailServices.accounts.accounts.some(a => a.incomingServer.type === "none")) MailServices.accounts.createLocalMailAccount();
      const account = MailServices.accounts.createAccount();
      const identity = MailServices.accounts.createIdentity(); identity.email = args[1]; identity.fullName = "Essai";
      account.addIdentity(identity);
      const server = MailServices.accounts.createIncomingServer(args[1], args[0], "imap");
      server.port = 143; server.password = "imap-demo"; server.socketType = 0; server.authMethod = 3;
      account.incomingServer = server; MailServices.accounts.defaultAccount = account;
      server.performExpand(null);
      const local = MailServices.accounts.localFoldersServer.rootFolder;
      if (!local.containsChildNamed("Perso")) local.createSubfolder("Perso", null);
    """, DOVECOT, USER)


STAGE = "local/Arcmail/Remise en cours"


def unmarked(raw):
    """Le message sans les lignes que Thunderbird pose en tête, et leurs noms."""
    added = []
    while raw.startswith(b"X-Mozilla-"):
        line, raw = raw.split(b"\n", 1)
        added.append(line.split(b":")[0].decode())
    return raw, added


def report(tb):
    """Ce que l'extension a dit dans la console : jamais de contenu de message."""
    try:
        lines = [line for line in tb.console() if "Arcmail" in line or "moz-extension" in line]
        print("console :", *[line[:600] for line in lines[-8:]], sep="\n  ")
    except Exception as e:  # noqa: BLE001
        print("console illisible", e)


@contextlib.contextmanager
def step(tb, name):
    try:
        yield
    except Exception as e:  # noqa: BLE001
        traceback.print_exc()
        subprocess.run(["import", "-window", "root", f"{SHOTS}/echec-{name}.png"], check=False)
        ok(f"étape « {name} »", False, str(e)[:300])
        report(tb)
        try:
            tb.m.js("""for (const w of Services.wm.getEnumerator("msgcompose")) { w.gContentChanged = false; w.close(); }""")
            tb.key("Escape")
        except Exception:  # noqa: BLE001
            pass


def snapshot(run):
    """Tout ce qui n'est pas notre dossier de résultats : serveur IMAP et dossier local « Perso »."""
    server = {name: sorted(sha(f[2]) for f in server_folder(name)) for name in ("INBOX", "Essai", "Trash", "Sent")}
    return {**server, "Perso": sorted(sha(b) for b in run.local_bytes("local/Perso"))}


def scenario():
    os.makedirs(SHOTS, exist_ok=True)
    empty_server()
    big_message()
    proxy = Proxy()
    proxy.start()
    tb = Thunderbird(BINARY, "/tmp/profile", "/tmp/tb.log")
    prefs = {"intl.locale.requested": "fr", "mail.server.default.check_new_mail": True}
    tb.start(prefs)
    run = Run(tb)
    if os.path.exists(f"/dl/fr-{VERSION}.xpi"):
        tb.install(f"/dl/fr-{VERSION}.xpi", temporary=False)
        tb.quit()
        tb.start(prefs)
    accounts(tb)

    ok("installation du paquet non signé (depuis le fichier, permanente)", tb.install(XPI, temporary=False) == ID)
    time.sleep(2)
    run.open_window()
    tb.wait(lambda: tb.locate(SETUP, "#address"), "onglet de réglage")
    tb.shot(f"{SHOTS}/adresse.png")
    run.fill("address", SERVER, SETUP)
    warned = tb.wait(lambda: tb.page(SETUP, """(w) => !w.document.getElementById("cleartext").hidden"""), "avertissement", 10)
    ok("adresse en http : avertissement visible avant de se connecter", warned)
    tb.shot(f"{SHOTS}/en-clair.png")
    tb.key("Return")
    run.allow()
    run.sign_in(f"{SHOTS}/connexion.png")
    tb.wait(lambda: tb.locate(SEARCH, "#text"), "recherche affichée")
    ok("adresse réglée, permission donnée, connexion par la page du serveur", True)
    origins = run.js("""
      const { ExtensionPermissions } = ChromeUtils.importESModule("resource://gre/modules/ExtensionPermissions.sys.mjs");
      return (await ExtensionPermissions.get("arcmail@selfhostr.io")).origins;""")
    ok("permission pour cette seule adresse", origins == [f"http://{HOST}/*"], str(origins))
    run.place()

    # Deux clients : rien n'est choisi d'office.
    picker = """(w) => ({ value: w.document.getElementById("tenant").value,
      shown: !w.document.getElementById("tenantRow").hidden })"""
    value = tb.page(SEARCH, picker)
    ok("plusieurs clients : choix montré, aucun pris d'office", value == {"value": "", "shown": True}, str(value))
    run.search("devis")
    tb.wait(lambda: "client" in run.state()["error"], "demande du client", 15)
    ok("sans client choisi, pas de recherche", not run.list(run.results_path() or "local/Perso"), run.state()["error"])
    run.choose_client()

    results = "local/Arcmail/Résultats de recherche"
    expected = server_hits(text="devis")
    originals = {sha(original(h["id"])): original(h["id"]) for h in expected["hits"]}

    with step(tb, "recherche"):
        # Recherche rapide : les résultats sont de vrais messages, entiers, dans la vraie liste.
        run.search("devis")
        state = run.phase()
        results = run.results_path() or results
        listed = run.list(results)
        duplicates = int(state["note"].split()[0]) if "identifiant" in state["note"] else 0
        ok("recherche rapide : 50 résultats moins les doublons", len(listed) == 50 - duplicates, f"{len(listed)} dans la liste, « {state['count']} » {state['note']}")
        shown = run.js("""return Services.wm.getMostRecentWindow("mail:3pane").document.getElementById("tabmail").currentAbout3Pane.gFolder?.URI === find(args[0]).URI;""", results)
        ok("Thunderbird affiche le dossier des résultats, dès la première recherche", shown and "Dossiers locaux" not in state["note"], results)
        ok("résultats marqués lus", all(m["read"] for m in listed))
        wanted = {sha(original(h["id"])) for h in expected["hits"]}
        kept = [sha(b) for b in run.local_bytes(results)]
        ok("contenu identique à l'original, à l'octet près (hors lignes X-Mozilla du dossier local)", kept and set(kept) <= wanted,
           f"{sum(k in wanted for k in kept)}/{len(kept)}")  # fmt: skip
        time.sleep(1)
        run.click_row(0)
        tb.shot(f"{SHOTS}/resultats.png")

    with step(tb, "plus"):
        tb.click(SEARCH, "#more")
        tb.wait(lambda: run.state()["phase"] != "done", "page suivante", 10)
        state = run.phase()
        ok("« Afficher plus » ajoute la page suivante", len(run.list(results)) > 80, f"{len(run.list(results))} « {state['count']} » {state['note']}")

    with step(tb, "repondre"):
        # Répondre et transférer : ceux de Thunderbird.
        run.show(results)
        run.click_row(1)
        first = run.js("""const w = Services.wm.getMostRecentWindow("mail:3pane").document.getElementById("tabmail").currentAbout3Pane;
          return w.gDBView.hdrForFirstSelectedMessage.mime2DecodedSubject;""")
        reply = run.compose("ctrl+r")
        ok("Répondre (natif)", reply["subject"].startswith("Re:") and reply["to"], f"{reply['subject']!r} à {reply['to']!r} (« {first} »)")
        run.click_row(1)
        forward = run.compose("ctrl+l")
        ok("Transférer (natif)", forward["subject"].startswith(("Fwd:", "Tr")), forward["subject"])

    with step(tb, "avancee"):
        # Un message avec pièce jointe : recherche avancée.
        tb.click(SEARCH, "#advancedToggle")
        run.fill("text", "")
        tb.page(SEARCH, """(w) => { w.document.body.dataset.phase = ''; w.document.getElementById("attachment").checked = true;
          w.document.getElementById("dateFrom").value = "2025-01-01"; }""")
        run.fill("from", "favre")
        tb.shot(f"{SHOTS}/recherche-avancee.png")
        tb.key("Return")
        state = run.phase()
        listed = run.list(results)
        since = server_hits(text="", **{"from": "favre", "has_attachment": True, "date_from": "2024-12-31T23:00:00Z", "sort": "newest"})
        ok("recherche avancée (de, date, pièce jointe) : ancienne page vidée, mêmes messages que l'API", len(listed) > 0 and len(listed) == len(since["hits"]) - (int(state["note"].split()[0]) if "identifiant" in state["note"] else 0),
           f"{len(listed)} / {since['total']} « {state['count']} »")  # fmt: skip
        run.show(results)
        run.click_row(0)
        forward = run.compose("ctrl+l")
        ok("Transférer garde la pièce jointe", forward["attachments"] or "pièce" in forward["body"].lower(), str(forward["attachments"]))

    with step(tb, "dossier"):
        # Archive et dossier choisis.
        tb.page(SEARCH, """(w) => { w.document.getElementById("attachment").checked = false; w.document.getElementById("dateFrom").value = ""; }""")
        run.fill("from", "")
        tb.page(SEARCH, """(w) => { const a = w.document.getElementById("archive"); a.selectedIndex = 1; a.dispatchEvent(new w.Event("change", { bubbles: true })); }""")
        tb.wait(lambda: tb.page(SEARCH, "(w) => w.document.getElementById('folder').options.length > 1"), "dossiers de l'archive")
        tb.page(SEARCH, "(w) => { w.document.getElementById('folder').selectedIndex = 1; w.document.body.dataset.phase = ''; }")
        tb.click(SEARCH, "button.primary.icon")
        state = run.phase()
        ok("recherche dans un dossier de l'archive", len(run.list(results)) > 0, state["count"])
        tb.page(SEARCH, "(w) => { w.document.getElementById('archive').selectedIndex = 0; w.document.getElementById('folder').replaceChildren(); }")
        tb.click(SEARCH, "#advancedToggle")

    with step(tb, "remettre-menu"):
        # Remettre : par le menu, et par glisser.
        run.search("devis")
        run.phase()

        def check_server(folder, count, what):
            found = run.tb.wait(lambda: (lambda f: f if len(f) >= count else None)(server_folder(folder)), what, 60)
            exact = [f for f in found if sha(unmarked(f[2])[0]) in originals]
            seen = all(b"\\Seen" in f[0] for f in exact)
            dates = all(abs(time.mktime(f[1]) - email.utils.parsedate_to_datetime(email.message_from_bytes(unmarked(f[2])[0])["Date"]).timestamp()) < 2 for f in exact)
            added = sorted({name for f in found for name in unmarked(f[2])[1]})
            keywords = [f[0] for f in found if b"arcmail_resultat" in f[0]]
            assert not keywords, f"mot-clé resté sur le serveur : {keywords}"
            return found, len(exact), seen, dates, added

        run.show(results)
        run.click_row(0)
        run.menu_restore(0)
        message = run.pick(("imap", "Essai"))
        found, exact, seen, dates, added = check_server("Essai", 1, "remise par le menu")
        ok("menu « Remettre dans un dossier » (IMAP) : original intact après les lignes X-Mozilla", exact == 1 and added == ["X-Mozilla-Keys"], f"{message} {added}")
        ok("menu : marqué lu sur le serveur", seen)
        ok("menu : date interne du serveur égale à celle du message", dates, str([time.strftime('%F %T', f[1]) for f in found]))

        run.show(results)
        run.click_row(1)
        run.click_row(3, modifier="shift")
        run.menu_restore(2)
        message = run.pick(("imap", "Essai"))
        found, exact, seen, dates, added = check_server("Essai", 4, "remise d'une sélection")
        ok("sélection de 3 mails par le menu : tous remis, intacts, lus, à leur date", exact == 4 and seen and dates, f"{message} ({exact}/{len(found)})")
        tb.wait(lambda: not run.list(STAGE), "dossier de passage vidé", 30)
        ok("dossier de passage vide après les remises", True)
        run.show(results)
        run.click_row(0)
        run.menu_restore(0)
        message = run.pick(("imap", "Essai"))
        ok("remis une seconde fois : « déjà dans ce dossier », pas de doublon", len(server_folder("Essai")) == 4 and "0 sur 1" in message, message)

        run.show(results)
        run.click_row(0)
        run.menu_restore(0)
        message = run.pick(("local", "Perso"))
        local = run.local_bytes("local/Perso")
        ok("menu : remise dans un dossier local, à l'octet près", len(local) == 1 and sha(local[0]) in originals, message)

    with step(tb, "glisser"):
        run.show(results)
        subject = run.list(results)
        run.click_row(5)
        run.drag(5, "imap/INBOX")
        found = tb.wait(lambda: (lambda f: f if len(f) >= 2 else None)(server_folder("INBOX")), "glisser vers la boîte", 60)
        dragged = [f for f in found if b"perso@example.com" not in f[2]]
        content = dragged[0][2] if dragged else b""
        added = []
        while content.startswith(b"X-Mozilla-"):
            line, content = content.split(b"\n", 1)
            added.append(line.split(b":")[0].decode())
        ok("glisser vers un dossier IMAP (natif) : original intact après les lignes X-Mozilla", len(dragged) == 1 and sha(content) in originals,
           f"{len(dragged)} ; lignes ajoutées par Thunderbird : {added}")  # fmt: skip
        ok("glisser : marqué lu sur le serveur", dragged and b"\\Seen" in dragged[0][0], str(dragged[0][0] if dragged else ""))
        with open(f"{SHOTS}/glisser.eml", "wb") as file:
            file.write(dragged[0][2] if dragged else b"")

    with step(tb, "menage"):
        # Ce que la personne met dans notre dossier reste ; nos copies sorties et revenues aussi.
        results_uri = results
        run.js("find('imap/INBOX').updateFolder(null);")
        tb.wait(lambda: run.js("return headers(find('imap/INBOX')).some(h => h.messageId === 'perso@example.com');"), "boîte relevée", 60)
        run.js("""
          const from = find("imap/INBOX"), to = find(args[0]);
          const mine = headers(from).filter(h => h.messageId === "perso@example.com");
          MailServices.copy.copyMessages(from, mine, to, false, null, null, false);
        """, results_uri)
        tb.wait(lambda: any(m["id"] == "perso@example.com" for m in run.list(results)), "courrier personnel copié", 60)
        run.show(results)
        before = len(run.list("local/Perso"))
        run.drag(1, "local/Perso")
        tb.wait(lambda: len(run.list("local/Perso")) > before, "résultat glissé dehors", 60)
        back = run.js("""
          const from = find("local/Perso"), to = find(args[0]);
          const moved = headers(from).slice(-1);
          const id = moved[0].messageId, tags = moved[0].getStringProperty("keywords");
          MailServices.copy.copyMessages(from, moved, to, true, null, null, false);
          return { id, tags };""", results_uri)
        tb.wait(lambda: len(run.list("local/Perso")) == before, "résultat revenu", 60)
        time.sleep(3)
        ok("un résultat sorti du dossier perd l'étiquette « Arcmail »", "arcmail" not in back["tags"], repr(back["tags"]))
        untouched = snapshot(run)
        run.search("facture")
        run.phase()
        now = run.list(results)
        ids = [m["id"] for m in now]
        ok("nouvelle recherche : le courrier personnel glissé dans les résultats reste", "perso@example.com" in ids)
        ok("nouvelle recherche : un résultat sorti puis revenu reste", back["id"] in ids or not before >= 0, back["id"])
        ok("nettoyage : aucun message hors de notre dossier touché", snapshot(run) == untouched)
        tb.page(SEARCH, "(w) => w.document.getElementById('clear').click()")
        tb.wait(lambda: len(run.list(results)) == 2, "vider", 60)
        ok("« Vider les résultats » ne laisse que les messages de la personne", snapshot(run) == untouched, str([m["subject"] for m in run.list(results)]))

    with step(tb, "annulation"):
        # Une nouvelle recherche arrête la précédente, et Thunderbird répond pendant ce temps.
        run.search("devis")
        tb.wait(lambda: run.state()["phase"] == "importing", "import en cours", 30)
        started = time.monotonic()
        run.js("return 1")
        lag = time.monotonic() - started
        run.search("tardigrade")
        state = run.phase()
        now = [m["subject"] for m in run.list(results)]
        ok("nouvelle recherche : la précédente est annulée", sum("tardigrade" in s for s in now) == 1 and len(now) == 3, str(now[:5]))
        ok("Thunderbird répond pendant l'import", lag < 1, f"{lag:.2f} s")
        big = [b for b in run.local_bytes(results) if len(b) > 30 * 1024 * 1024]
        hit = server_hits(text="tardigrade")["hits"][0]
        ok("gros message (40 Mio) entier, à l'octet près", len(big) == 1 and sha(big[0]) == sha(original(hit["id"])), f"{len(big[0]) if big else 0} octets")
        run.show(results)
        row = next(i for i, m in enumerate(run.list_shown()) if "tardigrade" in m)
        run.click_row(row)
        run.menu_restore(row)
        message = run.pick(("imap", "Essai"))
        restored = [f for f in server_folder("Essai") if len(f[2]) > 30 * 1024 * 1024]
        content = unmarked(restored[0][2])[0] if restored else b""
        when = time.strftime("%F", restored[0][1]) if restored else ""
        sent = email.utils.parsedate_to_datetime(email.message_from_bytes(content[:4000])["Date"]) if restored else None
        ok("gros message remis en IMAP : intact et à sa date", sha(content) == sha(original(hit["id"])) and abs(time.mktime(restored[0][1]) - sent.timestamp()) < 2,
           f"{len(content)} octets, reçu le {when} « {message} »")  # fmt: skip

    with step(tb, "serveur-arrete"):
        # Serveur arrêté, puis revenu.
        proxy.stop()
        run.search("devis")
        state = run.phase("error", 60)
        ok("serveur arrêté : message clair", "injoignable" in state["error"].lower(), state["error"])
        tb.shot(f"{SHOTS}/serveur-arrete.png")
        proxy.start()
        tb.page(SEARCH, "(w) => { w.document.body.dataset.phase = ''; w.document.getElementById('retry').click(); }")
        run.phase()
        ok("serveur revenu : « Réessayer » reprend", len(run.list(results)) > 40)

    with step(tb, "session"):
        # Session expirée : la page de connexion revient, puis la recherche se fait.
        run.js("Services.cookies.removeAll();")
        run.search("facture")
        run.sign_in()
        state = run.phase()
        ok("session expirée : reconnexion puis résultats", len(run.list(results)) > 40, state["count"])

    with step(tb, "redemarrage"):
        before_quit = snapshot(run)
        # Redémarrage : l'adresse et la session, et les résultats d'avant sont retirés.
        tb.quit()
        tb.start(prefs)
        run = Run(tb)
        tb.wait(lambda: len(run.list(results)) <= 2, "résultats retirés au démarrage", 60)
        ok("au démarrage suivant, seuls restent les messages de la personne", len(run.list(results)) == 2, str([m["subject"] for m in run.list(results)]))
        ok("redémarrage : aucun message hors de notre dossier touché", snapshot(run) == before_quit)
        run.open_window()
        tb.wait(lambda: tb.locate(SEARCH, "#text") or tb.locate(LOGIN_PAGE, "input"), "après redémarrage")
        kept = bool(tb.locate(SEARCH, "#text"))
        print("session après redémarrage :", "gardée" if kept else "redemandée")
        if not kept:
            run.sign_in()
            tb.wait(lambda: tb.locate(SEARCH, "#text"), "recherche affichée")
        time.sleep(1)
        value = tb.page(SEARCH, "(w) => w.document.getElementById('tenant').value")
        ok("après redémarrage : le client choisi est retenu", value == TENANT, value)

    errors = [line for line in open("/tmp/tb.log", errors="replace") if "moz-extension" in line or "Arcmail :" in line]
    if errors:
        print("journal de l'extension :\n" + "".join(errors[:15]))
    tb.quit()
    proxy.stop()


def policy():
    """Déploiement par policies.json : installé d'office, adresse imposée."""
    global current
    os.makedirs(SHOTS, exist_ok=True)
    proxy = Proxy()
    proxy.start()
    tb = current = Thunderbird(BINARY, "/tmp/profile-policy", "/tmp/tb-policy.log")
    tb.start({}, {
        "ExtensionSettings": {ID: {"installation_mode": "force_installed", "install_url": f"file://{XPI}"}},
        "3rdparty": {"Extensions": {ID: {"ServerUrl": SERVER}}},
    })  # fmt: skip
    run = Run(tb)
    accounts(tb)
    run.open_window()
    value = tb.wait(lambda: (lambda v: v if v["value"] else None)(tb.page(SETUP, """(w) => { const a = w.document.getElementById("address");
      return { value: a.value, disabled: a.disabled }; }""")), "adresse imposée")
    ok("stratégie : installé d'office, adresse imposée et grisée", value == {"value": SERVER, "disabled": True}, str(value))
    tb.click(SETUP, "#setup button")
    run.allow()
    run.sign_in()
    tb.wait(lambda: tb.locate(SEARCH, "#text"), "recherche affichée")
    time.sleep(1)
    run.choose_client()
    run.search("devis")
    run.phase()
    ok("stratégie : recherche", len(run.list(run.results_path())) > 40)
    tb.quit()
    proxy.stop()


current = None

if __name__ == "__main__":
    Thunderbird.display()
    try:
        policy() if "--policy" in sys.argv else scenario()
    except Exception as e:  # noqa: BLE001
        traceback.print_exc()
        subprocess.run(["import", "-window", "root", f"{SHOTS}/echec.png"], check=False)
        ok("déroulé complet", False, str(e)[:300])
        if current:
            report(current)
        print("".join(l for l in open("/tmp/tb-policy.log" if "--policy" in sys.argv else "/tmp/tb.log", errors="replace")
                      if "moz-extension" in l or "Arcmail" in l)[-3000:])
    failed = [w for w, good in RESULTS if not good]
    print(f"\n{len(RESULTS) - len(failed)} réussis, {len(failed)} en échec")
    sys.stdout.flush()
    Thunderbird.kill_all()
    os._exit(1 if failed else 0)
