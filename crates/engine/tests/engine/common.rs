//! Un moteur de test : horloge réglable, mots de passe bon marché, petits packs.

use crate::builder::{Attachment as Joined, MessageBuilder};
use arcmail_control::{Access, MasterKeySource, NewUser, PasswordParams, Role, SettingsPatch};
use arcmail_core::{
    AccountId, ArchiveId, BlobHash, FolderPath, IncomingMessage, IngestOutcome, IngestSink,
    MessageId, Origin, SinkError, TenantId,
};
use arcmail_engine::*;
use arcmail_extract::{ExtractWorker, Limits, WORKER_ARG};
use arcmail_meta::MetaDb;
use arcmail_search::IndexOptions;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
};
use tempfile::TempDir;

/// 1er décembre 2026.
pub const NOW: i64 = 1_796_083_200;
pub const PASSWORD: &str = "mot de passe de test";

#[derive(Clone)]
pub struct Clock(pub Arc<AtomicI64>, Arc<AtomicI64>);

impl Clock {
    pub fn new() -> Self {
        Self(Arc::new(AtomicI64::new(NOW)), Arc::default())
    }
    /// Le temps passe, en marche ou en veille. Négatif : l'horloge est reculée.
    pub fn advance(&self, seconds: i64) {
        self.jump(seconds);
        self.1.fetch_add(seconds.max(0), Ordering::SeqCst);
    }
    /// Machine éteinte, ou horloge avancée : le temps de marche n'en sait rien.
    pub fn jump(&self, seconds: i64) {
        self.0.fetch_add(seconds, Ordering::SeqCst);
    }
}

pub fn worker(args: &[&str]) -> ExtractWorker {
    let program = env!("CARGO_BIN_EXE_arcmail-engine-test-worker").into();
    let args = [WORKER_ARG].iter().chain(args).map(Into::into).collect();
    ExtractWorker::with_command(program, args, Limits::default())
}

pub fn config(clock: &Clock) -> EngineConfig {
    let (seconds, uptime) = (Arc::clone(&clock.0), Arc::clone(&clock.1));
    EngineConfig {
        uptime: Arc::new(move || uptime.load(Ordering::SeqCst)),
        clock: Arc::new(move || {
            jiff::Timestamp::from_second(seconds.load(Ordering::SeqCst)).unwrap()
        }),
        password_params: PasswordParams::new(8, 1, 1, None).unwrap(),
        pack_target_bytes: 64 << 10,
        min_free_bytes: 0,
        block_cache_bytes: 1 << 20,
        cpu_threads: 2,
        extractor: Some(worker(&[])),
        index: IndexOptions {
            writer_memory_bytes: 16_000_000,
            writer_threads: 1,
            verify_checksums: false,
            ..Default::default()
        },
        scheduler_tick: None,
        ..Default::default()
    }
}

pub fn open(dir: &Path, config: EngineConfig) -> Result<Engine> {
    Engine::open(dir, MasterKeySource::from_vars(dir, |_| None), config)
}

/// Exécute `f` pendant que d'autres fils lancent des processus sans arrêt, comme l'extraction de
/// texte. Entre `fork` et `exec`, chacun partage tous les fichiers ouverts, verrous compris.
pub fn while_launching<T>(f: impl FnOnce() -> T) -> T {
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let stopped = AtomicBool::new(false);
    std::thread::scope(|s| {
        let _stop = Stop(&stopped);
        for _ in 0..4 {
            s.spawn(|| {
                while !stopped.load(Ordering::SeqCst) {
                    std::process::Command::new("true").status().unwrap();
                }
            });
        }
        f()
    })
}

/// Dossier d'essai en mémoire si possible : des milliers d'attentes du disque n'apprendraient rien
/// de plus, un `abort` ne perd pas ce qui est écrit.
pub fn tempdir() -> TempDir {
    tempfile::tempdir_in("/dev/shm").unwrap_or_else(|_| tempfile::tempdir().unwrap())
}

/// Un client avec son administrateur, un compte et une archive, sans rétention.
pub struct World {
    pub engine: Engine,
    pub clock: Clock,
    pub tenant: TenantId,
    pub admin: Access,
    pub account: AccountId,
    pub archive: ArchiveId,
    pub dir: Arc<TempDir>,
}

pub fn root() -> Access {
    Access::local_operator()
}

pub fn login(engine: &Engine, name: &str) -> Access {
    let session = engine.control().login(name, PASSWORD, "127.0.0.1").unwrap();
    engine
        .control()
        .authenticate(session.secret.expose())
        .unwrap()
}

pub fn user(
    engine: &Engine,
    tenant: TenantId,
    name: &str,
    role: Role,
    accounts: &[AccountId],
) -> Access {
    let new = NewUser {
        login: name,
        password: PASSWORD,
    };
    engine
        .control()
        .create_tenant_user(&root(), tenant, new, role, accounts)
        .unwrap();
    login(engine, name)
}

pub fn import_only(name: &str) -> AccountSettings {
    AccountSettings {
        name: name.into(),
        address: format!("{name}@example.org"),
        server: None,
    }
}

pub fn named(name: &str) -> NewArchive {
    NewArchive {
        name: name.into(),
        ..Default::default()
    }
}

/// Crée un client complet dans un moteur ouvert.
pub fn populate(engine: &Engine, name: &str) -> (TenantId, Access, AccountId, ArchiveId) {
    let tenant = engine.create_tenant(&root(), name).unwrap();
    let admin = user(engine, tenant, &format!("admin-{name}"), Role::Admin, &[]);
    let handle = engine.tenant(&admin, tenant).unwrap();
    let account = handle
        .create_account(&admin, &import_only("compte"), None)
        .unwrap();
    let archive = handle.create_archive(&admin, account, &named("A")).unwrap();
    let none = RetentionPolicy {
        years: 0,
        fiscal_end_month: 12,
    };
    handle.set_retention_policy(&admin, none).unwrap();
    (tenant, admin, account, archive)
}

/// Les serveurs d'essai sont sur cette machine, fermée sans ce réglage.
pub fn open_networks(engine: &Engine, networks: &[&str]) {
    let patch = SettingsPatch {
        imap_allowed_networks: Some(networks.iter().map(|n| n.parse().unwrap()).collect()),
        ..Default::default()
    };
    engine.control().update_settings(&root(), &patch).unwrap();
}

impl World {
    pub fn new() -> Self {
        Self::with(|_| {})
    }

    pub fn with(change: impl FnOnce(&mut EngineConfig)) -> Self {
        let clock = Clock::new();
        let mut config = config(&clock);
        change(&mut config);
        Self::at(Arc::new(tempdir()), clock, config)
    }

    pub fn at(dir: Arc<TempDir>, clock: Clock, config: EngineConfig) -> Self {
        let engine = open(dir.path(), config).unwrap();
        open_networks(&engine, &["127.0.0.0/8"]);
        let (tenant, admin, account, archive) = populate(&engine, "client");
        Self {
            engine,
            clock,
            tenant,
            admin,
            account,
            archive,
            dir,
        }
    }

    pub fn t(&self) -> TenantHandle {
        self.engine.tenant(&self.admin, self.tenant).unwrap()
    }

    pub fn sink(&self) -> TenantSink {
        self.t().sink(&self.admin).unwrap()
    }

    pub fn tenant_dir(&self) -> PathBuf {
        self.dir
            .path()
            .join("tenants")
            .join(self.tenant.to_string())
    }

    /// Ferme puis rouvre, avec une autre configuration si besoin.
    pub fn reopen_with(self, change: impl FnOnce(&mut EngineConfig)) -> Self {
        let Self {
            engine,
            clock,
            tenant,
            account,
            archive,
            dir,
            ..
        } = self;
        drop(engine);
        let mut config = config(&clock);
        change(&mut config);
        let engine = open(dir.path(), config).unwrap();
        let admin = login(&engine, "admin-client");
        Self {
            engine,
            clock,
            tenant,
            admin,
            account,
            archive,
            dir,
        }
    }

    pub fn reopen(self) -> Self {
        self.reopen_with(|_| {})
    }

    pub fn put(&self, messages: &[Vec<u8>]) -> Vec<IngestOutcome> {
        put(&self.sink(), self.archive, "INBOX", 0, messages).unwrap()
    }

    pub fn put_one(&self, raw: &[u8]) -> MessageId {
        let hash = BlobHash::of(raw).to_string();
        let origin = format!("un/{hash}");
        let message = incoming(raw, &origin);
        let sink = self.sink();
        let folder = path("INBOX");
        let out = run(sink.ingest(self.archive, &folder, vec![message], vec![], None)).unwrap();
        match out[0] {
            IngestOutcome::Stored(id) | IngestOutcome::Deduplicated(id) => id,
            ref other => panic!("{other:?}"),
        }
    }

    /// Le temps passe, serveur allumé : l'heure est comparée au fil des jours, comme le fait la
    /// boucle de fond.
    #[allow(dead_code)]
    pub fn live(&self, seconds: i64) {
        let mut left = seconds;
        while left > 0 {
            let step = left.min(86_400);
            self.clock.advance(step);
            self.t().clock(&root()).unwrap();
            left -= step;
        }
    }

    pub fn drain(&self) {
        self.t().run_pending(&self.admin).unwrap();
    }

    pub fn delete(&self, archive: ArchiveId) {
        self.t().delete_archive(&self.admin, archive).unwrap();
    }

    pub fn find(&self, text: &str) -> Vec<MessageId> {
        let request = SearchRequest {
            text: text.into(),
            ..Default::default()
        };
        let page = self.t().search(&self.admin, &request).unwrap();
        assert!(page.complete, "index en retard");
        page.hits.iter().map(|h| h.message).collect()
    }

    pub fn alert_kinds(&self) -> Vec<AlertKind> {
        let alerts = self.t().alerts(&self.admin).unwrap();
        alerts.iter().map(|a| a.kind).collect()
    }

    /// Tout ce que le client contient, relu octet par octet.
    pub fn contents(&self) -> Contents {
        contents(&self.t(), &self.admin)
    }

    /// Vide les files, puis contrôle tout. Aucune alerte n'est tolérée.
    pub fn check(&self) {
        self.drain();
        let t = self.t();
        assert_eq!(t.alerts(&self.admin).unwrap(), []);
        check_tenant(&t, &self.admin, &self.tenant_dir());
    }
}

/// Par archive, chaque présence : son origine et l'empreinte de ses octets relus.
pub type Contents = BTreeMap<ArchiveId, BTreeSet<(String, BlobHash)>>;

pub fn contents(t: &TenantHandle, access: &Access) -> Contents {
    let mut out = BTreeMap::new();
    for archive in t.archives(access, None).unwrap() {
        let mut messages = BTreeSet::new();
        let listed = list_all(t, access, archive.id);
        let count = listed.len();
        for (origin, message) in listed {
            let raw = t.raw_message(access, message).unwrap();
            messages.insert((origin, BlobHash::of(&raw)));
        }
        assert_eq!(messages.len(), count, "présence en double");
        out.insert(archive.id, messages);
    }
    out
}

/// Présences d'une archive, avec leur origine (voir [`incoming`]).
pub fn list_all(t: &TenantHandle, access: &Access, archive: ArchiveId) -> Vec<(String, MessageId)> {
    let mut out = Vec::new();
    let mut after = None;
    loop {
        let page = t
            .list(access, &ListScope::Archive(archive), after, 7)
            .unwrap();
        for item in &page.items {
            // Le premier drapeau porte l'origine : la liste ne rend pas la référence d'import.
            let origin = item.flags.first().cloned().unwrap_or_default();
            out.push((origin, item.message));
        }
        after = page.next;
        if after.is_none() {
            return out;
        }
    }
}

/// Base, journal, index et fichiers se correspondent. Les files doivent être vides.
pub fn check_tenant(t: &TenantHandle, access: &Access, dir: &Path) {
    assert_eq!(t.check_integrity(access).unwrap(), Vec::<String>::new());
    let journal = t.verify_journal(access).unwrap();
    assert!(journal.is_clean(), "{:?}", journal.anomalies);
    let ops = journal_ops(dir);
    let distinct: BTreeSet<_> = ops.iter().collect();
    assert_eq!(distinct.len(), ops.len(), "événement livré deux fois");
    let backlog = t.backlog(access).unwrap();
    assert_eq!(backlog, Backlog::default());

    // L'index connaît exactement les messages visibles.
    let visible: BTreeSet<MessageId> = t
        .archives(access, None)
        .unwrap()
        .iter()
        .flat_map(|a| list_all(t, access, a.id))
        .map(|(_, m)| m)
        .collect();
    let mut found = BTreeSet::new();
    let mut request = SearchRequest {
        sort: Sort::Newest,
        limit: 500,
        ..Default::default()
    };
    loop {
        let page = t.search(access, &request).unwrap();
        found.extend(page.hits.iter().map(|h| h.message));
        assert_eq!(page.total, visible.len() as u64);
        request.cursor = page.next;
        if request.cursor.is_none() {
            break;
        }
    }
    assert_eq!(found, visible);

    // Aucun fichier pack que la base ne connaît pas.
    let meta = MetaDb::open(dir.join("meta.sqlite"), t.id()).unwrap();
    for name in pack_files(dir) {
        let id = name.strip_suffix(".pack").unwrap().parse().unwrap();
        assert!(meta.pack(id).is_ok(), "{name} inconnu de la base");
    }
}

pub fn pack_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join("packs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

pub fn journal_lines(dir: &Path) -> Vec<serde_json::Value> {
    let mut files: Vec<_> = std::fs::read_dir(dir.join("journal"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .collect();
    files.sort();
    files
        .iter()
        .flat_map(|f| {
            let text = std::fs::read_to_string(f).unwrap();
            text.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn journal_ops(dir: &Path) -> Vec<String> {
    let lines = journal_lines(dir);
    let op = |l: &serde_json::Value| Some(l["data"]["op"].as_str()?.to_owned());
    lines.iter().filter_map(op).collect()
}

/// Types des lignes du journal, dans l'ordre.
pub fn journal_kinds(dir: &Path) -> Vec<String> {
    let lines = journal_lines(dir);
    let kind = |l: &serde_json::Value| l["type"].as_str().unwrap().to_owned();
    lines.iter().map(kind).collect()
}

pub fn path(name: &str) -> FolderPath {
    FolderPath(name.split('/').map(Into::into).collect())
}

pub fn incoming(raw: &[u8], origin: &str) -> IncomingMessage {
    IncomingMessage {
        raw: raw.to_vec(),
        origin: Origin::Import {
            reference: origin.into(),
        },
        internal_date: Some(NOW - 1000),
        flags: vec![origin.into()],
    }
}

pub fn put(
    sink: &TenantSink,
    archive: ArchiveId,
    folder: &str,
    first: usize,
    messages: &[Vec<u8>],
) -> Result<Vec<IngestOutcome>, SinkError> {
    let batch = messages
        .iter()
        .enumerate()
        .map(|(i, raw)| incoming(raw, &format!("{folder}/{}", first + i)))
        .collect();
    run(sink.ingest(archive, &path(folder), batch, vec![], None))
}

pub fn run<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

/// Octets reproductibles et incompressibles.
pub fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    blake3::Hasher::new()
        .update(&seed.to_le_bytes())
        .finalize_xof()
        .fill(&mut out);
    out
}

pub fn file(name: &str, content_type: &str, data: impl Into<Vec<u8>>) -> Joined {
    Joined {
        name: name.into(),
        content_type: content_type.into(),
        data: data.into(),
        content_id: None,
    }
}

pub fn mail(n: usize, text: &str, attachments: Vec<Joined>) -> Vec<u8> {
    MessageBuilder {
        subject: format!("Message {n}"),
        message_id: format!("{n}@example.org"),
        text: format!("{text}\n"),
        attachments,
        ..Default::default()
    }
    .build()
}
