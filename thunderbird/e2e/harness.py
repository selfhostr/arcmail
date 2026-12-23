"""Piloter un vrai Thunderbird sous Xvfb : Marionette pour lire et régler, xdotool pour cliquer et taper."""

import base64
import json
import os
import re
import shutil
import socket
import subprocess
import time


class Marionette:
    def __init__(self, port=2828):
        deadline = time.monotonic() + 90
        while True:
            try:
                self.sock = socket.create_connection(("127.0.0.1", port), timeout=600)
                self.buffer = b""
                self.read()
                break
            except (OSError, ConnectionError):
                if time.monotonic() > deadline:
                    raise
                time.sleep(0.5)
        self.number = 0
        self.call("WebDriver:NewSession", {})
        self.call("WebDriver:SetTimeouts", {"script": 300000})
        self.call("Marionette:SetContext", {"value": "chrome"})

    def read(self):
        while b":" not in self.buffer:
            self.more()
        size, _, self.buffer = self.buffer.partition(b":")
        while len(self.buffer) < int(size):
            self.more()
        data, self.buffer = self.buffer[: int(size)], self.buffer[int(size) :]
        return json.loads(data)

    def more(self):
        chunk = self.sock.recv(1 << 20)
        if not chunk:
            raise ConnectionError("Marionette fermé")
        self.buffer += chunk

    def call(self, name, params):
        self.number += 1
        data = json.dumps([0, self.number, name, params]).encode()
        self.sock.sendall(str(len(data)).encode() + b":" + data)
        _, _, error, result = self.read()
        if error:
            raise RuntimeError(f"{name} : {error.get('message')}\n{error.get('stacktrace', '')}")
        return result

    def js(self, body, *args):
        """Exécute `body` (une fonction asynchrone) dans la fenêtre de Thunderbird."""
        script = (
            "const [args, done] = [Array.from(arguments).slice(0, -1), arguments[arguments.length - 1]];"
            f"(async (...args) => {{ {body} }})(...args).then(v => done({{ok: v === undefined ? null : v}}),"
            " e => done({error: String(e) + '\\n' + (e && e.stack)}));"
        )
        value = self.call(
            "WebDriver:ExecuteAsyncScript", {"script": script, "args": list(args), "sandbox": "system"}
        )["value"]
        if value is None:
            return None
        if "error" in value:
            raise RuntimeError(value["error"])
        return value["ok"]


# Les pages (fenêtre de connexion, fenêtre de l'extension) se lisent par un script de cadre, chargé à chaque
# appel : `eval` y est interdit, le code est donc écrit dans le script lui-même.
FRAME = r"""
(async () => {
  let answer;
  try {
    const value = await (%s)(content, ...%s);
    answer = { ok: value === undefined ? null : JSON.parse(JSON.stringify(value)) };
  } catch (e) {
    answer = { error: String(e) };
  }
  sendAsyncMessage("t:done", { id: %s, ...answer });
})();
"""


class Thunderbird:
    running = []

    @classmethod
    def kill_all(cls):
        """Un essai interrompu ne laisse rien : le suivant parlerait à ce Thunderbird-là."""
        for process in cls.running:
            process.kill()
            process.wait()

    def __init__(self, binary, profile, log):
        self.binary, self.profile, self.log = binary, profile, log
        self.process = None
        self.m = None

    @staticmethod
    def display():
        os.environ["DISPLAY"] = ":99"
        server = subprocess.Popen(
            ["Xvfb", ":99", "-screen", "0", "1440x900x24", "-nolisten", "tcp"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        time.sleep(1)
        # Un gestionnaire de fenêtres, comme sur un poste : focus et empilement en dépendent.
        manager = subprocess.Popen(["openbox"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        Thunderbird.running += [manager, server]
        time.sleep(1)
        return server

    def start(self, prefs=None, policies=None):
        os.makedirs(self.profile, exist_ok=True)
        base = {
            "marionette.port": 2828,
            "mail.provider.suppress_dialog_on_startup": True,
            "mail.spotlight.firstRunDone": True,
            "mail.shell.checkDefaultClient": False,
            "mail.shell.checkDefaultMail": False,
            "mail.winsearch.firstRunDone": True,
            "mailnews.start_page.enabled": False,
            "datareporting.policy.dataSubmissionEnabled": False,
            "app.update.disabledForTesting": True,
            "extensions.update.enabled": False,
            "mail.tabs.drawInTitlebar": False,
            "browser.dom.window.dump.enabled": True,
            "devtools.console.stdout.content": True,
            "mail.openMessageBehavior": 2,
        }
        base.update(prefs or {})
        with open(os.path.join(self.profile, "user.js"), "w") as file:
            for name, value in base.items():
                file.write(f"user_pref({json.dumps(name)}, {json.dumps(value)});\n")
        distribution = os.path.join(os.path.dirname(self.binary), "distribution")
        shutil.rmtree(distribution, ignore_errors=True)
        if policies:
            os.makedirs(distribution)
            with open(os.path.join(distribution, "policies.json"), "w") as file:
                json.dump({"policies": policies}, file)
        self.process = subprocess.Popen(
            [self.binary, "--marionette", "--no-remote", "--profile", self.profile],
            stdout=open(self.log, "a"),
            stderr=subprocess.STDOUT,
            env={**os.environ, "MOZ_REMOTE_ALLOW_SYSTEM_ACCESS": "1", "MOZ_DISABLE_CONTENT_SANDBOX": "1", "LANG": "fr_FR.UTF-8"},
        )
        Thunderbird.running.append(self.process)
        self.m = Marionette()
        self.wait(lambda: self.m.js("return !!Services.wm.getMostRecentWindow('mail:3pane')?.document.getElementById('tabmail')"))
        self.m.js(
            "const w = Services.wm.getMostRecentWindow('mail:3pane'); w.moveTo(0, 0); w.resizeTo(1440, 900);"
        )
        time.sleep(1)

    def quit(self):
        if not self.process:
            return
        try:
            self.m.js("Services.startup.quit(Ci.nsIAppStartup.eForceQuit)")
        except (RuntimeError, ConnectionError, OSError):
            pass
        try:
            self.process.wait(30)
        except subprocess.TimeoutExpired:
            self.process.kill()
        self.process = None

    def wait(self, check, what="", seconds=45):
        deadline = time.monotonic() + seconds
        last = None
        while True:
            try:
                value = check()
                if value:
                    return value
            except RuntimeError as e:
                last = e
            if time.monotonic() > deadline:
                raise AssertionError(f"attente sans fin : {what} {last or ''}")
            time.sleep(0.25)

    def shot(self, path):
        time.sleep(0.6)
        subprocess.run(["import", "-window", "root", path], check=True)

    def xdo(self, *args):
        subprocess.run(["xdotool", *map(str, args)], check=True)

    # ----- dans une page -----

    # Chaque `browser` se désigne par une expression évaluée dans la fenêtre : `FIND` renvoie l'élément.
    def page(self, find, code, *args):
        ident = f"t{time.monotonic_ns()}"
        script = FRAME % (code, json.dumps(args), json.dumps(ident))
        return self.m.js(
            """
            const [find, script, id] = args;
            const browser = eval(find);
            if (!browser) throw new Error("page introuvable");
            const mm = browser.messageManager;
            return await new Promise((resolve, reject) => {
              const timer = setTimeout(() => { mm.removeMessageListener("t:done", on); reject(new Error("page muette")); }, 5000);
              const on = ({ data }) => {
                if (data.id !== id) return;
                clearTimeout(timer);
                mm.removeMessageListener("t:done", on);
                "error" in data ? reject(new Error(data.error)) : resolve(data.ok);
              };
              mm.addMessageListener("t:done", on);
              mm.loadFrameScript("data:;charset=utf-8," + encodeURIComponent(script), false);
            });
            """,
            find,
            script,
            ident,
        )

    def locate(self, find, selector, text=None):
        """Position à l'écran du premier élément visible qui correspond."""
        return self.page(
            find,
            """(w, selector, text) => {
              const el = [...w.document.querySelectorAll(selector)].find((e) => {
                const r = e.getBoundingClientRect();
                if (!r.width || !r.height) return false;
                return text === null || (e.getAttribute('aria-label') || e.textContent).trim() === text;
              });
              if (!el) return null;
              el.scrollIntoView({ block: 'nearest' });
              const r = el.getBoundingClientRect();
              return [w.mozInnerScreenX + r.x + r.width / 2, w.mozInnerScreenY + r.y + r.height / 2];
            }""",
            selector,
            text,
        )

    def focus(self, find):
        """La fenêtre passée derrière la principale revient devant avec le clavier, comme en cliquant sur sa barre."""
        title = self.m.js(
            "const b = eval(args[0]); const w = (b?.documentGlobal ?? b?.ownerGlobal)?.top; w?.focus(); return w?.document.title;",
            find,
        )
        if title:
            subprocess.run(["xdotool", "search", "--name", f"^{re.escape(title)}$", "windowactivate", "--sync"], check=False, timeout=10)
        time.sleep(0.4)

    def click(self, find, selector, text=None, seconds=30):
        self.wait(lambda: self.locate(find, selector, text), f"{selector} {text}", seconds)
        self.focus(find)
        x, y = self.wait(lambda: self.locate(find, selector, text), f"{selector} {text}", seconds)
        self.xdo("mousemove", int(x), int(y))
        time.sleep(0.15)
        self.xdo("click", 1)

    def text(self, find):
        return self.page(find, "(w) => w.document.body ? w.document.body.innerText : ''")

    def see(self, find, text, seconds=45):
        self.wait(lambda: text in self.text(find), f"« {text} » à l'écran", seconds)

    def type(self, text):
        self.xdo("type", "--delay", "15", text)

    def key(self, *keys):
        self.xdo("key", *keys)

    def install(self, path, temporary=True):
        return self.m.call("Addon:Install", {"path": path, "temporary": temporary})["value"]

    def console(self):
        return self.m.js(
            """
            const storage = Cc["@mozilla.org/consoleAPI-storage;1"].getService(Ci.nsIConsoleAPIStorage);
            const api = storage.getEvents().map(e => e.arguments.map(String).join(" "));
            const errors = Services.console.getMessageArray()
              .filter(m => /arcmail|moz-extension/i.test(m.message)).map(m => m.message);
            return [...api, ...errors];
            """
        )


def b64(data):
    return base64.b64encode(data).decode()
