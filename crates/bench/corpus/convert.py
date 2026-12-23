"""DOCX/XLSX/PPTX par LibreOffice et ZIP à partir de documents publics. Dans un conteneur sans
réseau : /in en lecture seule, /out neuf."""
import glob, os, random, shutil, subprocess, tempfile, zipfile

rng = random.Random(1)
for src, dst, n in (("doc", "docx", 80), ("xls", "xlsx", 50), ("ppt", "pptx", 40)):
    files = sorted(glob.glob(f"/in/*.{src}"))
    for f in rng.sample(files, min(n, len(files))):
        with tempfile.TemporaryDirectory() as tmp:
            try:
                subprocess.run(["soffice", "-env:UserInstallation=file:///tmp/lo", "--headless", "--convert-to", dst, "--outdir", tmp, f],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=90)
            except subprocess.TimeoutExpired:
                continue
            for out in glob.glob(f"{tmp}/*.{dst}"):
                if os.path.getsize(out) < 8_000_000:
                    shutil.copy(out, f"/out/{os.path.basename(out)}")
files = sorted(f for f in glob.glob("/in/*") if os.path.getsize(f) < 1_000_000)
for i in range(60):
    with zipfile.ZipFile(f"/out/z{i:03d}.zip", "w", zipfile.ZIP_DEFLATED) as z:
        for f in rng.sample(files, rng.randint(2, 6)):
            z.write(f, os.path.basename(f))
