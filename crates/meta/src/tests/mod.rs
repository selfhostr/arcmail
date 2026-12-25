mod activity;
mod cleanup;
mod clock;
mod expiry;
mod ingest;
mod load;
mod open;
mod outbox;
mod perf;
mod premigration;
mod purge;
mod query;
mod random;
mod reading;
mod retention;
mod wipe;

use crate::{
    Error, IngestBatch, MessageContent, MetaDb, NewAccount, NewArchive, NewBlob, NewContent,
    NewMessage, PackUpdate, Result, RetentionPolicy, TlsMode,
};
use arcmail_core::{
    AccountId, ArchiveId, BlobHash, BlobKind, BlobLocation, FolderPath, IngestOutcome, MessageId,
    MessageInfo, Origin, PackId, PartInfo, PartKind, TenantId, Timestamp,
};
use std::cell::Cell;

thread_local!(static CRASH: Cell<bool> = const { Cell::new(false) });

/// Appelé juste avant chaque validation : simule une coupure.
pub(crate) fn crash_point() -> Result<()> {
    if CRASH.with(|c| c.replace(false)) {
        return Err(Error::Invalid("panne simulée"));
    }
    Ok(())
}

pub fn crash_next_commit() {
    CRASH.with(|c| c.set(true));
}

/// 2026-12-21.
pub const NOW: Timestamp = 1_797_811_200;

pub fn date(year: i16, month: i8, day: i8) -> Timestamp {
    let day = jiff::civil::date(year, month, day);
    jiff::tz::TimeZone::UTC
        .to_timestamp(day.to_datetime(jiff::civil::Time::midnight()))
        .unwrap()
        .as_second()
}

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub db: MetaDb,
    pub tenant: TenantId,
    pub account: AccountId,
}

pub fn account(name: &str) -> NewAccount {
    NewAccount {
        name: name.into(),
        address: format!("{name}@example.ch"),
        host: "imap.example.ch".into(),
        port: 993,
        tls: TlsMode::Tls,
        username: name.into(),
        secret: vec![0, 159, 1],
    }
}

pub fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let tenant = TenantId::generate();
    let db = MetaDb::open(dir.path().join("meta.sqlite"), tenant).unwrap();
    let account = db.create_account(&account("compta"), NOW, &[]).unwrap();
    Fixture {
        dir,
        db,
        tenant,
        account,
    }
}

/// Dix ans de rétention, exercice à fin décembre.
pub fn ten_years() -> Fixture {
    let f = fixture();
    let ten = RetentionPolicy {
        years: 10,
        fiscal_end_month: 12,
    };
    f.db.set_retention_policy(ten, 0, &[]).unwrap();
    f
}

impl Fixture {
    pub fn archive(&self, name: &str) -> ArchiveId {
        let new = NewArchive {
            name: name.into(),
            ..NewArchive::default()
        };
        self.db
            .create_archive(self.account, &new, NOW, &[])
            .unwrap()
    }

    pub fn reopen(self) -> Self {
        let path = self.db.path().to_path_buf();
        drop(self.db);
        Self {
            db: MetaDb::open(path, self.tenant).unwrap(),
            ..self
        }
    }

    pub fn clean(&self) {
        assert_eq!(self.db.check_integrity().unwrap(), Vec::<String>::new());
    }

    pub fn purge_all(&self, limit: u32) -> Vec<MessageId> {
        let mut removed = Vec::new();
        loop {
            let r = self.db.purge_step(limit, &[]).unwrap();
            removed.extend(r.removed_messages);
            if r.done {
                return removed;
            }
        }
    }
}

#[derive(Clone)]
pub struct Mail {
    pub body: String,
    pub attachments: Vec<String>,
    pub thread: String,
    pub internal: Option<Timestamp>,
}

pub fn mail(body: &str) -> Mail {
    Mail {
        body: body.into(),
        attachments: Vec::new(),
        thread: "fil".into(),
        internal: Some(date(2024, 6, 1)),
    }
}

pub const STORED: u64 = 10;

/// Empreinte fictive du fichier d'un pack.
pub fn file_hash(pack: PackId) -> BlobHash {
    BlobHash::of(pack.0.as_bytes())
}

/// Un lot dans un pack neuf et scellé, qui propose tous les contenus des messages.
pub fn batch(
    archive: ArchiveId,
    folder: &str,
    now: Timestamp,
    mails: &[(Origin, Mail)],
) -> IngestBatch {
    let pack = PackId::generate();
    let mut blobs: Vec<NewBlob> = Vec::new();
    let mut add = |content: &str, kind| {
        let hash = BlobHash::of(content.as_bytes());
        if !blobs.iter().any(|b| b.hash == hash) {
            let entry = u32::try_from(blobs.len()).unwrap();
            blobs.push(NewBlob {
                hash,
                kind,
                size: 100,
                stored_size: STORED,
                location: BlobLocation {
                    pack,
                    block_offset: 0,
                    entry,
                },
            });
        }
        hash
    };
    let messages = mails
        .iter()
        .map(|(origin, m)| {
            let recipe = add(&format!("recette {}", m.body), BlobKind::Recipe);
            let refs: Vec<_> = m
                .attachments
                .iter()
                .map(|a| add(a, BlobKind::Part))
                .collect();
            NewMessage {
                raw_hash: BlobHash::of(m.body.as_bytes()),
                content: MessageContent::New(NewContent {
                    recipe_hash: recipe,
                    raw_size: 1000,
                    info: MessageInfo {
                        message_id: Some(format!("<{}@x>", m.body)),
                        thread_key: m.thread.clone(),
                        subject: format!("sujet {}", m.body),
                        parts: refs
                            .iter()
                            .zip(0..)
                            .map(|(hash, ordinal)| PartInfo {
                                ordinal,
                                kind: PartKind::Attachment,
                                filename: Some("a.pdf".into()),
                                content_type: "application/pdf".into(),
                                content_id: None,
                                size: 100,
                                hash: *hash,
                            })
                            .collect(),
                        ..MessageInfo::default()
                    },
                    blob_refs: refs,
                }),
                origin: origin.clone(),
                internal_date: m.internal,
                flags: vec!["\\Seen".into()],
            }
        })
        .collect();
    IngestBatch {
        resumed: false,
        archive,
        folder: FolderPath(vec![folder.into()]),
        now,
        packs: vec![PackUpdate {
            id: pack,
            archive,
            size: 1000,
            sealed: true,
            file_hash: Some(file_hash(pack)),
            compression: "zstd-3".into(),
        }],
        blobs,
        messages,
        failures: Vec::new(),
        skipped: Vec::new(),
        checkpoint: None,
        events: Vec::new(),
    }
}

pub fn imap(uid_validity: u32, uid: u32) -> Origin {
    Origin::Imap { uid_validity, uid }
}

pub fn id_of(o: &IngestOutcome) -> MessageId {
    match o {
        IngestOutcome::Stored(id)
        | IngestOutcome::Deduplicated(id)
        | IngestOutcome::AlreadyPresent(id) => *id,
        IngestOutcome::Failed(r) => panic!("échec : {r}"),
        IngestOutcome::Expired => panic!("laissé de côté"),
    }
}
