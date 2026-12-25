"""Le bouton d'Arcmail dans un vrai Thunderbird, thème par thème : son dessin doit trancher sur la barre.

    python3 e2e/icons.py <thunderbird> <paquet.xpi> <version>
"""

import os
import subprocess
import sys
import time

from harness import Thunderbird

BINARY, XPI, VERSION = sys.argv[1:4]
SHOTS = f"/w/shots/{VERSION.split('.')[0]}"
# Thème, et ce que le système dit préférer (1 : sombre).
THEMES = [
    ("sombre", "thunderbird-compact-dark@mozilla.org", 1),
    ("clair", "thunderbird-compact-light@mozilla.org", 0),
    ("systeme-sombre", "default-theme@mozilla.org", 1),
    ("systeme-clair", "default-theme@mozilla.org", 0),
    # Un thème choisi à rebours du système : c'est le thème qui peint la barre.
    ("sombre-systeme-clair", "thunderbird-compact-dark@mozilla.org", 0),
    ("clair-systeme-sombre", "thunderbird-compact-light@mozilla.org", 1),
]
BUTTON = """
  const w = Services.wm.getMostRecentWindow("mail:3pane");
  const b = w.document.querySelector('[extension="arcmail@selfhostr.io"] button, button[extension="arcmail@selfhostr.io"], [data-extensionid="arcmail@selfhostr.io"]');
"""


def main():
    os.makedirs(SHOTS, exist_ok=True)
    Thunderbird.display()
    tb = Thunderbird(BINARY, "/tmp/profile-icons", "/tmp/tb-icons.log")
    tb.start({})
    tb.install(XPI, temporary=False)
    failed = 0
    for name, theme, dark in THEMES:
        tb.m.js("""
          const { AddonManager } = ChromeUtils.importESModule("resource://gre/modules/AddonManager.sys.mjs");
          Services.prefs.setIntPref("ui.systemUsesDarkTheme", args[1]);
          await (await AddonManager.getAddonByID(args[0])).enable();""", theme, dark)
        time.sleep(2)
        x, y, width, height = tb.wait(lambda: tb.m.js(BUTTON + """
          const i = b?.querySelector(".button-icon, .toolbarbutton-icon, img"); const r = i?.getBoundingClientRect();
          return r && r.width ? [w.mozInnerScreenX + r.x, w.mozInnerScreenY + r.y, r.width, r.height] : null;"""), "icône Arcmail")
        path = f"{SHOTS}/icone-{name}.png"
        tb.shot(path)
        crop = f"{int(width)}x{int(height)}+{int(x)}+{int(y)}"
        subprocess.run(["convert", path, "-crop", "260x60+%d+%d" % (max(int(x) - 200, 0), max(int(y) - 20, 0)),
                        "+repage", "-resize", "300%", f"{SHOTS}/icone-{name}-zoom.png"], check=True)  # fmt: skip
        contrast = float(subprocess.check_output(
            ["convert", path, "-crop", crop, "+repage", "-colorspace", "Gray", "-format", "%[fx:maxima-minima]", "info:"]))  # fmt: skip
        good = contrast > 0.4
        failed += not good
        print(f"{'ok ' if good else 'ÉCHEC'} {name} : écart de luminosité {contrast:.2f}", flush=True)
    return failed


if __name__ == "__main__":
    try:
        code = 1 if main() else 0
    finally:
        Thunderbird.kill_all()
    os._exit(code)
