//! Le contrôle quotidien compare la base et l'index de recherche.

use crate::common::{World, config, mail, named, put};
use arcmail_core::{ArchiveId, FolderId, MessageId};
use arcmail_engine::*;
use arcmail_search::{IndexDoc, Location, SearchIndex};

fn scrub(w: &World) -> String {
    let status = w
        .t()
        .run_maintenance(&w.admin, MaintenanceTask::Scrub)
        .unwrap();
    match status.last_outcome {
        Some(TaskOutcome::Done(detail)) => detail,
        other => panic!("{other:?}"),
    }
}

fn found(w: &World, word: &str) -> (Vec<MessageId>, bool) {
    let request = SearchRequest {
        text: word.into(),
        ..Default::default()
    };
    let page = w.t().search(&w.admin, &request).unwrap();
    (page.hits.iter().map(|h| h.message).collect(), page.complete)
}

#[test]
fn a_message_missing_from_the_index_is_found_and_indexed_again() {
    // Deux messages par tranche : la comparaison en demande plusieurs.
    let w = World::with(|c| c.index_batch = 2);
    let other = w
        .t()
        .create_archive(&w.admin, w.account, &named("B"))
        .unwrap();
    let messages: Vec<_> = (0..7)
        .map(|n| mail(n, &format!("jeton{n}"), vec![]))
        .collect();
    w.put(&messages);
    // Des messages en attente ne manquent pas encore.
    assert!(!scrub(&w).contains("absent"));
    w.drain();
    assert!(!scrub(&w).contains("absent"));
    let lost = found(&w, "jeton2").0[0];
    // Présent dans A et B, mais l'index ne le saura que pour B.
    put(&w.sink(), other, "INBOX", 0, &messages[5..6]).unwrap();
    w.drain();
    let half = found(&w, "jeton5").0[0];

    let dir = w.tenant_dir().join("index");
    let options = config(&w.clock).index;
    let w = w.reopen_with(|c| {
        c.index_batch = 2;
        let index = SearchIndex::open_with(&dir, options).unwrap();
        index.delete_messages(&[lost]).unwrap();
        index.upsert([only_in(half, other)]).unwrap();
        index.commit().unwrap();
        index.close().unwrap();
    });
    // Le défaut : rien ne le dit.
    assert_eq!(found(&w, "jeton2"), (vec![], true));

    let detail = scrub(&w);
    assert!(
        detail.contains("2 message(s) absent(s) de l'index"),
        "{detail}"
    );
    assert_eq!(found(&w, "jeton2"), (vec![], false));
    w.check();
    assert_eq!(w.find("jeton2"), [lost]);
    assert_eq!(w.find("jeton5"), [half]);
    assert!(!scrub(&w).contains("absent"));
}

fn only_in(message: MessageId, archive: ArchiveId) -> IndexDoc {
    IndexDoc {
        message_id: message,
        date: 0,
        size: 1,
        locations: vec![Location {
            archive,
            folder: FolderId(1),
            account: arcmail_core::AccountId(1),
        }],
        subject: String::new(),
        from: Vec::new(),
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        body: String::new(),
        attachments: Vec::new(),
    }
}
