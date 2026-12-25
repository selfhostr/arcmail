//! Essais de bout en bout : le vrai binaire `arcmail`, un vrai Dovecot, de vrais mails.
//! Lancement : `dev/e2e` (voir `docs/essais.md`). Sans `ARCMAIL_E2E`, rien ne tourne.

#![allow(clippy::unwrap_used)] // code d'essai, fonctions d'aide comprises

use arcmail_core::BlobHash;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use ureq::{Agent, http::Request};

const PASSWORD: &str = "mot de passe de test";
const IMAP_PORT: u16 = 21440;
const IMAPS_PORT: u16 = 21493;

/// (nom sur le fil, chemin décodé attendu)
const FOLDERS: [(&str, &[&str]); 7] = [
    ("INBOX", &["INBOX"]),
    ("Clients/&AMk-t&AOk- 2024", &["Clients", "Été 2024"]),
    (
        "Clients/&AMk-t&AOk- 2024/Tr&AOg-s importants",
        &["Clients", "Été 2024", "Très importants"],
    ),
    ("Archives/A &- B", &["Archives", "A & B"]),
    ("&ZeVnLA-/&Z3FOrA-", &["日本", "東京"]),
    ("Sent", &["Sent"]),
    ("Projets/Devis", &["Projets", "Devis"]),
];

/// Préparation des données et vérité de référence, sans aucun code d'Arcmail.
const PY: &str = r##"
import sys, os, re, json, glob, unicodedata, email, email.policy, html.parser, zipfile, random
from email.message import EmailMessage

SEP = re.compile(rb'^From \S.*\d\d:\d\d(:\d\d)?.*\b[12]\d{3}\b')

def mbox_split(data):
    lines = data.splitlines(keepends=True)
    out, cur = [], None
    previous_blank = True
    for line in lines:
        if previous_blank and SEP.match(line):
            if cur is not None:
                out.append(cur)
            cur = []
            previous_blank = False
            continue
        previous_blank = line in (b'\n', b'\r\n')
        if cur is not None:
            cur.append(line)
    if cur is not None:
        out.append(cur)
    result = []
    for m in out:
        if m and m[-1] in (b'\n', b'\r\n'):
            m = m[:-1]
        result.append(b''.join(m))
    return result

def write(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, 'wb') as f:
        f.write(data)

def read(path):
    with open(path, 'rb') as f:
        return f.read()

def crlf(data):
    return re.sub(rb'(?<!\r)\n', b'\r\n', data)

def spread(items, n):
    step = max(1, len(items) // n)
    return items[::step][:n]

def built(n, subject, body, attachments):
    m = EmailMessage()
    m['From'] = 'Expéditeur Essai <essai@exemple.ch>'
    m['To'] = 'dest@exemple.ch'
    m['Subject'] = subject
    m['Message-ID'] = '<built-%s@essai>' % n
    m['Date'] = 'Mon, 02 Mar 2020 10:00:00 +0100'
    m.set_content(body)
    for name, data, sub in attachments:
        m.add_attachment(data, maintype='application', subtype=sub, filename=name)
    return m.as_bytes(policy=email.policy.SMTP)

TRICKY = [
    b'From: a@b.ch\r\nSubject: latin1 \xe9t\xe9\r\nContent-Type: text/plain; charset=iso-8859-1\r\n\r\nd\xe9j\xe0 vu\r\n',
    b'Subject: fins de ligne nues\n\nligne un\nligne deux\n',
    b'Subject: From dans le corps\r\n\r\nbonjour\r\n\r\nFrom the start, rien.\r\n>From deja echappe\r\n>>From deux fois\r\nfin\r\n',
    b'Subject: sans saut de ligne final\r\n\r\ndernier octet',
    b'Subject: points\r\n\r\n.\r\n..\r\n.fin\r\n',
    b'Subject: ligne tres longue\r\n\r\n' + b'x' * 200000 + b'\r\n',
    b'pas un en-tete du tout, juste des octets \x01\x02\xff\xfe\r\n',
    b'Subject: =?utf-8?B?w6l0w6k=?=\r\nContent-Type: multipart/mixed; boundary=zz\r\n\r\n--zz\r\nContent-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\nQUJD\r\nREVG\r\n\r\n--zz\r\nContent-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\n!!! pas du base64 !!!\r\n--zz--\r\n',
    b'Subject: vide\r\n\r\n',
]

def seed(out, lab):
    edrm = sorted(glob.glob('/corpus/edrm/*/*.eml'))
    pdfs = sorted(glob.glob('/corpus/govdocs/*.pdf'))
    office = sorted(glob.glob('/corpus/converted/*.docx')) + sorted(glob.glob('/corpus/converted/*.xlsx'))
    apache = []
    for path in sorted(glob.glob('/corpus/apache/dev_httpd_2018-*.mbox')):
        apache += mbox_split(read(path))
    messages = [read(p) for p in spread(edrm, 2600)]
    messages += spread(apache, 2000)
    for i, path in enumerate(spread(pdfs, 60) + spread(office, 60)):
        sub = 'pdf' if path.endswith('.pdf') else 'octet-stream'
        messages.append(built(i, 'Pièce %d' % i, 'Voici la pièce.\n', [(os.path.basename(path), read(path), sub)]))
    rng = random.Random(7)
    for i in range(3):
        messages.append(built('gros%d' % i, 'Gros message %d' % i, 'gros\n', [('gros%d.bin' % i, rng.randbytes(20_000_000), 'octet-stream')]))
    messages += TRICKY
    # Un même message deux fois dans un même dossier : deux présences attendues.
    messages += [messages[0]] * 7
    nul = 0
    n = 0
    for raw in messages:
        if b'\0' in raw:
            nul += 1
            continue
        write('%s/imap/%d/%05d.eml' % (out, n % 7, n), crlf(raw))
        n += 1
    # Import : octets d'origine, sans normalisation.
    for i, raw in enumerate([read(p) for p in spread(edrm[1:], 1500)] + TRICKY):
        write('%s/eml/%s/%05d.eml' % (out, ['a', 'Reçus', 'b/c d'][i % 3], i), raw)
    mbox = b''
    for path in sorted(glob.glob('/corpus/apache/dev_maven_2018-*.mbox')) + sorted(glob.glob('/corpus/apache/dev_tomcat_2018-0[1-3].mbox')):
        data = read(path)
        if not data.endswith(b'\n\n'):
            data = data.rstrip(b'\n') + b'\n\n'
        mbox += data
    write(out + '/import.mbox', mbox)
    for i, raw in enumerate(mbox_split(mbox)):
        write('%s/mbox_expected/%05d.eml' % (out, i), raw)
    # Recherche : corps et sujets réels, pièces PDF et DOCX dont le texte source est connu.
    for i, p in enumerate(spread(edrm[2:], 1200)):
        write('%s/search/edrm%05d.eml' % (out, i), read(p))
    for i, p in enumerate(spread(apache[1:], 400)):
        write('%s/search/apache%05d.eml' % (out, i), p)
    docx = sorted(glob.glob('/corpus/converted/*.docx'))
    for i, path in enumerate(docx[:30]):
        pdf = '%s/pdf/%s.pdf' % (lab, os.path.basename(path)[:-5])
        # Chaque document est joint soit en DOCX, soit en PDF : la source du texte reste unique.
        if i % 2 and os.path.exists(pdf):
            att, sub = (os.path.basename(pdf), read(pdf), 'pdf'), 'pdf'
        else:
            att = (os.path.basename(path), read(path), 'vnd.openxmlformats-officedocument.wordprocessingml.document')
        write('%s/search/att%03d.eml' % (out, i), built('s%d' % i, 'Document %d' % i, 'Ci-joint.\n', [att]))
    for i in range(10):
        write('%s/search/unique%02d.eml' % (out, i), built('u%d' % i, 'sujetunique%02dzq' % i, 'corpsunique%02dzq commun%szq\n' % (i, 'a' if i % 2 else 'b'), []))
    print(json.dumps({'imap': n, 'nul_exclus': nul, 'mbox_from_lines': len(re.findall(rb'(?m)^>+From ', mbox))}))

class Text(html.parser.HTMLParser):
    def __init__(self):
        super().__init__()
        self.out, self.skip = [], 0
    def handle_starttag(self, t, a):
        if t in ('script', 'style'):
            self.skip += 1
        self.out.append(' ')
    def handle_endtag(self, t):
        if t in ('script', 'style'):
            self.skip -= 1
        self.out.append(' ')
    def handle_data(self, d):
        if not self.skip:
            self.out.append(d)

def words(text):
    text = unicodedata.normalize('NFKD', text)
    text = ''.join(c for c in text if not unicodedata.combining(c)).lower()
    return set(re.findall(r'[a-z0-9]+', text))

def docx_text(data):
    import io
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        xml = z.read('word/document.xml').decode('utf-8', 'replace')
    out = []
    xml = re.sub(r'<w:(br|tab|cr)(?: [^>]*)?/>', '<w:t> </w:t>', xml)
    for para in xml.split('</w:p>'):
        out.append(''.join(re.findall(r'<w:t(?: [^>]*)?>([^<]*)</w:t>', para)))
    return '\n'.join(out)

def body_of(part):
    payload = part.get_payload(decode=True) or b''
    charset = part.get_content_charset() or 'utf-8'
    try:
        return payload.decode(charset)
    except (LookupError, UnicodeDecodeError):
        return payload.decode('cp1252', 'replace')

def parse(raw):
    # Les mails EDRM mêlent aux en-têtes des lignes sans « : » ; le module `email` y arrêterait
    # les en-têtes et prendrait la suite pour le corps. Le bloc va jusqu'à la première ligne vide.
    cut = re.search(rb'\r?\n\r?\n', raw)
    if cut:
        head = [l for l in raw[:cut.start()].splitlines() if re.match(rb'([!-9;-~]+:|[ \t])', l)]
        raw = b'\r\n'.join(head) + b'\r\n\r\n' + raw[cut.end():]
    return email.message_from_bytes(raw, policy=email.policy.default)

def truth(folder, out):
    result = {}
    docs = {}
    for path in sorted(glob.glob(folder + '/*.eml')):
        m = parse(read(path))
        head = str(m.get('Subject', ''))
        addresses = ' '.join(str(v) for h in ('From', 'To', 'Cc', 'Bcc') for v in m.get_all(h, []))
        plain, rich, att = [], [], {}
        for part in m.walk():
            if part.is_multipart():
                continue
            name = part.get_filename() or ''
            kind = part.get_content_type()
            if name.endswith('.docx'):
                att['docx'] = docx_text(part.get_payload(decode=True))
            elif name.endswith('.pdf'):
                src = [p for p in glob.glob('/corpus/converted/*.docx') if os.path.basename(p)[:-5] == name[:-4]]
                if src:
                    att['pdf'] = docx_text(read(src[0]))
            elif kind == 'text/plain' and not name:
                plain.append(body_of(part))
            elif kind == 'text/html' and not name:
                h = Text()
                h.feed(body_of(part))
                rich.append(''.join(h.out))
        body = '\n'.join(plain or rich)
        entry = {'subject': sorted(words(head)), 'body': sorted(words(body)),
                 'addresses': sorted(words(addresses))}
        for k, v in att.items():
            entry[k] = sorted(words(v))
        result[os.path.basename(path)] = entry
    with open(out, 'w') as f:
        json.dump(result, f)

def unmbox(folder, out):
    n = 0
    for root, _, files in os.walk(folder):
        for name in sorted(files):
            if name == 'arcmail-manifest.tsv':
                continue
            data = read(os.path.join(root, name))
            chunks = re.split(rb'(?m)^(From [^\n]*\n)', data)
            for sep, chunk in zip(chunks[1::2], chunks[2::2]):
                if chunk.endswith(b'\n\n'):
                    chunk = chunk[:-1]
                elif chunk.endswith(b'\r\n\r\n'):
                    chunk = chunk[:-2]
                if b'ARCMAIL-MBOXRD-NOEOL' in sep and chunk.endswith(b'\n'):
                    chunk = chunk[:-1]
                chunk = re.sub(rb'(?m)^>(>*From )', rb'\1', chunk)
                write('%s/%06d.eml' % (out, n), chunk)
                n += 1

{'seed': seed, 'truth': truth, 'unmbox': unmbox}[sys.argv[1]](*sys.argv[2:])
"##;

// ---------------------------------------------------------------- outils

fn enabled() -> bool {
    std::env::var_os("ARCMAIL_E2E").is_some()
}

fn root() -> PathBuf {
    PathBuf::from(std::env::var("ARCMAIL_E2E_DIR").unwrap_or_else(|_| "/target/e2e-data".into()))
}

fn lab() -> PathBuf {
    PathBuf::from(std::env::var("ARCMAIL_E2E_LAB").unwrap_or_else(|_| "/target/e2e-lab".into()))
}

fn python(args: &[&str]) -> String {
    let out = Command::new("python3")
        .args(["-I", "-c", PY])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "python {args:?} : {}", text(&out));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Les données préparées, communes à tous les scénarios.
fn seed() -> PathBuf {
    let dir = root().join("seed");
    if !dir.join("fait").is_file() {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let summary = python(&["seed", path(&dir), path(&lab())]);
        eprintln!("DONNÉES : {}", summary.trim());
        std::fs::write(dir.join("fait"), summary).unwrap();
    }
    dir
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Constats d'un scénario : tout est relevé avant d'échouer.
#[derive(Default)]
struct Checks(Vec<String>);

impl Checks {
    fn check(&mut self, ok: bool, what: impl Into<String>) {
        if !ok {
            let what = what.into();
            eprintln!("ÉCHEC : {what}");
            self.0.push(what);
        }
    }

    fn finish(self, scenario: &str) {
        eprintln!("RÉSULTAT {scenario} : {} défaut(s)", self.0.len());
        assert!(self.0.is_empty(), "{scenario} : {:#?}", self.0);
    }
}

fn measure(name: &str, value: impl std::fmt::Display) {
    eprintln!("MESURE {name} : {value}");
}

/// Tous les fichiers sous `dir`, avec leur contenu.
fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(d) = pending.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            } else {
                let name = entry
                    .path()
                    .strip_prefix(dir)
                    .unwrap()
                    .display()
                    .to_string();
                out.push((name, std::fs::read(entry.path()).unwrap()));
            }
        }
    }
    out.sort();
    out
}

fn mails(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut list = files(dir);
    list.retain(|(name, _)| name.ends_with(".eml"));
    list
}

fn contents(list: &[(String, Vec<u8>)]) -> Vec<Vec<u8>> {
    list.iter().map(|f| f.1.clone()).collect()
}

/// Comparaison en multiensemble, octet pour octet. Rend (manquants, en trop).
fn difference<'a>(
    expected: &'a [Vec<u8>],
    got: &'a [Vec<u8>],
) -> (Vec<&'a Vec<u8>>, Vec<&'a Vec<u8>>) {
    let mut left: HashMap<&Vec<u8>, i64> = HashMap::new();
    for e in expected {
        *left.entry(e).or_default() += 1;
    }
    let mut extra = Vec::new();
    for g in got {
        match left.get_mut(g) {
            Some(n) if *n > 0 => *n -= 1,
            _ => extra.push(g),
        }
    }
    let mut missing = Vec::new();
    for (e, n) in left {
        for _ in 0..n {
            missing.push(e);
        }
    }
    (missing, extra)
}

fn sketch(raw: &[u8]) -> String {
    let head: String = String::from_utf8_lossy(&raw[..raw.len().min(160)])
        .escape_default()
        .collect();
    format!("{} octets, {} : {head}", raw.len(), BlobHash::of(raw))
}

#[track_caller]
fn same(checks: &mut Checks, what: &str, expected: &[Vec<u8>], got: &[Vec<u8>]) {
    let (missing, extra) = difference(expected, got);
    if !missing.is_empty() || !extra.is_empty() {
        for m in missing.iter().take(3) {
            eprintln!("PERTE ? {what}, attendu absent : {}", sketch(m));
        }
        for m in extra.iter().take(3) {
            eprintln!("PERTE ? {what}, obtenu inattendu : {}", sketch(m));
        }
        // Gardés pour l'analyse.
        let keep = root()
            .join("ecarts")
            .join(what.replace([' ', '/', ':'], "_"));
        for (kind, list) in [("manquant", &missing), ("en_trop", &extra)] {
            for (i, raw) in list.iter().take(20).enumerate() {
                std::fs::create_dir_all(&keep).unwrap();
                std::fs::write(keep.join(format!("{kind}{i:02}.eml")), raw).unwrap();
            }
        }
    }
    checks.check(
        missing.is_empty() && extra.is_empty(),
        format!(
            "{what} : {} attendus, {} obtenus, {} manquants, {} en trop",
            expected.len(),
            got.len(),
            missing.len(),
            extra.len()
        ),
    );
}

fn disk(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => disk(&e.path()),
            Ok(m) => m.blocks() * 512,
            Err(_) => 0,
        })
        .sum()
}

fn mib(bytes: u64) -> String {
    format!("{:.1} Mio", bytes as f64 / 1_048_576.0)
}

// ---------------------------------------------------------------- Dovecot

struct Imap {
    stream: BufReader<TcpStream>,
    tag: u32,
}

/// Une réponse non étiquetée : le texte sans les littéraux, et les littéraux.
struct Untagged {
    text: String,
    literals: Vec<Vec<u8>>,
}

impl Imap {
    fn new(user: &str) -> Self {
        Self::on(IMAP_PORT, user)
    }

    fn on(port: u16, user: &str) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("dev/e2e up ?");
        stream
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        let mut imap = Self {
            stream: BufReader::new(stream),
            tag: 0,
        };
        imap.response();
        imap.run(&format!("LOGIN {user} test"));
        imap
    }

    fn response(&mut self) -> Untagged {
        let mut out = Untagged {
            text: String::new(),
            literals: Vec::new(),
        };
        loop {
            let mut line = Vec::new();
            self.stream.read_until(b'\n', &mut line).unwrap();
            assert!(!line.is_empty(), "connexion IMAP fermée");
            let line = String::from_utf8_lossy(&line).trim_end().to_owned();
            let size = line
                .strip_suffix('}')
                .and_then(|l| l.rsplit_once('{'))
                .and_then(|(_, n)| n.parse::<usize>().ok());
            out.text.push_str(&line);
            let Some(size) = size else {
                return out;
            };
            let mut literal = vec![0; size];
            self.stream.read_exact(&mut literal).unwrap();
            out.literals.push(literal);
        }
    }

    fn finish(&mut self, tag: &str) -> Vec<Untagged> {
        let mut all = Vec::new();
        loop {
            let response = self.response();
            if let Some(rest) = response.text.strip_prefix(tag) {
                assert!(rest.starts_with(" OK"), "{}", response.text);
                return all;
            }
            all.push(response);
        }
    }

    fn run(&mut self, command: &str) -> Vec<Untagged> {
        self.tag += 1;
        let tag = format!("t{}", self.tag);
        let data = format!("{tag} {command}\r\n");
        self.stream.get_mut().write_all(data.as_bytes()).unwrap();
        self.finish(&tag)
    }

    fn append(&mut self, folder: &str, body: &[u8]) {
        self.append_at(folder, "", "17-Jul-2020 02:44:25 +0000", body);
    }

    fn append_at(&mut self, folder: &str, flags: &str, received: &str, body: &[u8]) {
        self.tag += 1;
        let tag = format!("t{}", self.tag);
        let head = format!(
            "{tag} APPEND \"{folder}\" ({flags}) \"{received}\" {{{}+}}\r\n",
            body.len()
        );
        let data = [head.as_bytes(), body, b"\r\n"].concat();
        self.stream.get_mut().write_all(&data).unwrap();
        self.finish(&tag);
    }

    /// (UID, contenu) de chaque message du dossier, tel que Dovecot le rend.
    fn fetch(&mut self, folder: &str) -> Vec<(u32, Vec<u8>)> {
        let status = self.run(&format!("EXAMINE \"{folder}\""));
        if status.iter().any(|r| r.text == "* 0 EXISTS") {
            return Vec::new();
        }
        self.run("UID FETCH 1:* (BODY.PEEK[])")
            .into_iter()
            .filter(|r| r.text.contains(" FETCH "))
            .map(|mut r| {
                let uid = r.text.split("UID ").nth(1).unwrap();
                let uid = uid.split(|c: char| !c.is_ascii_digit()).next().unwrap();
                (uid.parse().unwrap(), r.literals.pop().unwrap_or_default())
            })
            .collect()
    }

    /// Contenus par chemin décodé.
    fn everything(&mut self) -> BTreeMap<Vec<String>, Vec<Vec<u8>>> {
        FOLDERS
            .iter()
            .map(|(wire, decoded)| {
                let raws = self.fetch(wire).into_iter().map(|m| m.1).collect();
                (names(decoded), raws)
            })
            .collect()
    }

    fn populate(&mut self) {
        for (i, (wire, _)) in FOLDERS.iter().enumerate() {
            if !["INBOX", "Sent"].contains(wire) {
                self.run(&format!("CREATE \"{wire}\""));
            }
            for (_, raw) in mails(&seed().join("imap").join(i.to_string())) {
                self.append(wire, &raw);
            }
        }
    }
}

fn names(path: &[&str]) -> Vec<String> {
    path.iter().map(|s| (*s).to_owned()).collect()
}

fn user(prefix: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("{prefix}{}", now.as_nanos())
}

// ---------------------------------------------------------------- serveur et API

struct Lab {
    name: &'static str,
    home: PathBuf,
    data: PathBuf,
    port: u16,
    server: Option<Child>,
    peak_kib: u64,
    agent: Agent,
}

impl Drop for Lab {
    fn drop(&mut self) {
        if self.server.is_some() {
            self.kill();
        }
        measure(
            &format!("{} mémoire du serveur au plus haut", self.name),
            mib(self.peak_kib * 1024),
        );
    }
}

impl Lab {
    /// `arcmail init` dans un dossier neuf.
    fn new(name: &'static str, port: u16) -> Self {
        let home = root().join(name);
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(1800)))
            .build()
            .new_agent();
        let lab = Self {
            name,
            data: home.join("data"),
            home,
            port,
            server: None,
            peak_kib: 0,
            agent,
        };
        let out = lab.cli_input(
            "admin",
            &[
                "init",
                "--data-dir",
                path(&lab.data),
                "--login",
                "admin",
                "--password-stdin",
                "--tenant",
                "Client A",
            ],
            PASSWORD,
        );
        assert!(out.status.success(), "{}", text(&out));
        lab
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Le binaire, avec une configuration propre à `who`.
    fn command(&self, who: &str, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arcmail"));
        command
            .args(args)
            .current_dir(&self.home)
            .env_clear()
            .env("HOME", &self.home)
            .env("ARCMAIL_CONFIG", self.home.join(format!("{who}.json")))
            .env("ARCMAIL_URL", self.url());
        command
    }

    fn cli_input(&self, who: &str, args: &[&str], input: &str) -> Output {
        let mut child = self
            .command(who, args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Une commande qui ne lit pas son entrée a pu finir avant l'écriture.
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{input}\n").as_bytes());
        child.wait_with_output().unwrap()
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.cli_input("admin", args, "")
    }

    #[track_caller]
    fn cli_ok(&self, args: &[&str]) -> String {
        let out = self.cli(args);
        assert!(out.status.success(), "{args:?} : {}", text(&out));
        text(&out)
    }

    fn start(&mut self) {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.home.join("serveur.log"))
            .unwrap();
        let port = self.port.to_string();
        let mut child = self
            .command(
                "admin",
                &[
                    "serve",
                    "--data-dir",
                    path(&self.data),
                    "--port",
                    "0",
                    "--admin-port",
                    &port,
                ],
            )
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        self.server = Some(child);
        assert!(
            line.contains(&self.url()),
            "démarrage : {line} (voir {}/serveur.log)",
            self.home.display()
        );
    }

    fn sample_memory(&mut self) {
        let Some(child) = &self.server else { return };
        let status = std::fs::read_to_string(format!("/proc/{}/status", child.id()));
        let peak = status.ok().and_then(|s| {
            let line = s.lines().find(|l| l.starts_with("VmHWM:"))?.to_owned();
            line.split_whitespace().nth(1)?.parse::<u64>().ok()
        });
        self.peak_kib = self.peak_kib.max(peak.unwrap_or(0));
    }

    /// `kill -9`.
    fn kill(&mut self) {
        self.sample_memory();
        let mut child = self.server.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// Arrêt propre par SIGTERM.
    fn stop(&mut self) {
        self.sample_memory();
        let mut child = self.server.take().unwrap();
        let sent = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        assert!(child.wait().unwrap().success(), "arrêt non propre");
    }

    fn login(&self, login: &str) -> String {
        let (status, body) = self.send(
            "",
            "POST",
            "/auth/login",
            Some((
                "application/json",
                json_bytes(&json!({"login": login, "password": PASSWORD})),
            )),
        );
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        let body: Value = serde_json::from_slice(&body).unwrap();
        body["token"].as_str().unwrap().to_owned()
    }

    fn send(
        &self,
        token: &str,
        method: &str,
        route: &str,
        body: Option<(&str, Vec<u8>)>,
    ) -> (u16, Vec<u8>) {
        self.try_send(token, method, route, body).unwrap()
    }

    fn try_send(
        &self,
        token: &str,
        method: &str,
        route: &str,
        body: Option<(&str, Vec<u8>)>,
    ) -> Result<(u16, Vec<u8>), ureq::Error> {
        request(&self.agent, &self.url(), token, method, route, body)
    }

    fn api(&self, token: &str) -> Api<'_> {
        Api {
            lab: self,
            token: token.to_owned(),
            base: String::new(),
        }
    }

    /// Ouvre la session d'administration, et vise le premier client.
    fn admin(&self) -> (String, String) {
        let token = self.login("admin");
        let tenants = self.api(&token).get("/tenants");
        let tenant = tenants
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "Client A")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let login = self.cli_input("admin", &["login", "admin", "--password-stdin"], PASSWORD);
        assert!(login.status.success(), "{}", text(&login));
        // Les serveurs mail d'essai sont sur cette machine, fermée sans ce réglage.
        self.cli_ok(&[
            "settings",
            "set",
            "--imap-network",
            "127.0.0.0/8",
            "--imap-network",
            "::1/128",
        ]);
        (token, tenant)
    }

    fn tenant_api(&self, token: &str, tenant: &str) -> Api<'_> {
        Api {
            lab: self,
            token: token.to_owned(),
            base: format!("/tenants/{tenant}"),
        }
    }

    /// Serveur arrêté : `doctor` doit tout trouver sain.
    fn doctor(&self, checks: &mut Checks) {
        let out = self.cli(&["doctor", "--data-dir", path(&self.data)]);
        checks.check(
            out.status.success(),
            format!("doctor ({}) : {}", self.name, text(&out)),
        );
    }

    fn panics(&self, checks: &mut Checks) {
        let log = std::fs::read_to_string(self.home.join("serveur.log")).unwrap_or_default();
        let bad: Vec<&str> = log
            .lines()
            .filter(|l| l.contains("panicked") || l.contains(" ERROR "))
            .take(5)
            .collect();
        checks.check(bad.is_empty(), format!("journal du serveur : {bad:#?}"));
    }
}

fn request(
    agent: &Agent,
    url: &str,
    token: &str,
    method: &str,
    route: &str,
    body: Option<(&str, Vec<u8>)>,
) -> Result<(u16, Vec<u8>), ureq::Error> {
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("{url}/api/v1{route}"));
    if !token.is_empty() {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = match body {
        Some((kind, bytes)) => {
            let request = builder.header("content-type", kind).body(bytes)?;
            agent.run(request)?
        }
        None => agent.run(builder.body(())?)?,
    };
    let status = response.status().as_u16();
    let mut out = Vec::new();
    response
        .into_body()
        .into_with_config()
        .limit(u64::MAX)
        .reader()
        .read_to_end(&mut out)?;
    Ok((status, out))
}

fn json_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

struct Api<'a> {
    lab: &'a Lab,
    token: String,
    base: String,
}

impl Api<'_> {
    fn status(&self, method: &str, route: &str, body: Option<&Value>) -> (u16, Value) {
        let body = body.map(|b| ("application/json", json_bytes(b)));
        let (status, bytes) =
            self.lab
                .send(&self.token, method, &format!("{}{route}", self.base), body);
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    #[track_caller]
    fn ok(&self, method: &str, route: &str, body: Option<&Value>) -> Value {
        let (status, value) = self.status(method, route, body);
        assert!(status < 300, "{method} {route} : {status} {value}");
        value
    }

    #[track_caller]
    fn get(&self, route: &str) -> Value {
        self.ok("GET", route, None)
    }

    #[track_caller]
    fn post(&self, route: &str, body: &Value) -> Value {
        self.ok("POST", route, Some(body))
    }

    fn raw(&self, message: i64) -> (u16, Vec<u8>) {
        let route = format!("{}/messages/{message}/raw", self.base);
        self.lab.send(&self.token, "GET", &route, None)
    }

    fn account(&self, name: &str, imap_user: Option<&str>) -> i64 {
        let server = imap_user.map(|user| {
            let pem = std::fs::read_to_string(lab().join("cert.pem")).expect("dev/e2e up ?");
            json!({ "host": "localhost", "port": IMAPS_PORT, "tls": "tls",
                    "username": user, "extra_ca_pem": pem })
        });
        let body = json!({ "name": name, "address": "essai@exemple.ch", "server": server,
                           "password": imap_user.map(|_| "test") });
        self.post("/accounts", &body)["id"].as_i64().unwrap()
    }

    fn archive(&self, account: i64, name: &str) -> i64 {
        let route = format!("/accounts/{account}/archives");
        self.post(&route, &json!({ "name": name }))["id"]
            .as_i64()
            .unwrap()
    }

    fn messages(&self, archive: i64) -> u64 {
        self.get(&format!("/archives/{archive}/stats"))["messages"]
            .as_u64()
            .unwrap()
    }

    /// (message, dossier) de chaque présence de l'archive.
    fn instances(&self, archive: i64) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        let mut cursor = String::new();
        loop {
            let page = self.get(&format!("/archives/{archive}/messages?limit=1000{cursor}"));
            for m in page["items"].as_array().unwrap() {
                out.push((m["id"].as_i64().unwrap(), m["folder"].as_i64().unwrap()));
            }
            let Some(next) = page["next"].as_str() else {
                return out;
            };
            cursor = format!("&cursor={}", next.replace('+', "%2B"));
        }
    }

    /// Le contenu de chaque présence, relu par `raw`, rangé par chemin de dossier.
    fn folders(&self, archive: i64) -> BTreeMap<Vec<String>, Vec<Vec<u8>>> {
        let paths: HashMap<i64, Vec<String>> = self
            .get(&format!("/archives/{archive}/folders"))
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                let path = f["path"].as_array().unwrap();
                let path = path
                    .iter()
                    .map(|p| p.as_str().unwrap().to_owned())
                    .collect();
                (f["id"].as_i64().unwrap(), path)
            })
            .collect();
        let mut out: BTreeMap<Vec<String>, Vec<Vec<u8>>> = BTreeMap::new();
        let mut cache: HashMap<i64, Vec<u8>> = HashMap::new();
        for (message, folder) in self.instances(archive) {
            let raw = cache.entry(message).or_insert_with(|| {
                let (status, raw) = self.raw(message);
                assert_eq!(
                    status,
                    200,
                    "raw {message} : {}",
                    String::from_utf8_lossy(&raw)
                );
                raw
            });
            out.entry(paths[&folder].clone())
                .or_default()
                .push(raw.clone());
        }
        out
    }

    fn all(&self, archive: i64) -> Vec<Vec<u8>> {
        self.folders(archive).into_values().flatten().collect()
    }

    /// Demande une synchronisation et attend la fin d'un passage commencé après `before`.
    fn sync(&self, archive: i64) -> Value {
        let before = self.wait_idle(archive);
        let route = format!("/archives/{archive}/sync");
        let (status, body) = self.status("POST", &route, None);
        assert!(status == 202 || status == 409, "{status} {body}");
        let deadline = Instant::now() + Duration::from_secs(1200);
        loop {
            let status = self.get(&route);
            let run = &status["last_run"];
            if status["state"] == "idle"
                && run["id"].as_i64().unwrap_or(0) > before
                && run["finished_at"].is_string()
            {
                return run.clone();
            }
            assert!(Instant::now() < deadline, "synchro sans fin : {status}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_idle(&self, archive: i64) -> i64 {
        let deadline = Instant::now() + Duration::from_secs(1200);
        loop {
            let status = self.get(&format!("/archives/{archive}/sync"));
            if status["state"] != "running" && status["state"] != "queued" {
                return status["last_run"]["id"].as_i64().unwrap_or(0);
            }
            assert!(Instant::now() < deadline, "synchro sans fin : {status}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Attend que journal, index et extraction aient rattrapé.
    fn settle(&self) {
        let deadline = Instant::now() + Duration::from_secs(1800);
        loop {
            let b = self.get("/backlog");
            if ["journal", "index", "extraction"]
                .iter()
                .all(|k| b[k].as_u64() == Some(0))
            {
                return;
            }
            assert!(Instant::now() < deadline, "files jamais vides : {b}");
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Vérification de la base et du journal.
    fn verify(&self, checks: &mut Checks, when: &str) {
        let database = self.ok("POST", "/verify/database", None);
        checks.check(
            database["clean"] == true,
            format!("{when} : base : {database}"),
        );
        let journal = self.ok("POST", "/verify/journal", None);
        checks.check(
            journal["clean"] == true,
            format!("{when} : journal : {journal}"),
        );
        let alerts = self.get("/alerts");
        let critical: Vec<&Value> = alerts
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["severity"] == "critical")
            .collect();
        checks.check(
            critical.is_empty(),
            format!("{when} : alertes : {critical:?}"),
        );
    }

    fn import(&self, archive: i64, format: &str, name: &str, data: Vec<u8>) -> (u16, Value) {
        let route = format!(
            "{}/archives/{archive}/import?format={format}&name={name}",
            self.base
        );
        let body = Some(("application/octet-stream", data));
        let (status, bytes) = self.lab.send(&self.token, "POST", &route, body);
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Tous les résultats d'une recherche, et le temps de la première page.
    fn first_page(&self, word: &str, limit: u32) -> Duration {
        let started = Instant::now();
        self.post("/search", &json!({ "text": word, "limit": limit }));
        started.elapsed()
    }

    fn search(&self, body: Value) -> (Vec<i64>, Duration) {
        let mut ids = Vec::new();
        let mut body = body;
        body["limit"] = json!(200);
        let started = Instant::now();
        let mut page = self.post("/search", &body);
        let first = started.elapsed();
        loop {
            assert_eq!(page["complete"], true, "index incomplet : {page}");
            for hit in page["hits"].as_array().unwrap() {
                ids.push(hit["id"].as_i64().unwrap());
            }
            let Some(next) = page["next"].as_str() else {
                return (ids, first);
            };
            body["cursor"] = json!(next);
            page = self.post("/search", &body);
        }
    }

    fn jobs(&self) -> Vec<Value> {
        self.get("/jobs?limit=500").as_array().unwrap().clone()
    }

    fn wait_purge(&self, archive: i64) {
        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            let done = self.jobs().iter().any(|j| {
                j["kind"] == "purge"
                    && j["archive"].as_i64() == Some(archive)
                    && j["state"] == "done"
            });
            if done {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "purge sans fin : {:?}",
                self.jobs()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn percentiles(mut times: Vec<Duration>) -> String {
    times.sort();
    let at = |p: usize| times[(times.len() * p / 100).min(times.len() - 1)];
    format!(
        "{} requêtes, médiane {:.1?}, 99e centile {:.1?}, maximum {:.1?}",
        times.len(),
        at(50),
        at(99),
        times[times.len() - 1]
    )
}

// ---------------------------------------------------------------- scénarios

#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s1_installation() {
    if !enabled() {
        return;
    }
    let mut checks = Checks::default();
    let mut lab = Lab::new("s1", 21451);
    let again = lab.cli(&["init", "--data-dir", path(&lab.data), "--login", "x"]);
    checks.check(again.status.code() == Some(5), "second init accepté");
    lab.start();
    let (token, tenant) = lab.admin();
    lab.cli_ok(&["status"]);
    lab.cli_ok(&["tenants", "create", "Client B"]);
    let tenants = lab.api(&token).get("/tenants");
    checks.check(
        tenants.as_array().is_some_and(|t| t.len() == 2),
        format!("deux clients attendus : {tenants}"),
    );
    lab.cli_ok(&["--tenant", &tenant, "accounts", "add", "--name", "Compta"]);
    lab.cli_ok(&["--tenant", &tenant, "archives", "create", "1", "Principale"]);
    lab.cli_ok(&["--tenant", &tenant, "archives", "create", "1", "Seconde"]);
    let archives = lab.tenant_api(&token, &tenant).get("/archives");
    checks.check(
        archives.as_array().is_some_and(|a| a.len() == 2),
        format!("deux archives attendues : {archives}"),
    );
    lab.stop();
    lab.doctor(&mut checks);
    lab.panics(&mut checks);
    checks.finish("1 installation");
}

#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s2_s3_synchronisation() {
    if !enabled() {
        return;
    }
    let mut checks = Checks::default();
    let user = user("sync");
    let mut imap = Imap::new(&user);
    imap.populate();
    let server = imap.everything();
    let count: usize = server.values().map(Vec::len).sum();
    let bytes: u64 = server.values().flatten().map(|m| m.len() as u64).sum();
    measure("sync mails sur le serveur", count);
    measure("sync octets d'origine", mib(bytes));

    let mut lab = Lab::new("s2", 21452);
    lab.start();
    let (token, tenant) = lab.admin();
    let api = lab.tenant_api(&token, &tenant);
    let account = api.account("Dovecot", Some(&user));
    let started = Instant::now();
    let archive = api.archive(account, "Principale");
    let run = api.sync(archive);
    let elapsed = started.elapsed();
    checks.check(run["failure"].is_null(), format!("synchro : {run}"));
    measure(
        "sync débit (archivage, sans attendre l'index)",
        format!(
            "{elapsed:.1?}, {:.0} mails/s, {:.1} Mio/s",
            count as f64 / elapsed.as_secs_f64(),
            bytes as f64 / 1_048_576.0 / elapsed.as_secs_f64()
        ),
    );
    let failures = api.get(&format!("/archives/{archive}/failures?limit=1000"));
    checks.check(
        failures.as_array().is_some_and(Vec::is_empty),
        format!("échecs de synchro : {failures}"),
    );
    api.settle();
    measure(
        "sync files (index, extraction) vides après",
        format!("{:.1?}", started.elapsed()),
    );
    let got = api.folders(archive);
    for (folder, expected) in &server {
        let found = got.get(folder).cloned().unwrap_or_default();
        same(
            &mut checks,
            &format!("synchro {}", folder.join("/")),
            expected,
            &found,
        );
    }
    checks.check(
        got.len() == server.len(),
        format!("dossiers : {:?}", got.keys()),
    );

    let tenant_dir = lab.data.join("tenants").join(&tenant);
    for part in ["packs", "index", "journal"] {
        measure(&format!("disque {part}"), mib(disk(&tenant_dir.join(part))));
    }
    for part in ["meta.sqlite", "texts.sqlite"] {
        let size = std::fs::metadata(tenant_dir.join(part)).map_or(0, |m| m.len());
        measure(&format!("disque {part}"), mib(size));
    }
    let total = disk(&lab.data);
    measure(
        "disque total du dossier de données",
        format!(
            "{} soit {:.0} % de l'origine",
            mib(total),
            total as f64 * 100.0 / bytes as f64
        ),
    );

    // Recherche sur la grande archive : mots tirés des sujets.
    let subjects: BTreeSet<String> = server
        .values()
        .flatten()
        .filter_map(|raw| {
            let head = String::from_utf8_lossy(&raw[..raw.len().min(4096)]).into_owned();
            let line = head.lines().find_map(|l| l.strip_prefix("Subject: "))?;
            let word = line
                .split(|c: char| !c.is_ascii_alphabetic())
                .find(|w| w.len() > 5)?;
            Some(word.to_lowercase())
        })
        .collect();
    for limit in [20, 200] {
        let times = subjects
            .iter()
            .take(500)
            .map(|w| api.first_page(w, limit))
            .collect();
        measure(
            &format!("recherche (grande archive, première page de {limit})"),
            percentiles(times),
        );
    }

    // ---- scénario 3
    let mut expected = server.clone();
    let inbox = names(FOLDERS[0].1);
    let devis = names(FOLDERS[6].1);
    // Nouveaux messages, et une copie d'un message existant dans le même dossier.
    let added: Vec<Vec<u8>> = (0..40)
        .map(|i| format!("Subject: nouveau {i}\r\n\r\najout {i}\r\n").into_bytes())
        .chain([server[&inbox][0].clone()])
        .collect();
    for raw in &added {
        imap.append("INBOX", raw);
    }
    expected.get_mut(&inbox).unwrap().extend(added);
    // Déplacements d'INBOX vers Projets/Devis, puis suppressions dans INBOX.
    imap.run("SELECT INBOX");
    let list = imap.fetch("INBOX");
    imap.run("SELECT INBOX");
    let moved: Vec<&(u32, Vec<u8>)> = list.iter().skip(5).step_by(11).take(50).collect();
    for (uid, raw) in &moved {
        imap.run(&format!("UID MOVE {uid} \"Projets/Devis\""));
        expected.get_mut(&devis).unwrap().push(raw.clone());
    }
    let remaining = imap.fetch("INBOX");
    imap.run("SELECT INBOX");
    for (uid, _) in remaining.iter().step_by(7).take(60) {
        imap.run(&format!("UID STORE {uid} +FLAGS.SILENT (\\Deleted)"));
    }
    imap.run("EXPUNGE");
    imap.run("EXAMINE INBOX");
    // Renommage d'un dossier.
    imap.run("RENAME \"Archives/A &- B\" \"Archives/Renomm&AOk-\"");
    let renamed = names(&["Archives", "Renommé"]);
    let renamed_content: Vec<Vec<u8>> = imap
        .fetch("Archives/Renomm&AOk-")
        .into_iter()
        .map(|m| m.1)
        .collect();
    expected.insert(renamed, renamed_content);
    // Dossier détruit et recréé à l'identique : nouvelle UIDVALIDITY.
    let japan = imap.fetch(FOLDERS[4].0);
    imap.run("EXAMINE INBOX");
    imap.run(&format!("DELETE \"{}\"", FOLDERS[4].0));
    std::thread::sleep(Duration::from_millis(1500));
    imap.run(&format!("CREATE \"{}\"", FOLDERS[4].0));
    for (_, raw) in &japan {
        imap.append(FOLDERS[4].0, raw);
    }
    // Dossier vidé entièrement.
    imap.run("SELECT \"Sent\"");
    imap.run("STORE 1:* +FLAGS.SILENT (\\Deleted)");
    imap.run("EXPUNGE");

    for pass in 1..=2 {
        let run = api.sync(archive);
        checks.check(run["failure"].is_null(), format!("synchro {pass} : {run}"));
        api.settle();
        let got = api.folders(archive);
        for (folder, wanted) in &expected {
            let found = got.get(folder).cloned().unwrap_or_default();
            same(
                &mut checks,
                &format!("passage {pass} {}", folder.join("/")),
                wanted,
                &found,
            );
        }
        checks.check(
            got.len() == expected.len(),
            format!("dossiers : {:?}", got.keys()),
        );
    }
    api.verify(&mut checks, "après les synchros");
    lab.stop();
    lab.doctor(&mut checks);
    lab.panics(&mut checks);
    checks.finish("2 et 3 synchronisation");
}

/// Chaque message archivé doit être lisible et exister à la source.
fn only_source(checks: &mut Checks, when: &str, api: &Api<'_>, archive: i64, source: &[Vec<u8>]) {
    let got = api.all(archive);
    let (_, extra) = difference(source, &got);
    for raw in extra.iter().take(3) {
        eprintln!(
            "PERTE ? {when}, message altéré ou en double : {}",
            sketch(raw)
        );
    }
    checks.check(
        extra.is_empty(),
        format!("{when} : {} message(s) altéré(s) ou en double", extra.len()),
    );
}

/// Attend que l'archive atteigne `target` présences, ou que `busy` devienne faux.
fn wait_count(api: &Api<'_>, archive: i64, target: u64, mut busy: impl FnMut() -> bool) -> u64 {
    loop {
        let n = api.messages(archive);
        if n >= target || !busy() {
            return n;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s4a_coupures_synchro() {
    if !enabled() {
        return;
    }
    let mut checks = Checks::default();
    let user = user("coupe");
    let mut imap = Imap::new(&user);
    imap.populate();
    let server = imap.everything();
    let source: Vec<Vec<u8>> = server.values().flatten().cloned().collect();
    let total = source.len() as u64;

    let mut lab = Lab::new("s4a", 21453);
    lab.start();
    let (token, tenant) = lab.admin();
    let account;
    let archive;
    {
        let api = lab.tenant_api(&token, &tenant);
        account = api.account("Dovecot", Some(&user));
        archive = api.archive(account, "Principale");
    }
    let targets = [
        1,
        total / 20,
        total / 6,
        total / 3,
        total / 2,
        total * 2 / 3,
        total * 5 / 6,
        total - 3,
    ];
    for (i, target) in targets.into_iter().enumerate() {
        let api = lab.tenant_api(&token, &tenant);
        // Le planificateur a pu reprendre seul : un refus « déjà en cours » convient.
        let (status, body) = api.status("POST", &format!("/archives/{archive}/sync"), None);
        assert!(status == 202 || status == 409, "{status} {body}");
        let deadline = Instant::now() + Duration::from_secs(600);
        let seen = wait_count(&api, archive, target, || {
            assert!(Instant::now() < deadline);
            let s = api.get(&format!("/archives/{archive}/sync"));
            s["state"] != "idle"
        });
        // Instants variés, y compris au milieu d'un lot.
        std::thread::sleep(Duration::from_millis([0, 3, 11, 0, 29, 1, 47, 7][i]));
        lab.kill();
        eprintln!("coupure {i} pendant la synchro à {seen}/{total}");
        lab.start();
        let api = lab.tenant_api(&token, &tenant);
        let after = api.messages(archive);
        checks.check(
            after >= seen,
            format!("coupure {i} : {seen} messages avant, {after} après redémarrage"),
        );
        only_source(
            &mut checks,
            &format!("coupure synchro {i}"),
            &api,
            archive,
            &source,
        );
        api.verify(&mut checks, &format!("coupure synchro {i}"));
    }
    let api = lab.tenant_api(&token, &tenant);
    let run = api.sync(archive);
    checks.check(run["failure"].is_null(), format!("synchro finale : {run}"));
    let run = api.sync(archive);
    checks.check(
        run["counters"]["stored"] == 0,
        format!("synchro à vide : {run}"),
    );
    api.settle();
    let got = api.folders(archive);
    for (folder, expected) in &server {
        let found = got.get(folder).cloned().unwrap_or_default();
        same(
            &mut checks,
            &format!("après coupures {}", folder.join("/")),
            expected,
            &found,
        );
    }
    api.verify(&mut checks, "fin des coupures de synchro");
    lab.stop();
    lab.doctor(&mut checks);
    checks.finish("4a coupures pendant la synchro");
}

#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s4b_coupures_import() {
    if !enabled() {
        return;
    }
    let mut checks = Checks::default();
    let source = contents(&mails(&seed().join("mbox_expected")));
    let mbox = std::fs::read(seed().join("import.mbox")).unwrap();
    let total = source.len() as u64;
    let mut lab = Lab::new("s4b", 21454);
    lab.start();
    let (token, tenant) = lab.admin();
    let archive = {
        let api = lab.tenant_api(&token, &tenant);
        let account = api.account("Import", None);
        api.archive(account, "MBOX")
    };
    let targets = [
        1,
        total / 10,
        total / 4,
        total / 2,
        total * 3 / 4,
        total - 2,
    ];
    for (i, target) in targets.into_iter().enumerate() {
        let route = format!("/tenants/{tenant}/archives/{archive}/import?format=mbox&name=b.mbox");
        let (url, agent, token2, data) =
            (lab.url(), lab.agent.clone(), token.clone(), mbox.clone());
        let upload = std::thread::spawn(move || {
            let body = Some(("application/octet-stream", data));
            request(&agent, &url, &token2, "POST", &route, body).map(|r| r.0)
        });
        let api = lab.tenant_api(&token, &tenant);
        let seen = wait_count(&api, archive, target, || !upload.is_finished());
        std::thread::sleep(Duration::from_millis([0, 2, 9, 0, 23, 5][i]));
        lab.kill();
        eprintln!(
            "coupure {i} pendant l'import à {seen}/{total} : {:?}",
            upload.join()
        );
        lab.start();
        let api = lab.tenant_api(&token, &tenant);
        let after = api.messages(archive);
        checks.check(
            after >= seen,
            format!("coupure {i} : {seen} messages avant, {after} après redémarrage"),
        );
        only_source(
            &mut checks,
            &format!("coupure import {i}"),
            &api,
            archive,
            &source,
        );
        api.verify(&mut checks, &format!("coupure import {i}"));
    }
    let api = lab.tenant_api(&token, &tenant);
    let (status, report) = api.import(archive, "mbox", "b.mbox", mbox.clone());
    checks.check(status == 200, format!("import final : {status} {report}"));
    let (status, report) = api.import(archive, "mbox", "b.mbox", mbox);
    checks.check(
        status == 200 && report["stored"] == 0,
        format!("réimport : {status} {report}"),
    );
    same(&mut checks, "import coupé", &source, &api.all(archive));
    api.settle();
    api.verify(&mut checks, "fin des coupures d'import");
    lab.stop();
    lab.doctor(&mut checks);
    checks.finish("4b coupures pendant l'import");
}

#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s4c_coupures_suppression() {
    if !enabled() {
        return;
    }
    let mut checks = Checks::default();
    let mbox = std::fs::read(seed().join("import.mbox")).unwrap();
    let kept_source = contents(&mails(&seed().join("mbox_expected")));
    let own = mails(&seed().join("eml"));
    let mut lab = Lab::new("s4c", 21455);
    lab.start();
    let (token, tenant) = lab.admin();
    let (account, kept);
    {
        let api = lab.tenant_api(&token, &tenant);
        api.ok(
            "PUT",
            "/retention",
            Some(&json!({"years": 0, "fiscal_end_month": 12})),
        );
        account = api.account("Import", None);
        kept = api.archive(account, "Gardée");
    }
    for round in 0..5 {
        let doomed = {
            let api = lab.tenant_api(&token, &tenant);
            let doomed = api.archive(account, &format!("Condamnée {round}"));
            // Importée la première : les contenus communs vivent dans ses packs.
            let (status, report) = api.import(doomed, "mbox", "b.mbox", mbox.clone());
            assert_eq!(status, 200, "{report}");
            for (_, raw) in own.iter().take(600) {
                let (status, report) = api.import(doomed, "eml", "m.eml", raw.clone());
                assert_eq!(status, 200, "{report}");
            }
            let (status, report) = api.import(kept, "mbox", "b.mbox", mbox.clone());
            assert_eq!(status, 200, "{report}");
            doomed
        };
        let before = lab.tenant_api(&token, &tenant).messages(doomed);
        // La demande elle-même peut être coupée : l'archive est alors entière, ou disparue.
        let named = format!("/archives/{doomed}?confirm=Condamn%C3%A9e%20{round}");
        let route = format!("/tenants/{tenant}{named}");
        let (url, agent, token2) = (lab.url(), lab.agent.clone(), token.clone());
        let delete = std::thread::spawn(move || {
            request(&agent, &url, &token2, "DELETE", &route, None).map(|r| r.0)
        });
        std::thread::sleep(Duration::from_millis([0, 4, 15, 60, 250][round]));
        lab.kill();
        let answer = delete.join().unwrap();
        eprintln!("coupure de la suppression {round} : réponse {answer:?}");
        for cut in 0..4 {
            lab.start();
            std::thread::sleep(Duration::from_millis(
                [0, 30, 180, 700][cut] + 13 * round as u64,
            ));
            lab.kill();
        }
        lab.start();
        let api = lab.tenant_api(&token, &tenant);
        let (status, view) = api.status("GET", &format!("/archives/{doomed}"), None);
        let gone = status == 404 || view["state"] == "deleting" || view["state"] == "purged";
        if answer.as_ref().is_ok_and(|s| *s < 300) {
            checks.check(gone, format!("suppression acquittée puis revenue : {view}"));
        }
        if gone {
            api.wait_purge(doomed);
        } else {
            checks.check(
                api.messages(doomed) == before,
                format!("tour {round} : archive à moitié supprimée : {view}"),
            );
            api.ok("DELETE", &named, None);
            api.wait_purge(doomed);
        }
        api.settle();
        same(
            &mut checks,
            &format!("archive gardée tour {round}"),
            &kept_source,
            &api.all(kept),
        );
        api.verify(&mut checks, &format!("suppression tour {round}"));
    }
    lab.stop();
    lab.doctor(&mut checks);
    checks.finish("4c coupures pendant la suppression");
}

#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s5_recherche() {
    if !enabled() {
        return;
    }
    let mut checks = Checks::default();
    let dir = seed().join("search");
    let truth_file = root().join("verite.json");
    python(&["truth", path(&dir), path(&truth_file)]);
    let truth: BTreeMap<String, BTreeMap<String, Vec<String>>> =
        serde_json::from_slice(&std::fs::read(&truth_file).unwrap()).unwrap();

    let mut lab = Lab::new("s5", 21456);
    lab.start();
    let (token, tenant) = lab.admin();
    let api = lab.tenant_api(&token, &tenant);
    let account = api.account("Import", None);
    let archive = api.archive(account, "Recherche");
    lab.cli_ok(&["import", &archive.to_string(), path(&dir)]);
    api.settle();

    // Un identifiant de message désigne un contenu : on le relie aux fichiers sources.
    let mut by_hash: HashMap<String, BTreeSet<String>> = HashMap::new();
    for (name, raw) in mails(&dir) {
        by_hash
            .entry(BlobHash::of(&raw).to_string())
            .or_default()
            .insert(name);
    }
    let mut files_of: HashMap<i64, BTreeSet<String>> = HashMap::new();
    for (message, _) in api.instances(archive) {
        let hash = BlobHash::of(&api.raw(message).1).to_string();
        let names = by_hash.get(&hash).cloned().unwrap_or_default();
        checks.check(!names.is_empty(), format!("message {message} altéré"));
        files_of.insert(message, names);
    }

    // mot -> fichiers qui le contiennent, tous champs confondus.
    let mut index: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (file, fields) in &truth {
        for words in fields.values() {
            for w in words {
                index.entry(w).or_default().insert(file);
            }
        }
    }
    let plain =
        |w: &str| w.len() >= 7 && w.len() <= 20 && w.bytes().all(|b| b.is_ascii_lowercase());
    for (field, wanted) in [("body", 150), ("subject", 80), ("docx", 60), ("pdf", 60)] {
        let pool: BTreeSet<&str> = truth
            .values()
            .filter_map(|f| f.get(field))
            .flatten()
            .map(String::as_str)
            .filter(|w| plain(w) && index[w].len() <= 60)
            .collect();
        let step = (pool.len() / wanted).max(1);
        let (mut asked, mut missed_words, mut extra_words) = (0, 0, 0);
        let mut examples = Vec::new();
        for word in pool.iter().step_by(step).take(wanted) {
            asked += 1;
            let found: BTreeSet<&str> = api
                .search(json!({ "text": word }))
                .0
                .iter()
                .flat_map(|id| files_of[id].iter().map(String::as_str))
                .collect();
            let expected = &index[word];
            let missed: Vec<_> = expected.difference(&found).take(4).collect();
            if !missed.is_empty() {
                missed_words += 1;
                if examples.len() < 6 {
                    examples.push(format!("{word} absent de {missed:?}"));
                }
            }
            let extra: Vec<_> = found.difference(expected).take(4).collect();
            if !extra.is_empty() {
                extra_words += 1;
                if extra_words <= 3 {
                    eprintln!("recherche {field} : {word} trouvé en plus dans {extra:?}");
                }
            }
        }
        measure(
            &format!("recherche {field}"),
            format!(
                "{asked} mots, {missed_words} avec des messages manqués, {extra_words} avec des résultats en plus"
            ),
        );
        checks.check(asked > 0, format!("aucun mot à chercher pour {field}"));
        checks.check(
            missed_words == 0,
            format!(
                "recherche {field} : {missed_words}/{asked} mots incomplets, ex. {examples:#?}"
            ),
        );
    }
    // Mots posés exprès : le résultat est exact.
    for i in 0..10 {
        for word in [
            format!("sujetunique{i:02}zq"),
            format!("corpsunique{i:02}zq"),
        ] {
            let ids = api.search(json!({ "text": word })).0;
            let wanted = format!("unique{i:02}.eml");
            checks.check(
                ids.len() == 1 && files_of[&ids[0]].contains(&wanted),
                format!("{word} : {} résultat(s)", ids.len()),
            );
        }
    }
    checks.check(
        api.search(json!({"text": "communazq"})).0.len() == 5,
        "communazq : 5 attendus",
    );
    checks.check(
        api.search(json!({"text": "introuvablezzqx"})).0.is_empty(),
        "mot absent trouvé",
    );
    let words: Vec<&str> = index.keys().copied().filter(|w| plain(w)).collect();
    let step = (words.len() / 1000).max(1);
    let times = words
        .iter()
        .step_by(step)
        .take(1000)
        .map(|w| api.search(json!({ "text": w })).1)
        .collect();
    measure(
        "recherche (1640 messages, mots du corpus)",
        percentiles(times),
    );
    let failures = api.get("/extraction-failures?limit=1000");
    measure(
        "extractions en échec",
        failures.as_array().map_or(0, Vec::len),
    );
    api.verify(&mut checks, "recherche");
    lab.stop();
    checks.finish("5 recherche");
}

fn unzip(zip: &Path, to: &Path) {
    let out = Command::new("unzip")
        // Sans locale, unzip déforme les noms accentués.
        .env("LC_ALL", "C.UTF-8")
        .args(["-q", path(zip), "-d", path(to)])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
}

#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s6_import_export() {
    if !enabled() {
        return;
    }
    let mut checks = Checks::default();
    let eml_dir = seed().join("eml");
    let eml = contents(&mails(&eml_dir));
    let mbox_file = seed().join("import.mbox");
    let mbox = contents(&mails(&seed().join("mbox_expected")));
    let size = |list: &[Vec<u8>]| list.iter().map(|m| m.len() as u64).sum::<u64>();

    let mut lab = Lab::new("s6", 21457);
    lab.start();
    let (token, tenant) = lab.admin();
    let ids: Vec<String> = {
        let api = lab.tenant_api(&token, &tenant);
        let account = api.account("Import", None);
        [
            "eml",
            "mbox",
            "direct-eml",
            "direct-mbox",
            "retour-eml",
            "retour-mbox",
            "retour-mbox-api",
            "retour-zip-api",
            "retour-fichiers-api",
            "direct-zip",
            "direct-seul",
        ]
        .iter()
        .map(|n| api.archive(account, n).to_string())
        .collect()
    };
    let number = |i: usize| ids[i].parse::<i64>().unwrap();
    let report = |label: &str, n: usize, bytes: u64, elapsed: Duration| {
        measure(
            label,
            format!(
                "{n} mails, {} en {elapsed:.1?} : {:.0} mails/s, {:.1} Mio/s",
                mib(bytes),
                n as f64 / elapsed.as_secs_f64(),
                bytes as f64 / 1_048_576.0 / elapsed.as_secs_f64()
            ),
        );
    };

    let started = Instant::now();
    let out = lab.cli(&["import", &ids[0], path(&eml_dir)]);
    report(
        "import EML par le serveur",
        eml.len(),
        size(&eml),
        started.elapsed(),
    );
    checks.check(out.status.success(), format!("import eml : {}", text(&out)));
    let started = Instant::now();
    let out = lab.cli(&["import", &ids[1], path(&mbox_file)]);
    report(
        "import MBOX par le serveur",
        mbox.len(),
        size(&mbox),
        started.elapsed(),
    );
    checks.check(
        out.status.success(),
        format!("import mbox : {}", text(&out)),
    );
    let api = lab.tenant_api(&token, &tenant);
    same(&mut checks, "import EML", &eml, &api.all(number(0)));
    same(&mut checks, "import MBOX", &mbox, &api.all(number(1)));

    // Exports, par la ligne de commande.
    let exports = lab.home.join("exports");
    std::fs::create_dir_all(&exports).unwrap();
    let mut export = |lab: &Lab, archive: &str, format: &str, name: &str| {
        let zip = exports.join(format!("{name}.zip"));
        let started = Instant::now();
        let out = lab.cli(&["export", archive, "--format", format, "-o", path(&zip)]);
        measure(
            &format!("export {name}"),
            format!("{:.1?}", started.elapsed()),
        );
        checks.check(
            out.status.success(),
            format!("export {name} : {}", text(&out)),
        );
        let dir = exports.join(name);
        unzip(&zip, &dir);
        dir
    };
    let eml_as_eml = export(&lab, &ids[0], "eml", "eml-en-eml");
    let eml_as_mbox = export(&lab, &ids[0], "mbox", "eml-en-mbox");
    let mbox_as_eml = export(&lab, &ids[1], "eml", "mbox-en-eml");
    let mbox_as_mbox = export(&lab, &ids[1], "mbox", "mbox-en-mbox");
    for (what, dir, expected) in [
        ("export EML d'EML", &eml_as_eml, &eml),
        ("export EML de MBOX", &mbox_as_eml, &mbox),
    ] {
        same(&mut checks, what, expected, &contents(&mails(dir)));
    }
    for (what, dir, expected) in [
        ("export MBOX d'EML", &eml_as_mbox, &eml),
        ("export MBOX de MBOX", &mbox_as_mbox, &mbox),
    ] {
        let split = dir.with_extension("eclate");
        std::fs::create_dir_all(&split).unwrap();
        python(&["unmbox", path(dir), path(&split)]);
        same(&mut checks, what, expected, &contents(&mails(&split)));
    }

    // Retour par le serveur : ce que ferait un utilisateur avec le zip décompressé.
    let out = lab.cli(&["import", &ids[4], path(&eml_as_eml)]);
    checks.check(out.status.success(), format!("retour eml : {}", text(&out)));
    same(
        &mut checks,
        "retour d'export EML par le serveur",
        &eml,
        &api.all(number(4)),
    );
    let out = lab.cli(&["import", &ids[6], path(&eml_as_mbox)]);
    checks.check(
        out.status.success(),
        format!("retour mbox : {}", text(&out)),
    );
    same(
        &mut checks,
        "retour d'export MBOX par le serveur, dossier",
        &eml,
        &api.all(number(6)),
    );
    // Le ZIP tel quel, puis chaque fichier mbox seul, sans manifeste.
    let zip = exports.join("eml-en-mbox.zip");
    let out = lab.cli(&["import", &ids[7], path(&zip)]);
    checks.check(out.status.success(), format!("retour zip : {}", text(&out)));
    same(
        &mut checks,
        "retour d'export MBOX par le serveur, ZIP",
        &eml,
        &api.all(number(7)),
    );
    for (name, _) in files(&eml_as_mbox) {
        if name != "arcmail-manifest.tsv" {
            let file = eml_as_mbox.join(&name);
            lab.cli_ok(&["import", &ids[8], path(&file), "--folder", &name]);
        }
    }
    same(
        &mut checks,
        "retour d'export MBOX par le serveur, fichier par fichier",
        &eml,
        &api.all(number(8)),
    );
    lab.stop();

    // Mode direct, serveur arrêté : débit du moteur seul, et retour d'export avec manifeste.
    let direct = |lab: &Lab, archive: &str, source: &Path, format: &str| {
        lab.cli_input(
            "direct",
            &[
                "import",
                archive,
                path(source),
                "--format",
                format,
                "--data-dir",
                path(&lab.data),
                "--login",
                "admin",
                "--password-stdin",
                "--tenant",
                &tenant,
            ],
            PASSWORD,
        )
    };
    let started = Instant::now();
    let out = direct(&lab, &ids[2], &eml_dir, "eml");
    report(
        "import EML direct (contenus déjà connus)",
        eml.len(),
        size(&eml),
        started.elapsed(),
    );
    checks.check(out.status.success(), format!("direct eml : {}", text(&out)));
    let out = direct(&lab, &ids[3], &mbox_file, "mbox");
    checks.check(
        out.status.success(),
        format!("direct mbox : {}", text(&out)),
    );
    let out = direct(&lab, &ids[5], &eml_as_mbox, "mbox");
    checks.check(
        out.status.success(),
        format!("retour mbox direct : {}", text(&out)),
    );
    let out = direct(&lab, &ids[9], &zip, "mbox");
    checks.check(
        out.status.success(),
        format!("retour zip direct : {}", text(&out)),
    );
    let (name, raw) = mails(&eml_dir).remove(0);
    let out = direct(&lab, &ids[10], &eml_dir.join(name), "eml");
    checks.check(
        out.status.success(),
        format!("fichier eml direct : {}", text(&out)),
    );
    lab.start();
    let token = lab.login("admin");
    let api = lab.tenant_api(&token, &tenant);
    same(
        &mut checks,
        "fichier EML direct",
        &[raw],
        &api.all(number(10)),
    );
    same(
        &mut checks,
        "retour d'export MBOX direct, ZIP",
        &eml,
        &api.all(number(9)),
    );
    same(&mut checks, "import EML direct", &eml, &api.all(number(2)));
    same(
        &mut checks,
        "import MBOX direct",
        &mbox,
        &api.all(number(3)),
    );
    same(
        &mut checks,
        "retour d'export MBOX direct avec manifeste",
        &eml,
        &api.all(number(5)),
    );
    api.settle();
    api.verify(&mut checks, "import et export");
    lab.stop();

    // Débit d'import sur une base neuve : aucun contenu déjà connu.
    let mut fresh = Lab::new("s6-neuf", 21459);
    fresh.start();
    let (token2, tenant2) = fresh.admin();
    let ids2: Vec<String> = {
        let api = fresh.tenant_api(&token2, &tenant2);
        let account = api.account("Import", None);
        vec![
            api.archive(account, "a").to_string(),
            api.archive(account, "b").to_string(),
        ]
    };
    fresh.stop();
    for (id, source, format, list) in [
        (&ids2[0], &eml_dir, "eml", &eml),
        (&ids2[1], &mbox_file, "mbox", &mbox),
    ] {
        let started = Instant::now();
        let out = fresh.cli_input(
            "direct",
            &[
                "import",
                id,
                path(source),
                "--format",
                format,
                "--data-dir",
                path(&fresh.data),
                "--login",
                "admin",
                "--password-stdin",
                "--tenant",
                &tenant2,
            ],
            PASSWORD,
        );
        report(
            &format!("import {format} direct, base neuve (index compris)"),
            list.len(),
            size(list),
            started.elapsed(),
        );
        checks.check(
            out.status.success(),
            format!("direct neuf : {}", text(&out)),
        );
    }
    let mut same_mails = Lab::new("s6-neuf-mbox", 21458);
    same_mails.start();
    let (token3, tenant3) = same_mails.admin();
    let id3 = {
        let api = same_mails.tenant_api(&token3, &tenant3);
        let account = api.account("Import", None);
        api.archive(account, "c").to_string()
    };
    same_mails.stop();
    let started = Instant::now();
    let out = same_mails.cli_input(
        "direct",
        &[
            "import",
            &id3,
            path(&eml_as_mbox),
            "--data-dir",
            path(&same_mails.data),
            "--login",
            "admin",
            "--password-stdin",
            "--tenant",
            &tenant3,
        ],
        PASSWORD,
    );
    report(
        "import direct des mêmes mails en MBOX, base neuve",
        eml.len(),
        size(&eml),
        started.elapsed(),
    );
    checks.check(out.status.success(), format!("neuf mbox : {}", text(&out)));
    lab.doctor(&mut checks);
    fresh.doctor(&mut checks);
    checks.finish("6 import et export");
}

#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s7_droits() {
    if !enabled() {
        return;
    }
    let mut checks = Checks::default();
    let mut lab = Lab::new("s7", 21458);
    lab.start();
    let (token, a) = lab.admin();
    let admin = lab.api(&token);
    let b = admin.post("/tenants", &json!({"name": "Client B"}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let api_a = lab.tenant_api(&token, &a);
    admin.post(
        &format!("/tenants/{b}/users"),
        &json!({"login": "bob", "password": PASSWORD, "role": "admin"}),
    );
    let bob = lab.login("bob");
    let api_b = lab.tenant_api(&bob, &b);
    let first = api_a.account("A un", None);
    let second = api_a.account("A deux", None);
    let other = api_b.account("B un", None);
    let archive_first = api_a.archive(first, "a1");
    let archive_second = api_a.archive(second, "a2");
    let archive_b = api_b.archive(other, "b1");
    let mail = |who: &str| format!("Subject: secret{who}zq\r\n\r\ncontenu{who}zq\r\n").into_bytes();
    for (api, archive, who) in [
        (&api_a, archive_first, "alpha"),
        (&api_a, archive_second, "delta"),
        (&api_b, archive_b, "bravo"),
    ] {
        let (status, body) = api.import(archive, "eml", "m.eml", mail(who));
        assert_eq!(status, 200, "{body}");
    }
    api_a.settle();
    api_b.settle();
    // L'administrateur de l'instance n'est pas membre de B : rien de son contenu ne lui est rendu.
    let outsider = lab.tenant_api(&token, &b);
    let message_b = api_b.instances(archive_b)[0].0;
    for route in [
        "/accounts".to_owned(),
        "/archives".to_owned(),
        format!("/archives/{archive_b}/messages"),
        format!("/messages/{message_b}/raw"),
    ] {
        let (status, body) = outsider.status("GET", &route, None);
        let empty = status == 200 && body.as_array().is_some_and(Vec::is_empty);
        checks.check(
            status == 403 || status == 404 || empty,
            format!("admin d'instance chez B {route} : {status} {body}"),
        );
    }
    let alpha = api_a.instances(archive_first)[0].0;
    let delta = api_a.instances(archive_second)[0].0;
    api_a.post(
        "/users",
        &json!({"login": "carole", "password": PASSWORD, "role": "user", "accounts": [first]}),
    );

    let spy = lab.tenant_api(&bob, &a);
    let visible = lab.api(&bob).get("/tenants").to_string();
    checks.check(
        !visible.contains(&a) && !visible.contains("Client A"),
        format!("bob voit {visible}"),
    );
    let gets = [
        String::new(),
        "/accounts".into(),
        format!("/accounts/{first}"),
        "/archives".into(),
        format!("/archives/{archive_first}"),
        format!("/archives/{archive_first}/messages"),
        format!("/archives/{archive_first}/folders"),
        format!("/messages/{alpha}"),
        format!("/messages/{alpha}/raw"),
        format!("/messages/{delta}/text"),
        "/stats".into(),
        "/users".into(),
        "/journal".into(),
        "/holds".into(),
    ];
    for route in &gets {
        let (status, body) = spy.status("GET", route, None);
        checks.check(
            status == 403 || status == 404,
            format!("bob GET client A {route} : {status} {body}"),
        );
    }
    for (method, route, body) in [
        (
            "POST",
            "/search".to_owned(),
            Some(json!({"text": "contenualphazq"})),
        ),
        (
            "POST",
            "/export".to_owned(),
            Some(json!({"format": "eml", "archive": archive_first})),
        ),
        ("DELETE", format!("/archives/{archive_first}"), None),
        ("POST", format!("/archives/{archive_first}/sync"), None),
    ] {
        let (status, body) = spy.status(method, &route, body.as_ref());
        checks.check(
            status == 403 || status == 404,
            format!("bob {method} client A {route} : {status} {body}"),
        );
    }
    // Dans son propre client, les identifiants de l'autre ne donnent rien de l'autre.
    let own = lab.tenant_api(&bob, &b);
    for id in [alpha, delta] {
        let (status, raw) = own.raw(id);
        checks.check(
            status == 404 || raw == mail("bravo"),
            format!("bob lit {id} : {status} {}", String::from_utf8_lossy(&raw)),
        );
    }
    checks.check(
        own.search(json!({"text": "contenualphazq"})).0.is_empty(),
        "bob trouve A",
    );

    let carole = lab.login("carole");
    let c = lab.tenant_api(&carole, &a);
    checks.check(
        c.raw(alpha) == (200, mail("alpha")),
        "carole ne lit pas son compte",
    );
    for route in [
        format!("/messages/{delta}/raw"),
        format!("/messages/{delta}"),
        format!("/accounts/{second}"),
        format!("/archives/{archive_second}/messages"),
    ] {
        let (status, _) = c.status("GET", &route, None);
        checks.check(
            status == 403 || status == 404,
            format!("carole GET {route} : {status}"),
        );
    }
    checks.check(
        c.search(json!({"text": "contenudeltazq"})).0.is_empty(),
        "carole trouve a2",
    );
    checks.check(
        !c.get("/accounts").to_string().contains("A deux"),
        "carole voit le second compte",
    );

    // Par la ligne de commande.
    let login = lab.cli_input("bob", &["login", "bob", "--password-stdin"], PASSWORD);
    assert!(login.status.success(), "{}", text(&login));
    let stolen = lab.home.join("vole");
    for args in [
        vec!["--tenant", &a, "accounts", "list"],
        vec!["--tenant", &a, "search", "contenualphazq"],
        vec!["--tenant", &a, "message", "raw", "1", "-o", path(&stolen)],
        vec!["--tenant", &a, "export", "1", "-o", path(&stolen)],
        vec!["--tenant", &a, "archives", "delete", "1", "--yes"],
    ] {
        let out = lab.cli_input("bob", &args, "");
        checks.check(
            matches!(out.status.code(), Some(3 | 4)) && !text(&out).contains("alphazq"),
            format!("bob {args:?} : {:?} {}", out.status.code(), text(&out)),
        );
    }
    checks.check(!stolen.exists(), "fichier écrit malgré le refus");
    lab.stop();
    let out = lab.cli_input(
        "bob",
        &[
            "export",
            &archive_first.to_string(),
            "-o",
            path(&stolen),
            "--data-dir",
            path(&lab.data),
            "--login",
            "bob",
            "--password-stdin",
            "--tenant",
            &a,
        ],
        PASSWORD,
    );
    checks.check(
        !out.status.success() && !stolen.exists(),
        format!("export direct par bob : {}", text(&out)),
    );
    lab.panics(&mut checks);
    checks.finish("7 droits");
}

#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s8_suppression() {
    if !enabled() {
        return;
    }
    let mut checks = Checks::default();
    let user = user("suppr");
    let mut imap = Imap::new(&user);
    imap.populate();
    let count: usize = imap.everything().values().map(Vec::len).sum();
    let mut lab = Lab::new("s8", 21450);
    lab.start();
    let (token, tenant) = lab.admin();
    let api = lab.tenant_api(&token, &tenant);
    let account = api.account("Dovecot", Some(&user));
    let archive = api.archive(account, "Principale");
    api.sync(archive);
    api.settle();
    let id = archive.to_string();

    lab.cli_ok(&["retention", "set", "10"]);
    let (status, body) = api.status(
        "DELETE",
        &format!("/archives/{archive}?confirm=Principale"),
        None,
    );
    checks.check(
        status == 409 && body["error"]["code"] == "retained",
        format!("sous rétention : {status} {body}"),
    );
    let out = lab.cli(&["archives", "delete", &id, "--yes"]);
    checks.check(
        out.status.code() == Some(5),
        format!("sous rétention : {}", text(&out)),
    );
    let (status, _) = api.status(
        "DELETE",
        &format!("/accounts/{account}?confirm=Dovecot"),
        None,
    );
    checks.check(status == 409, format!("compte sous rétention : {status}"));
    lab.cli_ok(&["retention", "set", "0"]);
    let hold = api.post("/holds", &json!({"archive": archive, "reason": "litige"}))["id"]
        .as_i64()
        .unwrap();
    let (status, body) = api.status(
        "DELETE",
        &format!("/archives/{archive}?confirm=Principale"),
        None,
    );
    checks.check(status == 409, format!("sous gel : {status} {body}"));
    api.ok("DELETE", &format!("/holds/{hold}"), None);
    checks.check(
        api.messages(archive) == count as u64,
        "archive entamée par les refus",
    );

    let packs = lab.data.join("tenants").join(&tenant).join("packs");
    let tenant_dir = lab.data.join("tenants").join(&tenant);
    let (packs_before, all_before) = (disk(&packs), disk(&tenant_dir));
    let started = Instant::now();
    api.ok(
        "DELETE",
        &format!("/archives/{archive}?confirm=Principale"),
        None,
    );
    measure(
        "suppression temps de réponse",
        format!("{:.1?} pour {count} mails", started.elapsed()),
    );
    let listed = api.get("/archives").to_string();
    checks.check(
        !listed.contains("\"active\""),
        format!("encore listée : {listed}"),
    );
    checks.check(
        api.search(json!({"text": "the"})).0.is_empty(),
        "encore trouvée par la recherche",
    );
    api.wait_purge(archive);
    measure(
        "suppression purge terminée après",
        format!("{:.1?}", started.elapsed()),
    );
    api.settle();
    measure(
        "suppression files vides après",
        format!("{:.1?}", started.elapsed()),
    );
    measure(
        "suppression espace des packs",
        format!("{} avant, {} après", mib(packs_before), mib(disk(&packs))),
    );
    measure(
        "suppression espace du client",
        format!(
            "{} avant, {} après",
            mib(all_before),
            mib(disk(&tenant_dir))
        ),
    );
    checks.check(disk(&packs) < packs_before / 20, "packs non rendus");
    api.verify(&mut checks, "après suppression");
    lab.stop();
    lab.doctor(&mut checks);
    lab.panics(&mut checks);
    checks.finish("8 suppression");
}

/// Le serveur mail vu dossier par dossier : UID et contenu.
fn by_uid(imap: &mut Imap) -> BTreeMap<Vec<String>, BTreeMap<u32, Vec<u8>>> {
    FOLDERS
        .iter()
        .map(|(wire, decoded)| (names(decoded), imap.fetch(wire).into_iter().collect()))
        .collect()
}

fn count(all: &BTreeMap<Vec<String>, BTreeMap<u32, Vec<u8>>>) -> usize {
    all.values().map(BTreeMap::len).sum()
}

fn backup(api: &Api<'_>) {
    let before = api.get("/backup")["last_success_at"].clone();
    let (status, body) = api.status("POST", "/backup", None);
    assert!(status == 202 || status == 409, "{status} {body}");
    let deadline = Instant::now() + Duration::from_secs(1200);
    loop {
        let now = api.get("/backup");
        if now["running_since"].is_null() && now["last_success_at"] != before {
            return;
        }
        assert!(Instant::now() < deadline, "sauvegarde sans fin : {now}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Archiver, sauvegarder, nettoyer sous des coupures, détruire l'instance, restaurer, tout relire.
#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s9_nettoyage() {
    if !enabled() {
        return;
    }
    let mut checks = Checks::default();
    let user = user("net");
    let mut imap = Imap::new(&user);
    imap.populate();
    // Ce que personne ne doit toucher : marqué d'un drapeau, ou déjà marqué par un autre client.
    imap.run("SELECT INBOX");
    imap.run("UID STORE 3,9,27 +FLAGS.SILENT (\\Flagged)");
    imap.run("UID STORE 4,10,28 +FLAGS.SILENT (\\Deleted)");
    let server = by_uid(&mut imap);

    let mut lab = Lab::new("s9", 21451);
    lab.start();
    let (token, tenant) = lab.admin();
    let account = {
        let api = lab.tenant_api(&token, &tenant);
        let account = api.account("Dovecot", Some(&user));
        api.archive(account, "Principale");
        account
    };
    let archive = lab.tenant_api(&token, &tenant).get("/archives")[0]["id"]
        .as_i64()
        .unwrap();
    let api = lab.tenant_api(&token, &tenant);
    let run = api.sync(archive);
    checks.check(run["failure"].is_null(), format!("synchro : {run}"));
    api.settle();
    let compte = account.to_string();
    let refused = lab.cli(&["cleanup", "enable", &compte, "--keep-nothing"]);
    checks.check(
        !refused.status.success(),
        format!("activé sans sauvegarde : {}", text(&refused)),
    );
    lab.stop();
    let before = std::mem::take(&mut lab.peak_kib);
    measure("s9 mémoire, synchronisation seule", mib(before * 1024));

    // Personne n'attend 24 heures ici : l'archive vieillit de deux jours, serveur arrêté.
    let base = lab.data.join("tenants").join(&tenant).join("meta.sqlite");
    let out = Command::new("python3")
        .args(["-I", "-c"])
        .arg(
            "import sqlite3, sys\nc = sqlite3.connect(sys.argv[1])\n\
             c.execute('UPDATE instances SET archived_at = archived_at - 172800')\n\
             c.commit()\nc.close()",
        )
        .arg(&base)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));

    let copies = lab.home.join("sauvegardes");
    std::fs::create_dir_all(&copies).unwrap();
    lab.start();
    let (token, _) = lab.admin();
    let instance = lab.api(&token);
    let mut settings = instance.get("/maintenance/settings");
    settings["backup"]["destination"] = json!(path(&copies));
    instance.ok("PUT", "/maintenance/settings", Some(&settings));
    backup(&instance);

    let wrong = [
        "cleanup",
        "enable",
        &compte,
        "--keep-nothing",
        "--address",
        "x@y.ch",
    ];
    checks.check(
        !lab.cli(&wrong).status.success(),
        "mauvaise adresse acceptée",
    );
    checks.check(by_uid(&mut imap) == server, "l'aperçu a changé la boîte");
    let right = [
        "cleanup",
        "enable",
        &compte,
        "--keep-nothing",
        "--address",
        "essai@exemple.ch",
    ];
    eprintln!("{}", lab.cli_ok(&right));

    // Des passages tués à des moments quelconques, puis un passage au calme.
    let route = format!("/tenants/{tenant}/accounts/{account}/cleanup");
    let mut previous = count(&server);
    for wait in [40_u64, 150, 400, 900, 1700, 3000] {
        let (token, _) = lab.admin();
        let (status, body) = lab
            .api(&token)
            .status("POST", &format!("{route}/runs"), None);
        checks.check(
            status == 202 || status == 409,
            format!("passage : {status} {body}"),
        );
        std::thread::sleep(Duration::from_millis(wait));
        lab.kill();
        let left = count(&by_uid(&mut imap));
        eprintln!("coupure après {wait} ms : {} supprimés", previous - left);
        previous = left;
        lab.start();
    }
    let (token, _) = lab.admin();
    let started = Instant::now();
    let mut passes = 0;
    let last = loop {
        let out = lab.cli(&["cleanup", "run", &compte]);
        passes += 1;
        let state = lab.api(&token).get(&route);
        let run = &state["last_run"];
        if run["failure"].is_null() && run["remaining"] == 0 && run["removed"] == 0 {
            break state;
        }
        assert!(passes < 60, "{} : {state}", text(&out));
        checks.check(state["held"].is_null(), format!("suspendu : {state}"));
    };
    let after = by_uid(&mut imap);
    measure(
        "nettoyage",
        format!(
            "{} supprimés sur {}, le reste en {passes} passages et {:.1?}",
            count(&server) - count(&after),
            count(&server),
            started.elapsed()
        ),
    );
    eprintln!("GARDÉS : {}", last["last_run"]["kept"]);
    checks.check(count(&after) < count(&server) / 2, "presque rien supprimé");
    let inbox = names(FOLDERS[0].1);
    for uid in [3, 9, 27, 4, 10, 28] {
        checks.check(
            after[&inbox].contains_key(&uid),
            format!("UID {uid} supprimé"),
        );
    }
    for (folder, left) in &after {
        let same = left
            .iter()
            .all(|(uid, raw)| server[folder].get(uid) == Some(raw));
        checks.check(same, format!("contenu changé dans {folder:?}"));
    }
    for (wire, _) in FOLDERS {
        imap.run(&format!("EXAMINE \"{wire}\""));
        let marked = imap.run("UID SEARCH DELETED");
        let marked: Vec<&str> = marked
            .iter()
            .filter_map(|r| r.text.strip_prefix("* SEARCH"))
            .map(str::trim)
            .collect();
        let expected = if wire == "INBOX" { "4 10 28" } else { "" };
        checks.check(
            marked.concat() == expected,
            format!("drapeaux laissés dans {wire} : {marked:?}"),
        );
    }

    // La synchronisation suivante ne s'étonne de rien, l'archive a toujours tout.
    let api = lab.tenant_api(&token, &tenant);
    let run = api.sync(archive);
    checks.check(run["failure"].is_null(), format!("synchro d'après : {run}"));
    api.settle();
    let compare = |checks: &mut Checks, when: &str, got: &BTreeMap<_, Vec<Vec<u8>>>| {
        for (folder, wanted) in &server {
            let wanted: Vec<Vec<u8>> = wanted.values().cloned().collect();
            let found = got.get(folder).cloned().unwrap_or_default();
            same(
                checks,
                &format!("{when} {}", folder.join("/")),
                &wanted,
                &found,
            );
        }
    };
    compare(&mut checks, "archive", &api.folders(archive));
    api.verify(&mut checks, "après le nettoyage");
    // Raccourcir la conservation, puis supprimer l'archive : chacun demande le nombre exact.
    let last = format!("/archives/{archive}/deletion-check");
    let last = api.status("GET", &last, None).1["only_copies"].to_string();
    checks.check(last != "0", format!("dernières copies : {last}"));
    lab.cli_ok(&["retention", "set", "10"]);
    let refused = lab.cli(&["retention", "set", "0"]);
    checks.check(
        !refused.status.success() && text(&refused).contains(&last),
        format!("rétention raccourcie : {}", text(&refused)),
    );
    lab.cli_ok(&["retention", "set", "0", "--only-copies", &last]);
    let (status, body) = api.status(
        "DELETE",
        &format!("/archives/{archive}?confirm=Principale"),
        None,
    );
    checks.check(
        status == 409 && body["error"]["code"] == "only_copies",
        format!("dernières copies : {status} {body}"),
    );
    lab.stop();
    lab.doctor(&mut checks);

    // L'instance disparaît. Il ne reste que la sauvegarde d'avant le nettoyage, et la clé.
    let key = lab.home.join("cle");
    let exported = lab.command("admin", &["key", "export", "--data-dir", path(&lab.data)]);
    let exported = { exported }.output().unwrap();
    assert!(exported.status.success(), "{}", text(&exported));
    std::fs::write(&key, &exported.stdout).unwrap();
    std::fs::remove_dir_all(&lab.data).unwrap();
    let restored = [
        "backup",
        "restore",
        path(&copies),
        path(&lab.data),
        "--yes",
        "--key-file",
        path(&key),
    ];
    eprintln!("{}", lab.cli_ok(&restored));
    let master = lab.data.join("master.key");
    std::fs::rename(&key, &master).unwrap();
    std::fs::set_permissions(&master, std::fs::Permissions::from_mode(0o600)).unwrap();
    lab.start();
    let (token, _) = lab.admin();
    let api = lab.tenant_api(&token, &tenant);
    compare(&mut checks, "restauration", &api.folders(archive));
    let state = lab.api(&token).get(&route);
    checks.check(
        state["rules"].is_null() || state["held"]["kind"] == "restored",
        format!("nettoyage actif après restauration : {state}"),
    );
    lab.stop();
    lab.panics(&mut checks);
    checks.finish("9 nettoyage");
}

// ---------------------------------------------------------------- 10. garder trois mois

/// Un dossier du faux courrier : nom sur le fil, chemin décodé.
const OFFICE: [(&str, &[&str]); 5] = [
    ("INBOX", &["INBOX"]),
    ("Sent", &["Sent"]),
    ("Clients", &["Clients"]),
    ("Clients/&AMk-t&AOk-", &["Clients", "Été"]),
    ("Archives", &["Archives"]),
];

/// Un faux mail, et ce que la règle « garder trois mois » doit en faire, sans rien demander à Arcmail.
struct Letter {
    folder: usize,
    raw: Vec<u8>,
    leaves: bool,
}

/// Le faux courrier d'un bureau sur trois ans : textes accentués, pièces jointes, drapeaux, brouillons,
/// doublons, dates de part et d'autre de la limite. `first` : numéro du premier.
fn office(first: usize, count: usize, now: i64) -> Vec<(Letter, String, i64)> {
    const DAY: i64 = 86_400;
    const LIMIT: i64 = 92 * DAY;
    // Âges à la réception. Une heure de marge à la limite : l'essai dure quelques minutes.
    let ages = [
        60,
        DAY,
        12 * DAY,
        45 * DAY,
        89 * DAY,
        LIMIT - 3600,
        LIMIT + 3600,
        95 * DAY,
        130 * DAY,
        200 * DAY,
        400 * DAY,
        730 * DAY,
        1090 * DAY,
    ];
    let mut out: Vec<(Letter, String, i64)> = Vec::new();
    for n in first..first + count {
        let age = ages[n % ages.len()];
        let flags = match n {
            _ if n % 17 == 0 => "\\Seen \\Flagged",
            _ if n % 53 == 0 => "\\Draft",
            _ if n % 3 == 0 => "\\Seen",
            _ => "",
        };
        let stays = age < LIMIT || flags.contains("Flagged") || flags.contains("Draft");
        let mut raw = format!(
            "Message-ID: <bureau-{n}@exemple.ch>\r\nFrom: =?utf-8?Q?H=C3=A9l=C3=A8ne_{n}?= \
             <h{n}@exemple.ch>\r\nTo: essai@exemple.ch\r\nSubject: =?utf-8?Q?Dossier_{n}_r=C3=A9gl=C3=A9?=\r\n\
             Date: {}\r\nMIME-Version: 1.0\r\n",
            httpdate(now - age)
        );
        let body = format!("Bonjour,\r\n\r\nLe reçu repere{n}x est réglé.\r\n");
        if n % 4 == 0 {
            let line = "QXJjbWFpbCwgcGnDqGNlIGpvaW50ZSBkJ2Vzc2FpLCBsaWduZSBkZSBjb250ZW51Lg==\r\n";
            raw.push_str(&format!(
                "Content-Type: multipart/mixed; boundary=b{n}\r\n\r\n--b{n}\r\n\
                 Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n\
                 {body}\r\n--b{n}\r\nContent-Type: application/octet-stream; name=p{n}.bin\r\n\
                 Content-Disposition: attachment; filename=p{n}.bin\r\n\
                 Content-Transfer-Encoding: base64\r\n\r\n{}--b{n}--\r\n",
                line.repeat(50 + (n % 40) * 40)
            ));
        } else {
            raw.push_str(&format!(
                "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}"
            ));
        }
        let letter = |folder: usize| Letter {
            folder,
            raw: raw.clone().into_bytes(),
            leaves: !stays,
        };
        let folder = n % OFFICE.len();
        out.push((letter(folder), flags.into(), now - age));
        // Le même mail rangé aussi ailleurs.
        if n % 29 == 0 {
            out.push((letter((folder + 1) % OFFICE.len()), flags.into(), now - age));
        }
    }
    out
}

/// `15-Jan-2026 08:00:00 +0000`, et la même date pour un en-tête.
fn imapdate(at: i64) -> String {
    let at = jiff::Timestamp::from_second(at).unwrap();
    at.strftime("%d-%b-%Y %H:%M:%S +0000").to_string()
}

fn httpdate(at: i64) -> String {
    let at = jiff::Timestamp::from_second(at).unwrap();
    at.strftime("%a, %d %b %Y %H:%M:%S +0000").to_string()
}

fn unix_now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    i64::try_from(now.as_secs()).unwrap()
}

/// Dossier par dossier, ce que le serveur mail contient.
fn office_folders(imap: &mut Imap) -> Vec<Vec<Vec<u8>>> {
    OFFICE
        .iter()
        .map(|(wire, _)| imap.fetch(wire).into_iter().map(|m| m.1).collect())
        .collect()
}

/// L'archive vieillit de deux jours, serveur arrêté : personne n'attend 24 heures ici.
fn age_archive(lab: &Lab, tenant: &str) {
    let base = lab.data.join("tenants").join(tenant).join("meta.sqlite");
    let code = "import sqlite3, sys\nc = sqlite3.connect(sys.argv[1])\n\
         c.execute('UPDATE instances SET archived_at = archived_at - 172800')\nc.commit()\nc.close()";
    let out = Command::new("python3")
        .args(["-I", "-c", code])
        .arg(&base)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
}

/// L'usage courant : la boîte déborde, on archive, le serveur ne garde que trois mois. Ce qui part et
/// ce qui reste est comparé, octet pour octet, à ce que la règle annonce.
fn keep_three_months(name: &'static str, web: u16, port: u16, user: &str) {
    let mut checks = Checks::default();
    let mut imap = Imap::on(port, user);
    for (wire, _) in OFFICE {
        let known = imap.run(&format!("LIST \"\" \"{wire}\""));
        if !known.iter().any(|r| r.text.starts_with("* LIST")) {
            imap.run(&format!("CREATE \"{wire}\""));
        }
    }
    let mut letters: Vec<Letter> = Vec::new();
    let send = |imap: &mut Imap, letters: &mut Vec<Letter>, first, count| {
        for (letter, flags, at) in office(first, count, unix_now()) {
            imap.append_at(OFFICE[letter.folder].0, &flags, &imapdate(at), &letter.raw);
            letters.push(letter);
        }
    };
    send(&mut imap, &mut letters, 0, 780);
    let wanted = |letters: &[Letter], folder: usize, all: bool| -> Vec<Vec<u8>> {
        letters
            .iter()
            .filter(|l| l.folder == folder && (all || !l.leaves))
            .map(|l| l.raw.clone())
            .collect()
    };
    let leaving = |letters: &[Letter]| letters.iter().filter(|l| l.leaves).count();
    // Ce que ce serveur rend est bien ce qu'on lui a donné : sinon l'essai ne prouve rien.
    let server = office_folders(&mut imap);
    for (at, got) in server.iter().enumerate() {
        same(
            &mut checks,
            &format!("dépôt {}", OFFICE[at].0),
            &wanted(&letters, at, true),
            got,
        );
    }

    let mut lab = Lab::new(name, web);
    lab.start();
    let (token, tenant) = lab.admin();
    let api = lab.tenant_api(&token, &tenant);
    let account = json!({
        "name": "Bureau", "address": "essai@exemple.ch", "password": "test",
        "server": { "host": "127.0.0.1", "port": port, "tls": "none", "username": user },
    });
    let account = api.post("/accounts", &account)["id"].as_i64().unwrap();
    let archive = api.archive(account, "Principale");
    let run = api.sync(archive);
    checks.check(run["failure"].is_null(), format!("synchro : {run}"));
    api.settle();
    lab.stop();
    age_archive(&lab, &tenant);

    let copies = lab.home.join("sauvegardes");
    std::fs::create_dir_all(&copies).unwrap();
    lab.start();
    let (token, _) = lab.admin();
    let instance = lab.api(&token);
    let mut settings = instance.get("/maintenance/settings");
    settings["backup"]["destination"] = json!(path(&copies));
    instance.ok("PUT", "/maintenance/settings", Some(&settings));
    backup(&instance);

    let compte = account.to_string();
    let route = format!("/tenants/{tenant}/accounts/{account}/cleanup");
    lab.cli_ok(&["cleanup", "preview", &compte, "--keep-months", "3"]);
    let preview = instance.get(&route)["preview"].clone();
    checks.check(
        preview["count"].as_u64() == u64::try_from(leaving(&letters)).ok(),
        format!("aperçu : {} attendus, {preview}", leaving(&letters)),
    );
    checks.check(
        office_folders(&mut imap) == server,
        "l'aperçu a changé la boîte",
    );
    let enable = [
        "cleanup",
        "enable",
        &compte,
        "--keep-months",
        "3",
        "--address",
        "essai@exemple.ch",
    ];
    lab.cli_ok(&enable);

    let clean = |lab: &Lab, checks: &mut Checks| {
        for _ in 0..20 {
            let out = lab.cli(&["cleanup", "run", &compte]);
            let state = lab.api(&token_of(lab)).get(&route);
            let run = &state["last_run"];
            checks.check(state["held"].is_null(), format!("suspendu : {state}"));
            checks.check(
                run["failure"].is_null(),
                format!("passage : {}", text(&out)),
            );
            if run["remaining"] == 0 && run["removed"] == 0 {
                return run["kept"].clone();
            }
        }
        panic!("nettoyage sans fin");
    };
    let exact = |checks: &mut Checks, when: &str, imap: &mut Imap, letters: &[Letter]| {
        for (at, got) in office_folders(imap).iter().enumerate() {
            let what = format!("{when} {}", OFFICE[at].0);
            same(checks, &what, &wanted(letters, at, false), got);
        }
    };
    let started = Instant::now();
    let kept = clean(&lab, &mut checks);
    exact(&mut checks, "serveur après nettoyage", &mut imap, &letters);
    measure(
        &format!("{name} nettoyage"),
        format!(
            "{} supprimés sur {} en {:.1?}, gardés {kept}",
            leaving(&letters),
            letters.len(),
            started.elapsed()
        ),
    );

    // La vie continue : du courrier neuf, et d'anciens mails reposés dans la boîte.
    let before = letters.len();
    send(&mut imap, &mut letters, 5000, 65);
    let (token, _) = lab.admin();
    let run = lab.tenant_api(&token, &tenant).sync(archive);
    checks.check(
        run["failure"].is_null(),
        format!("synchro suivante : {run}"),
    );
    clean(&lab, &mut checks);
    let left: usize = office_folders(&mut imap).iter().map(Vec::len).sum();
    let settled = letters[..before].iter().filter(|l| !l.leaves).count();
    checks.check(
        left == settled + letters.len() - before,
        format!("un mail archivé à l'instant est parti : {left}"),
    );
    lab.tenant_api(&token, &tenant).settle();
    lab.stop();
    age_archive(&lab, &tenant);
    lab.start();
    let (token, _) = lab.admin();
    backup(&lab.api(&token));
    clean(&lab, &mut checks);
    exact(
        &mut checks,
        "serveur au second nettoyage",
        &mut imap,
        &letters,
    );

    // Tout est dans l'archive, à l'octet près, et se retrouve.
    let api = lab.tenant_api(&token, &tenant);
    let run = api.sync(archive);
    checks.check(
        run["failure"].is_null(),
        format!("dernière synchro : {run}"),
    );
    api.settle();
    let stored = api.folders(archive);
    for (at, (wire, decoded)) in OFFICE.iter().enumerate() {
        let got = stored.get(&names(decoded)).cloned().unwrap_or_default();
        same(
            &mut checks,
            &format!("archive {wire}"),
            &wanted(&letters, at, true),
            &got,
        );
    }
    for n in [10, 11, 25, 5014] {
        let (found, _) = api.search(json!({ "text": format!("repere{n}x") }));
        checks.check(found.len() == 1, format!("repere{n}x : {found:?}"));
        let Some(id) = found.first() else { continue };
        let message = api.get(&format!("/messages/{id}"));
        checks.check(
            message.to_string().contains("removed_from_server\":\"2"),
            format!("date de retrait absente : {message}"),
        );
    }
    api.verify(&mut checks, "à la fin");
    lab.stop();
    lab.doctor(&mut checks);
    lab.panics(&mut checks);
    checks.finish(name);
}

fn token_of(lab: &Lab) -> String {
    lab.admin().0
}

/// Dovecot qui n'annonce que ce qu'annonce un MDaemon.
#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s10a_trois_mois_comme_mdaemon() {
    if enabled() {
        keep_three_months("s10a", 21461, 21540, &user("mois"));
    }
}

/// Un serveur d'une autre famille.
#[test]
#[ignore = "bout en bout : dev/e2e"]
fn s10b_trois_mois_cyrus() {
    if enabled() {
        keep_three_months("s10b", 21462, 21541, "user1");
    }
}
