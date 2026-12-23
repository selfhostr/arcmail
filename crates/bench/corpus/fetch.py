"""Télécharge une fois les corpus publics dans ~/arcmail-runs/corpus (edrm, apache, govdocs),
extrait sous des noms générés (les noms d'archive sont
hostiles), supprime les archives. Lancer avec python3 -I, hors des dossiers de données."""
import os, sys, time, zipfile, urllib.request, shutil

ROOT = os.path.expanduser("~/arcmail-runs/corpus")
DL = os.path.join(ROOT, "dl")
UA = {"User-Agent": "corpus-fetch/1.0"}
MAX_FILE = 64 * 1024 * 1024

def fetch(url, dest, limit=700 * 1024 * 1024):
    if os.path.exists(dest):
        return
    n = 0
    with urllib.request.urlopen(urllib.request.Request(url, headers=UA), timeout=120) as r, open(dest + ".part", "wb") as f:
        while True:
            b = r.read(1 << 20)
            if not b:
                break
            n += len(b)
            if n > limit:
                raise SystemExit("trop gros : " + url)
            f.write(b)
    os.rename(dest + ".part", dest)

def extract(zpath, out, wanted, budget):
    """wanted: extensions -> gardées. Écrit f{n}.{ext}. Rend (nombre, octets)."""
    os.makedirs(out)  # dossier neuf obligatoire
    n = total = 0
    with zipfile.ZipFile(zpath) as z:
        for info in z.infolist():
            if info.is_dir():
                continue
            ext = info.filename.rsplit(".", 1)[-1].lower()
            if ext not in wanted or not ext.isalnum() or info.file_size > MAX_FILE:
                continue
            if total + info.file_size > budget:
                break
            with z.open(info) as src:
                data = src.read(MAX_FILE + 1)
            if len(data) > MAX_FILE:
                continue
            with open(os.path.join(out, f"f{n:06d}.{ext}"), "wb") as f:
                f.write(data)
            n += 1
            total += len(data)
    return n, total

def edrm():
    base = "https://archive.org/download/edrm.enron.email.data.set.v2.xml/"
    count = size = 0
    for who in ["rapp-b", "derrick-j", "tycholiz-b", "quigley-d", "blair-l", "kuykendall-t", "heard-m", "storey-g", "weldon-c"]:
        out = os.path.join(ROOT, "edrm", who)
        if os.path.isdir(out):
            names = os.listdir(out)
            count += len(names)
            size += sum(os.path.getsize(os.path.join(out, x)) for x in names)
            continue
        if count >= 28000 or size >= 1_100_000_000:
            break
        z = os.path.join(DL, f"{who}.zip")
        fetch(base + f"edrm-enron-v2_{who}_xml.zip", z)
        n, s = extract(z, out, {"eml"}, 1_100_000_000 - size)
        os.remove(z)
        count += n
        size += s
        print("edrm", who, n, s, "total", count, size, flush=True)
        time.sleep(2)

def apache():
    out = os.path.join(ROOT, "apache")
    os.makedirs(out, exist_ok=True)
    lists = [("users", "tomcat.apache.org"), ("dev", "tomcat.apache.org"), ("users", "httpd.apache.org"),
             ("dev", "httpd.apache.org"), ("users", "maven.apache.org"), ("dev", "maven.apache.org")]
    months = [f"{y}-{m:02d}" for y in (2019, 2018, 2017) for m in range(1, 13)]
    count = size = 0
    for month in months:
        for name, dom in lists:
            if count >= 31500 or size > 450_000_000:
                print("apache", count, size)
                return
            p = os.path.join(out, f"{name}_{dom.split('.')[0]}_{month}.mbox")
            if not os.path.exists(p):
                fetch(f"https://lists.apache.org/api/mbox.lua?list={name}&domain={dom}&d={month}", p, 100_000_000)
                time.sleep(2)
            with open(p, "rb") as f:
                d = f.read()
            count += d.count(b"\nFrom ") + d.startswith(b"From ")
            size += len(d)
        print("apache", month, count, size, flush=True)
    print("apache fin", count, size)

def govdocs():
    out = os.path.join(ROOT, "govdocs")
    if os.path.isdir(out):
        return
    z = os.path.join(DL, "govdocs000.zip")
    fetch("https://downloads.digitalcorpora.org/corpora/files/govdocs1/zipfiles/000.zip", z)
    keep = {"pdf", "doc", "xls", "ppt", "jpg", "png", "gif", "html", "txt", "xml", "csv", "gz", "zip", "rtf", "ps", "pptx", "docx", "xlsx", "log"}
    print("govdocs", *extract(z, out, keep, 700_000_000), flush=True)
    os.remove(z)

os.makedirs(DL, exist_ok=True)
{"edrm": edrm, "apache": apache, "govdocs": govdocs}[sys.argv[1]]()
