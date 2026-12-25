//! Test de charge : un seul client, jusqu'à 30 millions de messages.
//!
//! ```text
//! env ARCMAIL_LOAD_MESSAGES=30000000 cargo test -p arcmail-meta --release \
//!     load:: -- --ignored --nocapture
//! ```
//!
//! La base est générée par lots déterministes : relancer la même commande reprend au dernier lot
//! validé (le rejouer ne change rien), ou refait les mesures de lecture si tout est terminé. Résultats ajoutés à `mesures.txt` dans le dossier de travail.
//! Variables : `ARCMAIL_LOAD_DIR` (défaut `/target/arcmail-load-<n>`), `ARCMAIL_LOAD_MAX_GB` (60),
//! `ARCMAIL_LOAD_MIN_FREE_GB` (80).

use super::*;
use crate::{ArchiveState, Cursor, NewFailure, RetentionPolicy, Scope};
use arcmail_core::{Address, Checkpoint, InstanceId};
use std::{
    collections::HashSet,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const BATCH: u64 = 1000;
const ARCHIVES: u64 = 12;
const ACCOUNTS: u64 = 6;
const FOLDERS: u64 = 25;
const BIG_THREAD: &str = "<rapport-quotidien@example.ch>";

mod disk;

struct Load {
    total: u64,
    dir: PathBuf,
    max_bytes: u64,
    min_free: u64,
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |v| v.parse().expect(name))
}

/// Mélange déterministe (splitmix64).
fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// L'archive 0 reçoit un lot sur six, les autres se partagent le reste.
fn archive_of(batch: u64) -> u64 {
    if batch.is_multiple_of(6) {
        0
    } else {
        1 + batch % (ARCHIVES - 1)
    }
}

/// Peu de gros dossiers, beaucoup de petits.
fn folder_of(batch: u64) -> u64 {
    (mix(batch) % FOLDERS) * (mix(batch ^ 0x55) % FOLDERS) / FOLDERS
}

fn folder_path(n: u64) -> FolderPath {
    let parts = match n {
        0 => vec!["INBOX".to_string()],
        1 => vec!["Sent".to_string()],
        2..=13 => vec!["Clients".to_string(), format!("Client {n:02}")],
        _ => vec!["Projets".to_string(), format!("{}", 2000 + n)],
    };
    FolderPath(parts)
}

/// Un message sur douze environ est la copie d'un message du lot précédent, donc d'une autre
/// archive (destinataires multiples).
fn source_of(mut g: u64) -> u64 {
    while g >= BATCH && g.is_multiple_of(10) && archive_of(g / BATCH) != 0 {
        g -= BATCH;
    }
    g
}

/// Racine d'une conversation de trois messages : aléatoire, comme un vrai Message-ID.
fn thread_root(g: u64) -> String {
    format!("<{:016x}.fil@mail.example.ch>", mix(!(g / 3)))
}

/// Compteur du noyau pour ce processus, depuis son démarrage.
fn io(name: &str) -> u64 {
    std::fs::read_to_string("/proc/self/io")
        .expect("/proc/self/io")
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(": "))
        .and_then(|n| n.parse().ok())
        .expect("compteur")
}

/// Octets envoyés au disque.
fn written() -> u64 {
    io("write_bytes")
}

fn address(n: u64) -> Address {
    Address {
        name: Some(format!("Prénom Nom {n}")),
        address: format!("personne{n}@entreprise-{}.ch", n % 400),
    }
}

impl Load {
    fn db_path(&self) -> PathBuf {
        self.dir.join("meta.sqlite")
    }

    fn date_of(&self, g: u64) -> Timestamp {
        let start = date(2012, 1, 1);
        let span = u64::try_from(NOW - start - 30 * 86_400).unwrap();
        let step = u128::from(g % self.total) * u128::from(span) / u128::from(self.total);
        start + i64::try_from(step).unwrap() + i64::try_from(mix(g) % (3 * 86_400)).unwrap()
    }

    fn size(&self) -> u64 {
        ["meta.sqlite", "meta.sqlite-wal", "copie.sqlite"]
            .iter()
            .filter_map(|n| std::fs::metadata(self.dir.join(n)).ok())
            .map(|m| m.len())
            .sum()
    }

    fn free(&self) -> u64 {
        let out = Command::new("df")
            .args(["-B1", "--output=avail"])
            .arg(&self.dir)
            .output()
            .expect("df");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .nth(1)
            .and_then(|l| l.trim().parse().ok())
            .expect("sortie de df")
    }

    /// Arrêt net avant de gêner la machine ; la progression est conservée.
    fn guard(&self) {
        let (size, free) = (self.size(), self.free());
        assert!(
            size <= self.max_bytes && free >= self.min_free,
            "arrêt : base {size} octets (maximum {}), libre {free} (minimum {})",
            self.max_bytes,
            self.min_free
        );
    }

    fn report(&self, line: &str) {
        println!("{line}");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("mesures.txt"))
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }

    fn open(&self) -> (MetaDb, Vec<ArchiveId>) {
        std::fs::create_dir_all(&self.dir).unwrap();
        let tenant_file = self.dir.join("tenant");
        let tenant: TenantId = match std::fs::read_to_string(&tenant_file) {
            Ok(s) => s.parse().unwrap(),
            Err(_) => {
                let t = TenantId::generate();
                std::fs::write(&tenant_file, t.to_string()).unwrap();
                t
            }
        };
        let db = MetaDb::open(self.db_path(), tenant).unwrap();
        if db.accounts().unwrap().is_empty() {
            for a in 0..ACCOUNTS {
                db.create_account(&account(&format!("compte{a}")), NOW, &[])
                    .unwrap();
            }
        }
        let accounts = db.accounts().unwrap();
        // Les identifiants d'archives suivent l'ordre de création : 1 à 12.
        for n in 0..ARCHIVES {
            let id = ArchiveId(i64::try_from(n + 1).unwrap());
            if db.archive(id).is_err() {
                let new = NewArchive {
                    name: format!("archive{n}"),
                    ..NewArchive::default()
                };
                let owner = accounts[usize::try_from(n % ACCOUNTS).unwrap()].id;
                assert_eq!(db.create_archive(owner, &new, NOW, &[]).unwrap(), id);
            }
        }
        let archives = (1..=ARCHIVES)
            .map(|n| ArchiveId(i64::try_from(n).unwrap()))
            .collect();
        (db, archives)
    }

    /// Lot numéro `n`, comme le moteur le présenterait.
    fn batch(&self, db: &MetaDb, n: u64, archive: ArchiveId) -> IngestBatch {
        let pack = PackId(uuid::Uuid::from_u128(u128::from(n) + 1));
        let sources: Vec<u64> = (n * BATCH..(n + 1) * BATCH).map(source_of).collect();
        let raw: Vec<BlobHash> = sources
            .iter()
            .map(|g| BlobHash::of(format!("m{g}").as_bytes()))
            .collect();
        let known: HashSet<BlobHash> = db.known_messages(&raw).unwrap();
        let mut blobs = Vec::new();
        let mut seen = HashSet::new();
        let mut add = |content: String, kind, size: u64| {
            let hash = BlobHash::of(content.as_bytes());
            if seen.insert(hash) {
                blobs.push(NewBlob {
                    hash,
                    kind,
                    size,
                    stored_size: size / 3 + 40,
                    location: BlobLocation {
                        pack,
                        block_offset: u64::try_from(blobs.len() / 64).unwrap() * 100_000,
                        entry: u32::try_from(blobs.len() % 64).unwrap(),
                    },
                });
            }
            hash
        };
        let messages: Vec<NewMessage> = sources
            .iter()
            .zip(&raw)
            .enumerate()
            .map(|(i, (&g, &raw_hash))| {
                let i = u64::try_from(i).unwrap();
                let h = mix(g);
                let content = if known.contains(&raw_hash) {
                    MessageContent::Known
                } else {
                    let mut parts = Vec::new();
                    let mut names = Vec::new();
                    if g % 10 < 3 {
                        names.push(format!("pj-{g}-0"));
                        if g.is_multiple_of(3) {
                            names.push(format!("pj-{g}-1"));
                        }
                    }
                    if g.is_multiple_of(20) {
                        names.push(format!("logo-{}", g % 200));
                    }
                    let mut refs = Vec::new();
                    for (ordinal, name) in (0..).zip(names) {
                        let size = 20_000 + mix(h ^ u64::from(ordinal)) % 500_000;
                        let hash = add(name, BlobKind::Part, size);
                        refs.push(hash);
                        parts.push(PartInfo {
                            ordinal,
                            kind: PartKind::Attachment,
                            filename: Some(format!("Facture {g} - annexe {ordinal}.pdf")),
                            content_type: "application/pdf".into(),
                            content_id: None,
                            size,
                            hash,
                        });
                    }
                    let recipe = add(format!("recette m{g}"), BlobKind::Recipe, 4_000 + h % 8_000);
                    let thread_key = if g.is_multiple_of(50) {
                        BIG_THREAD.to_string()
                    } else if g.is_multiple_of(97) {
                        String::new()
                    } else {
                        thread_root(g)
                    };
                    MessageContent::New(NewContent {
                        recipe_hash: recipe,
                        raw_size: 5_000 + h % 200_000,
                        blob_refs: refs,
                        info: MessageInfo {
                            message_id: Some(format!("<{g}.{:x}@mail.example.ch>", h >> 32)),
                            in_reply_to: (g % 3 != 0).then(|| thread_root(g)),
                            references: (g % 3 != 0).then(|| thread_root(g)).into_iter().collect(),
                            thread_key,
                            subject: format!(
                                "Re: Offre {} - rénovation du bâtiment communal, lot {}",
                                g / 3,
                                h % 40
                            ),
                            from: vec![address(h % 5000)],
                            to: (0..=h % 3).map(|k| address(mix(h ^ k) % 5000)).collect(),
                            date: Some(self.date_of(g)),
                            parts,
                            ..MessageInfo::default()
                        },
                    })
                };
                NewMessage {
                    raw_hash,
                    content,
                    origin: imap(1, u32::try_from(n * BATCH + i + 1).unwrap()),
                    internal_date: Some(self.date_of(g)),
                    flags: vec!["\\Seen".into()],
                }
            })
            .collect();
        IngestBatch {
            resumed: false,
            archive,
            folder: folder_path(folder_of(n)),
            now: NOW,
            packs: vec![PackUpdate {
                id: pack,
                archive,
                size: blobs.iter().map(|b| b.stored_size).sum(),
                sealed: true,
                file_hash: Some(file_hash(pack)),
                compression: "zstd-19".into(),
            }],
            blobs,
            messages,
            skipped: Vec::new(),
            failures: if n.is_multiple_of(97) {
                vec![NewFailure {
                    archived: false,
                    origin: imap(1, u32::MAX - u32::try_from(n).unwrap()),
                    reason: "message illisible".into(),
                }]
            } else {
                Vec::new()
            },
            checkpoint: Some(Checkpoint {
                uid_validity: 1,
                last_uid: u32::try_from((n + 1) * BATCH).unwrap(),
            }),
            events: vec![crate::NewEvent {
                kind: "ingest".into(),
                payload: format!("{{\"lot\":{n}}}"),
                at: NOW,
            }],
        }
    }

    /// Ce que fait le moteur après un lot : livrer le journal et l'index.
    fn drain(db: &MetaDb) {
        if let Some(last) = db.pending_events(100).unwrap().last() {
            db.ack_events(last.id).unwrap();
        }
        loop {
            let items = db.pending_index(2000).unwrap();
            if items.is_empty() {
                return;
            }
            db.ack_index(&items).unwrap();
        }
    }

    fn generate(&self, db: &MetaDb, archives: &[ArchiveId]) {
        let progress = self.dir.join("progress");
        let done: u64 = std::fs::read_to_string(&progress)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let batches = self.total / BATCH;
        // Une tranche : un sixième du total, soit 5 millions sur 30.
        let slice = (batches / 6).max(1);
        let mut start = Instant::now();
        let mut before = written();
        let mut counted = 0;
        for n in done..batches {
            if n.is_multiple_of(50) {
                self.guard();
            }
            let archive = archives[usize::try_from(archive_of(n)).unwrap()];
            let batch = self.batch(db, n, archive);
            db.ingest_batch(&batch).unwrap();
            Self::drain(db);
            std::fs::write(&progress, (n + 1).to_string()).unwrap();
            counted += BATCH;
            if (n + 1) % slice == 0 || n + 1 == batches {
                let secs = start.elapsed().as_secs_f64();
                self.report(&format!(
                    "ingestion : {} messages, tranche à {:.0} msg/s (génération comprise), \
                     {:.1} Ko écrits par message, base {} Mo",
                    (n + 1) * BATCH,
                    counted as f64 / secs,
                    (written() - before) as f64 / counted as f64 / 1000.0,
                    self.size() / 1_000_000
                ));
                start = Instant::now();
                before = written();
                counted = 0;
            }
        }
    }

    /// Temps à froid (base rouverte, cache du système vidé), répété parce que le disque est partagé,
    /// puis médiane à chaud. Le nombre de lectures, lui, ne dépend pas de la machine.
    fn measure(&self, mut db: MetaDb, name: &str, f: impl Fn(&MetaDb)) -> MetaDb {
        let tenant = db.tenant();
        let mut cold = Vec::new();
        let mut reads = 0;
        for _ in 0..9 {
            drop(db);
            // Sans droits particuliers : demande au noyau d'oublier les pages des fichiers.
            for file in ["meta.sqlite", "meta.sqlite-wal"] {
                let path = self.dir.join(file);
                if path.exists() {
                    let status = Command::new("dd")
                        .arg(format!("if={}", path.display()))
                        .args(["iflag=nocache", "count=0", "status=none"])
                        .status()
                        .expect("dd");
                    assert!(status.success());
                }
            }
            db = MetaDb::open(self.db_path(), tenant).unwrap();
            let (start, before) = (Instant::now(), io("syscr"));
            f(&db);
            cold.push(start.elapsed());
            reads = io("syscr") - before;
        }
        cold.sort();
        let mut hot: Vec<Duration> = (0..21)
            .map(|_| {
                let start = Instant::now();
                f(&db);
                start.elapsed()
            })
            .collect();
        hot.sort();
        self.report(&format!(
            "{name} : froid {:?} (de {:?} à {:?}, {reads} lectures), chaud {:?}",
            cold[4], cold[0], cold[8], hot[10]
        ));
        db
    }

    fn reads(&self, db: MetaDb, big: ArchiveId) -> MetaDb {
        let page = |db: &MetaDb, scope: &Scope, after| {
            let page = db.list_messages(scope, after, 50).unwrap();
            assert!(!page.items.is_empty());
        };
        let archive = Scope::Archive(big);
        let mut db = self.measure(db, "liste archive, première page", |db| {
            page(db, &archive, None);
        });
        let middle = Cursor {
            date: self.date_of(self.total / 2),
            instance: InstanceId(i64::MAX),
        };
        db = self.measure(db, "liste archive, page au milieu", |db| {
            page(db, &archive, Some(middle));
        });
        let folder = Scope::Folder(db.folders(big).unwrap()[0].id);
        db = self.measure(db, "liste dossier", |db| page(db, &folder, None));
        let thread = Scope::Thread {
            archive: big,
            thread_key: BIG_THREAD.into(),
        };
        db = self.measure(db, "liste grosse conversation", |db| {
            page(db, &thread, None)
        });
        let first = db.list_messages(&archive, Some(middle), 50).unwrap().items;
        let small = first
            .iter()
            .find_map(|m| {
                let key = db.message(m.message).unwrap()?.info.thread_key;
                (key != BIG_THREAD && !key.is_empty()).then_some(key)
            })
            .expect("conversation ordinaire");
        let small = Scope::Thread {
            archive: big,
            thread_key: small,
        };
        db = self.measure(db, "liste petite conversation", |db| page(db, &small, None));
        let ids: Vec<_> = first.iter().map(|m| m.message).collect();
        db = self.measure(db, "détail de 50 messages", |db| {
            for id in &ids {
                assert!(db.message(*id).unwrap().is_some());
            }
        });
        db = self.measure(db, "statistiques d'archive", |db| {
            db.archive_stats(big).unwrap();
        });
        self.measure(db, "statistiques du client", |db| {
            db.client_stats().unwrap();
        })
    }

    fn whole_base(&self, db: &MetaDb) {
        // Demandé une seconde après le début : en plein contrôle interne de SQLite.
        let start = Instant::now();
        let stopped = db.check_integrity_while(|| start.elapsed() < Duration::from_secs(1));
        let late = start.elapsed().saturating_sub(Duration::from_secs(1));
        assert_eq!(stopped.unwrap(), None);
        self.report(&format!("arrêt du contrôle : {late:?} après la demande"));
        assert!(late < Duration::from_secs(5));
        let start = Instant::now();
        assert_eq!(db.check_integrity().unwrap(), Vec::<String>::new());
        self.report(&format!("check_integrity : {:?}", start.elapsed()));
        let size = self.size();
        if size * 2 > self.max_bytes || self.free() < self.min_free + size {
            self.report(&format!(
                "sauvegarde : non mesurée, la copie de {} Mo dépasserait les limites",
                size / 1_000_000
            ));
            return;
        }
        let copy = self.dir.join("copie.sqlite");
        let _ = std::fs::remove_file(&copy);
        let start = Instant::now();
        db.backup_to(&copy).unwrap();
        self.report(&format!("sauvegarde : {:?}", start.elapsed()));
        std::fs::remove_file(&copy).unwrap();
    }

    fn delete_big_archive(&self, db: &MetaDb, big: ArchiveId) {
        let policy = |years| {
            let p = RetentionPolicy {
                years,
                fiscal_end_month: 12,
            };
            db.set_retention_policy(p, 0, &[]).unwrap();
        };
        policy(10);
        let start = Instant::now();
        let check = db.deletion_check(big, NOW).unwrap();
        self.report(&format!(
            "contrôle avec rétention : {:?} ({} présences, {} bloquées)",
            start.elapsed(),
            check.total,
            check.blocked
        ));
        let start = Instant::now();
        assert!(db.mark_archive_deleted(big, 0, NOW, &[]).is_err());
        self.report(&format!("marquage refusé : {:?}", start.elapsed()));
        policy(0);
        let start = Instant::now();
        assert!(db.deletion_check(big, NOW).unwrap().allowed());
        self.report(&format!("contrôle sans rétention : {:?}", start.elapsed()));
        let start = Instant::now();
        db.mark_archive_deleted(big, 0, NOW, &[]).unwrap();
        let mark = start.elapsed();
        self.report(&format!("marquage : {mark:?}"));
        assert!(mark < Duration::from_millis(50));
    }

    /// Par lots de 50 messages, comme la synchronisation IMAP : trois validations par lot.
    fn small_batches(&self, db: &MetaDb, target: ArchiveId) {
        let first = self.total / BATCH + 100_000;
        let lots: Vec<_> = (first..first + 20)
            .map(|n| self.batch(db, n, target))
            .collect();
        let (start, before) = (Instant::now(), written());
        for lot in &lots {
            self.ingest_by(db, lot, 50);
        }
        let messages = (20 * BATCH) as f64;
        self.report(&format!(
            "ingestion par lots de 50 : {:.0} msg/s, {:.1} Ko écrits par message",
            messages / start.elapsed().as_secs_f64(),
            (written() - before) as f64 / messages / 1000.0
        ));
    }

    fn ingest_by(&self, db: &MetaDb, lot: &IngestBatch, size: usize) {
        for messages in lot.messages.chunks(size) {
            db.ingest_batch(&IngestBatch {
                messages: messages.to_vec(),
                ..lot.clone()
            })
            .unwrap();
            Self::drain(db);
        }
    }

    /// Une archive doit disparaître tout de suite, même en pleine ingestion (par lots de `size`,
    /// ou sans ingestion pour témoin). L'attente du verrou dépend du code, le reste du disque :
    /// deux validations synchronisées.
    fn delete_while_ingesting(&self, db: &MetaDb, target: ArchiveId, size: Option<usize>) {
        let owner = db.accounts().unwrap()[0].id;
        let done = AtomicBool::new(false);
        let first = self.total / BATCH + 200_000 + size.unwrap_or(0) as u64 * 1000;
        let (mut waits, mut totals, lots) = std::thread::scope(|s| {
            let ingest = s.spawn(|| {
                let Some(size) = size else { return 0 };
                let mut n = first;
                while !done.load(Ordering::Relaxed) {
                    self.guard();
                    self.ingest_by(db, &self.batch(db, n, target), size);
                    n += 1;
                }
                n - first
            });
            let (mut waits, mut totals) = (Vec::new(), Vec::new());
            for i in 0..100 {
                let new = NewArchive {
                    name: format!("éphémère {i}"),
                    ..NewArchive::default()
                };
                let archive = db.create_archive(owner, &new, NOW, &[]).unwrap();
                std::thread::sleep(Duration::from_millis(100 + mix(i) % 200));
                let start = Instant::now();
                {
                    let _urgent = crate::Urgent::new(&db.urgent);
                    let _writer = crate::lock(&db.writer);
                    waits.push(start.elapsed());
                }
                std::thread::sleep(Duration::from_millis(100 + mix(i + 100) % 200));
                // Les deux écritures que fait le moteur.
                let start = Instant::now();
                db.start_job("purge", Some(archive), "{}", NOW).unwrap();
                db.mark_archive_deleted(archive, 0, NOW, &[]).unwrap();
                totals.push(start.elapsed());
            }
            done.store(true, Ordering::Relaxed);
            (waits, totals, ingest.join().unwrap())
        });
        waits.sort();
        totals.sort();
        self.report(&format!(
            "suppression pendant une ingestion par lots de {} ({lots} milliers de messages) : \
             attente du verrou médiane {:?}, p95 {:?}, maximum {:?} ; en tout {:?}, {:?}, {:?}",
            size.unwrap_or(0),
            waits[50],
            waits[95],
            waits[99],
            totals[50],
            totals[95],
            totals[99]
        ));
    }

    /// La purge et l'ingestion se disputent le verrou d'écriture, comme en service.
    fn purge_while_ingesting(&self, db: &MetaDb, archives: &[ArchiveId]) {
        let done = AtomicBool::new(false);
        let target = archives[1];
        let (purge, slowest_step, mut latencies) = std::thread::scope(|s| {
            let ingest = s.spawn(|| {
                let mut latencies = Vec::new();
                let mut n = self.total / BATCH;
                while !done.load(Ordering::Relaxed) {
                    self.guard();
                    let batch = self.batch(db, n, target);
                    let start = Instant::now();
                    match db.ingest_batch(&batch) {
                        Ok(_) => latencies.push(start.elapsed()),
                        // Purgé entre la requête et le lot : on le reconstruit, comme le moteur.
                        Err(Error::MissingMessage(_) | Error::MissingBlob(_)) => continue,
                        Err(e) => panic!("ingestion : {e}"),
                    }
                    Self::drain(db);
                    n += 1;
                }
                latencies
            });
            let start = Instant::now();
            let mut slowest = Duration::ZERO;
            loop {
                let step = Instant::now();
                let report = db.purge_step(2000, &[]).unwrap();
                slowest = slowest.max(step.elapsed());
                Self::drain(db);
                if report.done {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let purge = start.elapsed();
            done.store(true, Ordering::Relaxed);
            (purge, slowest, ingest.join().unwrap())
        });
        latencies.sort();
        let at = |percent: usize| {
            latencies
                .get((latencies.len().saturating_sub(1)) * percent / 100)
                .copied()
                .unwrap_or_default()
        };
        self.report(&format!(
            "purge : {purge:?}, étape la plus longue {slowest_step:?} ; pendant ce temps {} lots \
             de {BATCH} ingérés, médiane {:?}, p99 {:?}, maximum {:?}",
            latencies.len(),
            at(50),
            at(99),
            at(100)
        ));
    }
}

#[test]
#[ignore = "charge : jusqu'à 30 millions de messages, voir l'en-tête du fichier"]
fn one_client_at_scale() {
    let total = env("ARCMAIL_LOAD_MESSAGES", 300_000);
    assert!(total >= 12 * BATCH, "au moins 12 000 messages");
    let dir = std::env::var_os("ARCMAIL_LOAD_DIR").map_or_else(
        || {
            let target = Path::new("/target");
            let base = if target.is_dir() {
                target.to_path_buf()
            } else {
                std::env::temp_dir()
            };
            base.join(format!("arcmail-load-{total}"))
        },
        PathBuf::from,
    );
    let load = Load {
        total: total / BATCH * BATCH,
        dir,
        max_bytes: env("ARCMAIL_LOAD_MAX_GB", 60) * 1_000_000_000,
        min_free: env("ARCMAIL_LOAD_MIN_FREE_GB", 80) * 1_000_000_000,
    };
    let (db, archives) = load.open();
    let big = archives[0];
    let state = db.archive(big).unwrap().state;
    if state.is_visible() {
        load.generate(&db, &archives);
        load.report(&format!(
            "fichier : {} Mo pour {} messages",
            load.size() / 1_000_000,
            load.total
        ));
        let db = load.reads(db, big);
        load.whole_base(&db);
        load.small_batches(&db, archives[2]);
        for size in [None, Some(50), Some(1000)] {
            load.delete_while_ingesting(&db, archives[2], size);
        }
        load.delete_big_archive(&db, big);
        load.purge_while_ingesting(&db, &archives);
    } else if state == ArchiveState::Deleting {
        load.purge_while_ingesting(&db, &archives);
    } else {
        // Base terminée : refait les mesures qui n'ont pas besoin de la régénérer.
        let db = load.reads(db, archives[1]);
        for size in [None, Some(50), Some(1000)] {
            load.delete_while_ingesting(&db, archives[2], size);
        }
    }
    let (db, _) = load.open();
    assert_eq!(db.check_integrity().unwrap(), Vec::<String>::new());
    load.report("terminé, base cohérente");
}
