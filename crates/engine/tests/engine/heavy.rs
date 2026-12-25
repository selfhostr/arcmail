//! Des mails faits pour coûter cher : ce qu'un expéditeur choisit ne retient ni les autres, ni la
//! mémoire.

use crate::common::*;
use arcmail_engine::SearchRequest;
use std::{collections::HashSet, time::Duration};

#[test]
fn the_pieces_of_one_message_cannot_take_all_day() {
    let w = World::with(|c| {
        c.extractor = Some(worker(&["slow"]));
        c.message_extract_time = Duration::from_secs(1);
    });
    let piece = |n: usize| file(&format!("{n}.txt"), "text/plain", format!("piece mot{n}x"));
    let heavy = w.put_one(&mail(1, "lourd", (0..40).map(piece).collect()));
    w.drain();
    let failures = w.t().extraction_failures(&w.admin, None, 100).unwrap();
    assert!((20..40).contains(&failures.len()), "{}", failures.len());
    for f in &failures {
        assert!(f.reason.as_deref().unwrap().contains("dépassé"), "{f:?}");
    }
    // Abandonné, pas en attente : la recherche se dit complète, et ce qui précède est trouvé.
    assert_eq!(w.find("mot0x"), [heavy]);
    assert!(w.find("mot39x").is_empty());
    // La même pièce dans un autre message n'y est pour rien.
    let other = w.put_one(&mail(2, "léger", vec![piece(39)]));
    w.drain();
    let found: HashSet<_> = w.find("mot39x").into_iter().collect();
    assert_eq!(found, HashSet::from([heavy, other]));
}

/// L'identifiant annoncé par le serveur se coupe comme celui qui est archivé, sinon le dossier serait
/// relu pour rien.
#[test]
fn a_long_identifier_compares_as_it_was_archived() {
    use arcmail_core::{Described, IngestSink, Likeness, Origin};
    let w = World::new();
    let header = format!("Message-ID: <{}@example.org>\r\n", "i".repeat(5000));
    let raw = format!("Subject: x\r\n{header}\r\ncorps\r\n").into_bytes();
    let size = u32::try_from(raw.len()).unwrap();
    let mut message = incoming(&raw, "");
    message.origin = Origin::Imap {
        uid_validity: 7,
        uid: 1,
    };
    let internal_date = message.internal_date;
    let (sink, folder) = (w.sink(), path("INBOX"));
    run(sink.ingest(w.archive, &folder, vec![message], vec![], None)).unwrap();
    let described = Described {
        uid: 1,
        size: Some(size),
        internal_date,
        message_id: header.into_bytes(),
    };
    let told = run(sink.compare(w.archive, &folder, 7, vec![described])).unwrap();
    assert_eq!(told, [Likeness::Same]);
}

#[test]
fn a_search_out_of_time_still_answers() {
    let w = World::with(|c| c.excerpt_time = Duration::ZERO);
    let id = w.put_one(&mail(1, "un corps mirabelle", vec![]));
    w.drain();
    let request = SearchRequest {
        text: "mirabelle".into(),
        ..Default::default()
    };
    let page = w.t().search(&w.admin, &request).unwrap();
    assert_eq!((page.hits.len(), page.hits[0].message), (1, id));
    assert!(page.hits[0].snippet.is_none());
}

/// Des adresses au plafond : la page s'arrête plus tôt, et la suite reprend exactement là.
#[test]
fn heavy_results_make_shorter_pages() {
    let w = World::new();
    let one = |i: usize| {
        format!(
            "{}{i} <{}{i}@example.com>",
            "n".repeat(980),
            "\\\"".repeat(980)
        )
    };
    let list: Vec<_> = (0..25).map(one).collect();
    let list = list.join(",\r\n ");
    let raws: Vec<_> = (0..60)
        .map(|i| format!("From: {list}\r\nTo: {list}\r\nSubject: facture {i}\r\n\r\ncorps {i}\r\n"))
        .map(String::into_bytes)
        .collect();
    w.put(&raws);
    w.drain();
    for sort in [
        arcmail_engine::Sort::Relevance,
        arcmail_engine::Sort::Newest,
    ] {
        let mut request = SearchRequest {
            text: "facture".into(),
            sort,
            limit: 50,
            ..Default::default()
        };
        let (mut seen, mut pages) = (HashSet::new(), Vec::new());
        loop {
            let page = w.t().search(&w.admin, &request).unwrap();
            assert_eq!(page.total, 60);
            let bytes: usize = page
                .hits
                .iter()
                .flat_map(|h| h.from.iter().chain(&h.to))
                .map(|a| a.name.as_ref().map_or(0, String::len) + 2 * a.address.len())
                .sum();
            assert!(bytes < 5 << 20, "{bytes}");
            for hit in &page.hits {
                assert!(hit.from.len() <= 20 && seen.insert(hit.message));
            }
            pages.push(page.hits.len());
            request.cursor = page.next;
            if request.cursor.is_none() {
                break;
            }
        }
        assert_eq!(seen.len(), 60);
        assert!(pages[0] < 50, "{pages:?}");
    }
}
