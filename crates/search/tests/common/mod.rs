#![allow(clippy::unwrap_used, dead_code)]

use arcmail_core::{AccountId, Address, ArchiveId, FolderId, MessageId};
use arcmail_search::{IndexAttachment, IndexDoc, IndexOptions, Location, Query, SearchIndex};
use std::path::Path;

pub fn options() -> IndexOptions {
    IndexOptions {
        writer_memory_bytes: 30_000_000,
        ..IndexOptions::default()
    }
}

pub fn open(dir: &Path) -> SearchIndex {
    SearchIndex::open_with(dir, options()).unwrap()
}

pub fn loc(archive: i64, folder: i64, account: i64) -> Location {
    Location {
        archive: ArchiveId(archive),
        folder: FolderId(folder),
        account: AccountId(account),
    }
}

pub fn address(name: &str, email: &str) -> Address {
    Address {
        name: (!name.is_empty()).then(|| name.to_string()),
        address: email.to_string(),
    }
}

pub fn doc(id: i64, subject: &str, body: &str) -> IndexDoc {
    IndexDoc {
        message_id: MessageId(id),
        date: id * 100,
        size: 1000,
        locations: vec![loc(1, 10, 100)],
        subject: subject.into(),
        from: Vec::new(),
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        body: body.into(),
        attachments: Vec::new(),
    }
}

pub fn attachment(name: &str, mime: &str, text: &str) -> IndexAttachment {
    IndexAttachment {
        filename: Some(name.into()),
        content_type: mime.into(),
        text: text.into(),
    }
}

pub fn filled(dir: &Path, docs: Vec<IndexDoc>) -> SearchIndex {
    let index = open(dir);
    index.upsert(docs).unwrap();
    index.commit().unwrap();
    index
}

pub fn all() -> Query {
    Query::new([1, 2, 3].map(ArchiveId))
}

pub fn text(t: &str) -> Query {
    let mut q = all();
    q.text = t.into();
    q
}

/// Identifiants trouvés, triés.
pub fn ids(index: &SearchIndex, query: &Query) -> Vec<i64> {
    let page = index.search(query).unwrap();
    assert_eq!(page.total, page.hits.len() as u64);
    let mut ids: Vec<i64> = page.hits.iter().map(|h| h.message_id.0).collect();
    ids.sort_unstable();
    ids
}
