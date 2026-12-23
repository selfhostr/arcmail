#!/usr/bin/env python3
"""Ce que wixl 0.103 ne sait pas écrire, puis le contrôle des tables d'après la documentation de Windows Installer.

    finish.py paquet.msi dossier-des-fichiers
"""
import os
import re
import subprocess
import sys

msi, app = sys.argv[1], sys.argv[2]


def run(*args):
    return subprocess.run(args, check=True, capture_output=True).stdout.decode("utf-8")


def table(name):
    """Les lignes d'une table, en dictionnaires."""
    if name not in run("msiinfo", "tables", msi).split():
        return []
    lines = run("msiinfo", "export", msi, name).split("\r\n")
    columns = lines[0].split("\t")
    return [dict(zip(columns, l.split("\t"))) for l in lines[3:] if l]


def sql(query):
    run("msibuild", msi, "-q", query)


def quote(text):
    assert "'" not in text
    return "'" + text + "'"


def version_of(path):
    """(version, langue) lues dans les ressources d'un exécutable."""
    data = open(path, "rb").read()
    at = data.find(b"\xbd\x04\xef\xfe")
    assert at >= 0, path + " : pas de version"
    ms = int.from_bytes(data[at + 8 : at + 12], "little")
    ls = int.from_bytes(data[at + 12 : at + 16], "little")
    key = "Translation".encode("utf-16-le")
    t = data.find(key)
    language = 0
    if t >= 0:
        value = (t + len(key) + 2 + 3) & ~3
        language = int.from_bytes(data[value : value + 2], "little")
    return f"{ms >> 16}.{ms & 0xFFFF}.{ls >> 16}.{ls & 0xFFFF}", str(language)


# Version et langue des bibliothèques (sans elles, Windows Installer les prend pour des fichiers de données et peut
# garder une ancienne à la mise à jour) ; MsiFileHash est réservé aux fichiers sans version.
arch = {"LoaderX86": "x86", "LoaderX64": "x64", "LoaderARM64": "arm64"}
for row in table("File"):
    name = row["FileName"].split("|")[-1]
    if not name.endswith(".dll"):
        continue
    path = f"{app}/runtimes/win-{arch[row['File']]}/native/{name}" if row["File"] in arch else f"{app}/{name}"
    version, language = version_of(path)
    sql(f"UPDATE `File` SET `Version` = {quote(version)}, `Language` = {quote(language)} WHERE `File` = {quote(row['File'])}")
    sql(f"DELETE FROM `MsiFileHash` WHERE `File_` = {quote(row['File'])}")

# Les messages 1000 à 1999 doivent être dans la table Error : sans elle, un échec se lit « erreur 1406 ».
errors = {
    1301: "Impossible de créer le fichier [2] : un dossier porte ce nom.",
    1303: "Accès refusé au dossier [2]. Il faut les droits d’administrateur.",
    1304: "Écriture impossible dans le fichier [2].",
    1305: "Lecture impossible du fichier [2] (erreur [3]).",
    1306: "Le fichier [2] est utilisé par un autre programme. Fermez-le, puis réessayez.",
    1308: "Fichier source introuvable : [2].",
    1309: "Lecture impossible du paquet [3] (erreur [2]).",
    1310: "Écriture impossible dans [3] (erreur [2]).",
    1317: "Impossible de créer le dossier [2].",
    1335: "Le paquet est abîmé ([2]). Téléchargez-le à nouveau.",
    1401: "Impossible de créer la clé de registre [2] (erreur [3]).",
    1402: "Impossible d’ouvrir la clé de registre [2] (erreur [3]).",
    1406: "Écriture impossible dans le registre, clé [3] (erreur [4]).",
    1500: "Une autre installation est en cours. Terminez-la, puis relancez celle-ci.",
}
for code, message in errors.items():
    sql(f"INSERT INTO `Error` (`Error`, `Message`) VALUES ({code}, {quote(message)})")

# wixl écrit toujours la langue 1033 ; ICE80 veut y trouver ProductLanguage.
properties = {r["Property"]: r["Value"] for r in table("Property")}
summary = {r["PropertyId"]: r["Value"] for r in table("_SummaryInformation")}
run("msibuild", msi, "-s", summary["3"], summary["4"], "x64;" + properties["ProductLanguage"])

# ---- Contrôles. ----
faults = []


def check(ok, what):
    if not ok:
        faults.append(what)


# wixl n'écrit pas la table _Validation : les règles qui nous concernent, une par une.
guid = r"\{[0-9A-F]{8}-[0-9A-F]{4}-[0-9A-F]{4}-[0-9A-F]{4}-[0-9A-F]{12}\}"
for name, column in (("Component", "ComponentId"), ("Upgrade", "UpgradeCode")):
    for row in table(name):
        check(re.fullmatch(guid, row[column]), f"{name}.{column} : {row[column]!r}")
for column in ("ProductCode", "UpgradeCode"):
    check(re.fullmatch(guid, properties[column]), f"{column} : {properties[column]!r}")
check(re.fullmatch(r"\d{1,3}\.\d{1,3}\.\d{1,5}", properties["ProductVersion"]), "ProductVersion")
check(properties["ProductLanguage"].isdigit(), "ProductLanguage")
# « A RegPath may not begin or end with a backslash. »
for name in ("Registry", "RegLocator"):
    for row in table(name):
        check(not row["Key"].startswith("\\") and not row["Key"].endswith("\\"), f"{name} : clé {row['Key']!r}")

summary = {r["PropertyId"]: r["Value"] for r in table("_SummaryInformation")}
check(summary["7"] == "x64;" + properties["ProductLanguage"], "Template : " + summary["7"])
check(int(summary["14"]) >= 200, "InstallerVersion")

# ICE20 : les fenêtres exigées.
dialogs = {r["Dialog"] for r in table("Dialog")}
ui = {r["Sequence"]: r["Action"] for r in table("InstallUISequence")}
for number in ("-1", "-2", "-3"):
    check(ui.get(number) in dialogs, "pas de fenêtre de fin " + number)
check("FilesInUse" in dialogs and properties.get("ErrorDialog") in dialogs, "FilesInUse ou ErrorDialog")

# ICE17, ICE31, ICE44 : boutons, polices, fenêtres désignées.
events = table("ControlEvent")
styles = {r["TextStyle"] for r in table("TextStyle")}
check(properties.get("DefaultUIFont") in styles, "DefaultUIFont")
for c in table("Control"):
    where = c["Dialog_"] + "." + c["Control"]
    if c["Type"] == "PushButton":
        check(any(e["Dialog_"] == c["Dialog_"] and e["Control_"] == c["Control"] for e in events), where + " : sans action")
    for style in re.findall(r"\{\\(\w+)\}", c["Text"]):
        check(style in styles, where + " : police " + style)
actions = {r["Action"] for r in table("CustomAction")}
for e in events:
    if e["Event"] in ("NewDialog", "SpawnDialog"):
        check(e["Argument"] in dialogs, "fenêtre absente : " + e["Argument"])
    if e["Event"] == "DoAction":
        check(e["Argument"] in actions, "action absente : " + e["Argument"])

# ICE : deux actions au même rang, et la recherche de .NET avant la condition qui s'en sert.
for name in ("InstallUISequence", "InstallExecuteSequence"):
    order = {r["Action"]: int(r["Sequence"]) for r in table(name)}
    check(len(set(order.values())) == len(order), name + " : deux actions au même rang")
    check(order["AppSearch"] < order["LaunchConditions"], name + " : AppSearch après LaunchConditions")

# Une bibliothèque produite par la construction et absente du paquet : le complément ne se chargerait pas.
packed = {r["FileName"].split("|")[-1] for r in table("File")}
for name in os.listdir(app):
    check(not name.endswith(".dll") or name in packed, "absent du paquet : " + name)

versioned = {r["File"] for r in table("File") if r["Version"]}
check(not versioned & {r["File_"] for r in table("MsiFileHash")}, "MsiFileHash d'un fichier versionné")

# Les accents doivent sortir comme ils sont entrés.
check(any("é" in r["Message"] and "Ã" not in r["Message"] for r in table("Error")), "codage de la table Error")

for name in ("Component", "File", "Registry", "InstallUISequence", "InstallExecuteSequence", "LaunchCondition", "Error"):
    print("==", name)
    print(run("msiinfo", "export", msi, name))
print(run("msiinfo", "suminfo", msi))
if faults:
    sys.exit("MSI refusé :\n  " + "\n  ".join(faults))
print("Tables contrôlées.")
