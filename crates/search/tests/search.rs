#![allow(clippy::unwrap_used)]

mod common;

use arcmail_core::{AccountId, ArchiveId, FolderId, MessageId};
use arcmail_search::{AttachmentKind, Cursor, Query, SearchError, Sort, snippet};
use common::*;

#[test]
fn analysis_rules() {
    let dir = tempfile::tempdir().unwrap();
    let index = filled(
        dir.path(),
        vec![
            doc(1, "Réunion d'été", "Voici l'facture 2024-0815"),
            doc(2, "Meeting", "ete sans accent, TVA CHE-123.456.789"),
            doc(3, "Rechnung", "Straße in Zürich, numéro CHE987654321"),
            doc(4, "Fattura", "dell'anno scorso, facture"),
        ],
    );
    let found = |q: &str| ids(&index, &text(q));
    assert_eq!(found("été"), [1, 2]);
    assert_eq!(found("ETE"), [1, 2]);
    assert_eq!(found("facture"), [1, 4]);
    assert_eq!(found("l'facture"), [1, 4]);
    assert_eq!(found("anno"), [4]);
    assert_eq!(found("2024-0815"), [1]);
    assert_eq!(found("20240815"), [1]);
    assert_eq!(found("0815"), [1]);
    assert_eq!(found("CHE-123.456.789"), [2]);
    assert_eq!(found("che123456789"), [2]);
    assert_eq!(found("123.456"), [2]);
    assert_eq!(found("CHE-987.654.321"), [3]);
    assert_eq!(found("strasse zurich"), [3]);
    // Pas de racinisation.
    assert!(found("factures").is_empty());
}

#[test]
fn text_syntax() {
    let dir = tempfile::tempdir().unwrap();
    let index = filled(
        dir.path(),
        vec![
            doc(1, "offre de service", "montant final"),
            doc(2, "service après vente", "offre spéciale"),
            doc(3, "facturation", "rien"),
        ],
    );
    let found = |q: &str| ids(&index, &text(q));
    assert_eq!(found("offre service"), [1, 2]);
    assert_eq!(found("offre montant"), [1]);
    assert_eq!(found("\"offre de service\""), [1]);
    assert_eq!(found("\"service offre\""), [] as [i64; 0]);
    assert_eq!(found("offre -montant"), [2]);
    assert_eq!(found("-offre"), [3]);
    assert_eq!(found("factur*"), [3]);
    assert_eq!(found("\"offre de serv\"*"), [1]);
    assert_eq!(found("offre-de-serv*"), [1]);
    assert_eq!(found(""), [1, 2, 3]);
    assert!(found("€ !!").is_empty());
    assert_eq!(found("\"offre"), [1, 2]);
    assert_eq!(found("offre AND (service OR"), [] as [i64; 0]);
    assert!(matches!(
        index.search(&text(&"a".repeat(5000))),
        Err(SearchError::BadQuery(_))
    ));
}

#[test]
fn addresses() {
    let dir = tempfile::tempdir().unwrap();
    let mut one = doc(1, "a", "");
    one.from = vec![address("Jean Dupont", "Jean.Dupont@Example.ch")];
    one.to = vec![address("", "compta@fiduciaire.example.it")];
    let mut two = doc(2, "b", "");
    two.from = vec![address("", "dupont@autre.example.de")];
    two.cc = vec![address("Zoé Müller", "zm@example.ch")];
    let index = filled(dir.path(), vec![one, two]);

    let from = |v: &str| {
        let mut q = all();
        q.from = Some(v.into());
        ids(&index, &q)
    };
    let to = |v: &str| {
        let mut q = all();
        q.to = Some(v.into());
        ids(&index, &q)
    };
    assert_eq!(from("dupont"), [1, 2]);
    assert_eq!(from("jean dupont"), [1]);
    assert_eq!(from("jean.dupont@example.ch"), [1]);
    assert!(from("dupont@example.ch").is_empty());
    assert_eq!(from("jean.dupont"), [1]);
    assert_eq!(from("@example.ch"), [1]);
    assert_eq!(from("autre.example.de"), [2]);
    assert!(from("zoe").is_empty());
    assert!(from("@@@").is_empty());
    assert_eq!(to("muller"), [2]);
    assert_eq!(to("compta"), [1]);
    assert_eq!(to("fiduciaire.example.it"), [1]);
    assert_eq!(to("zm@example.ch"), [2]);
    // Le texte libre cherche aussi dans les adresses.
    assert_eq!(ids(&index, &text("fiduciaire")), [1]);
    assert_eq!(ids(&index, &text("jean.dupont@example.ch")), [1]);
}

#[test]
fn filters() {
    let dir = tempfile::tempdir().unwrap();
    let mut one = doc(1, "x", "");
    one.size = 10;
    one.attachments = vec![attachment(
        "Décompte 2024.pdf",
        "application/octet-stream",
        "solde ouvert",
    )];
    let mut two = doc(2, "x", "");
    two.size = 5000;
    two.locations = vec![loc(2, 20, 200)];
    two.attachments = vec![attachment("photo", "image/jpeg", "")];
    let mut three = doc(3, "x", "");
    three.locations = vec![loc(3, 30, 100)];
    let index = filled(dir.path(), vec![one, two, three]);
    let run = |f: &dyn Fn(&mut Query)| {
        let mut q = all();
        f(&mut q);
        ids(&index, &q)
    };
    assert_eq!(run(&|q| q.date_from = Some(200)), [2, 3]);
    assert_eq!(run(&|q| q.date_to = Some(200)), [1, 2]);
    assert_eq!(
        run(&|q| {
            q.date_from = Some(200);
            q.date_to = Some(200);
        }),
        [2]
    );
    assert_eq!(run(&|q| q.size_min = Some(1000)), [2, 3]);
    assert_eq!(run(&|q| q.size_max = Some(1000)), [1, 3]);
    assert_eq!(run(&|q| q.archives = vec![ArchiveId(2)]), [2]);
    assert_eq!(
        run(&|q| q.folders = vec![FolderId(10), FolderId(30)]),
        [1, 3]
    );
    assert_eq!(run(&|q| q.accounts = vec![AccountId(100)]), [1, 3]);
    assert_eq!(run(&|q| q.has_attachment = Some(true)), [1, 2]);
    assert_eq!(run(&|q| q.has_attachment = Some(false)), [3]);
    assert_eq!(
        run(&|q| q.attachment_kinds = vec![AttachmentKind::Pdf]),
        [1]
    );
    assert_eq!(
        run(&|q| q.attachment_kinds = vec![AttachmentKind::Image, AttachmentKind::Pdf]),
        [1, 2]
    );
    assert_eq!(run(&|q| q.text = "decompte".into()), [1]);
    assert_eq!(run(&|q| q.text = "solde".into()), [1]);
}

#[test]
fn rights() {
    let dir = tempfile::tempdir().unwrap();
    let mut shared = doc(1, "secret commun", "");
    shared.locations = vec![loc(1, 10, 100), loc(9, 90, 900)];
    let mut hidden = doc(2, "secret interdit", "");
    hidden.locations = vec![loc(9, 90, 900)];
    let index = filled(dir.path(), vec![shared, hidden]);

    for sort in [Sort::Relevance, Sort::Newest, Sort::Oldest] {
        let mut q = Query::new([ArchiveId(1)]);
        q.text = "secret".into();
        q.sort = sort;
        let page = index.search(&q).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.hits[0].message_id, MessageId(1));
    }
    let count = |f: &dyn Fn(&mut Query)| {
        let mut q = Query::new([ArchiveId(1)]);
        f(&mut q);
        index.search(&q).unwrap().total
    };
    // Demander une archive interdite ne l'ouvre pas, et ses dossiers ne filtrent rien.
    assert_eq!(count(&|q| q.archives = vec![ArchiveId(9)]), 0);
    assert_eq!(count(&|q| q.folders = vec![FolderId(90)]), 0);
    assert_eq!(count(&|q| q.accounts = vec![AccountId(900)]), 0);
    assert_eq!(count(&|q| q.text = "-commun".into()), 0);
    assert_eq!(index.search(&Query::new([])).unwrap().total, 0);
}

#[test]
fn upsert_locations_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    let index = filled(dir.path(), vec![doc(1, "alpha", ""), doc(2, "alpha", "")]);
    // Idempotent, y compris deux fois dans le même lot.
    index
        .upsert([doc(1, "alpha", ""), doc(1, "alpha", "")])
        .unwrap();
    index.commit().unwrap();
    assert_eq!(ids(&index, &text("alpha")), [1, 2]);

    let mut moved = doc(1, "alpha", "");
    moved.attachments = vec![attachment("a.txt", "text/plain", "extrait")];
    moved.locations = vec![loc(2, 20, 200)];
    index.update_locations(moved.clone()).unwrap();
    index.commit().unwrap();
    let mut q = all();
    q.archives = vec![ArchiveId(2)];
    assert_eq!(ids(&index, &q), [1]);
    assert_eq!(ids(&index, &text("extrait")), [1]);

    moved.locations.clear();
    index.update_locations(moved).unwrap();
    index
        .delete_messages(&[MessageId(2), MessageId(77)])
        .unwrap();
    // Invisible avant le commit.
    assert_eq!(index.num_messages(), 2);
    index.commit().unwrap();
    assert!(ids(&index, &all()).is_empty());
    index.purge_deleted().unwrap();
    assert_eq!(index.num_messages(), 0);
}

fn walk(
    index: &arcmail_search::SearchIndex,
    mut q: Query,
    mut between: impl FnMut(usize),
) -> Vec<i64> {
    let mut seen = Vec::new();
    for page_number in 0.. {
        let page = index.search(&q).unwrap();
        seen.extend(page.hits.iter().map(|h| h.message_id.0));
        let Some(next) = page.next else { break };
        assert_eq!(page.hits.last().unwrap().cursor(q.sort), next);
        // Le curseur fait l'aller-retour en texte.
        q.cursor = Some(next.to_string().parse().unwrap());
        between(page_number);
    }
    seen
}

#[test]
fn pagination_is_stable_while_adding() {
    for sort in [Sort::Relevance, Sort::Newest, Sort::Oldest] {
        let dir = tempfile::tempdir().unwrap();
        let docs = (1..=60)
            .map(|i| {
                let mut d = doc(i, "mot", &"mot ".repeat(usize::try_from(i % 4).unwrap()));
                d.date = i / 3;
                d
            })
            .collect();
        let index = filled(dir.path(), docs);
        let mut q = text("mot");
        q.sort = sort;
        q.limit = 7;
        assert_eq!(index.search(&q).unwrap().total, 60);
        let seen = walk(&index, q, |n| {
            let id = 1000 + i64::try_from(n).unwrap();
            index.upsert([doc(id, "mot mot", "mot autre")]).unwrap();
            index.commit().unwrap();
        });
        let mut old: Vec<i64> = seen.iter().copied().filter(|i| *i < 1000).collect();
        if sort == Sort::Newest {
            assert!(old.windows(2).all(|w| (w[0] / 3, w[0]) > (w[1] / 3, w[1])));
        }
        old.sort_unstable();
        assert_eq!(old, (1..=60).collect::<Vec<_>>(), "{sort:?}");
        let mut unique = seen.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), seen.len(), "{sort:?}");
    }
}

#[test]
fn cursor_of_another_sort_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let index = filled(dir.path(), vec![doc(1, "a", "")]);
    let mut q = all();
    q.cursor = Some("n.0.1.1".parse::<Cursor>().unwrap());
    assert!(matches!(index.search(&q), Err(SearchError::BadCursor)));
}

#[test]
fn snippets_highlight_without_markup() {
    let body = format!(
        "{} Voici l'facture <b>n° 2024-0815</b> payée en été.\0 {}",
        "début ".repeat(100),
        "fin ".repeat(100)
    );
    let segments = snippet(&body, &text("facture 2024-0815 ETE -fin"));
    let marked: Vec<&str> = segments
        .iter()
        .filter(|s| s.highlight)
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(marked, ["facture", "2024-0815", "été"]);
    let whole: String = segments.iter().map(|s| s.text.as_str()).collect();
    assert!(whole.starts_with('…') && whole.ends_with('…'));
    assert!(whole.contains("<b>") && !whole.contains('\0'));
    assert!(whole.len() < 300);

    let phrase = snippet("un deux trois", &text("\"deux tro\"*"));
    assert!(phrase.iter().any(|s| s.highlight && s.text == "deux trois"));
    assert!(!snippet("rien ici", &text("absent"))[0].highlight);
    assert!(snippet("", &text("a")).is_empty());
    snippet(&"é".repeat(2_000_000), &text("e*"));
}

#[test]
fn missing_names_absent_messages_and_absent_archives() {
    use arcmail_core::{ArchiveId, MessageId};
    let dir = tempfile::tempdir().unwrap();
    let index = filled(dir.path(), vec![doc(1, "a", "un"), doc(2, "b", "deux")]);
    let mut shared = doc(3, "c", "trois");
    shared.locations = vec![loc(1, 10, 100), loc(2, 20, 100)];
    // Un deuxième segment, et un message remplacé.
    index.upsert([shared, doc(2, "b", "deux bis")]).unwrap();
    index.commit().unwrap();
    let expected = |id: i64, archives: &[i64]| {
        let archives = archives.iter().copied().map(ArchiveId).collect();
        (MessageId(id), archives)
    };
    let asked = [
        expected(1, &[1]),
        expected(2, &[1]),
        expected(3, &[1, 2]),
        expected(4, &[1]),
    ];
    assert_eq!(index.missing(&asked).unwrap(), [MessageId(4)]);
    assert_eq!(
        index.missing(&[expected(1, &[1, 2])]).unwrap(),
        [MessageId(1)]
    );
    index.delete_messages(&[MessageId(2)]).unwrap();
    index.commit().unwrap();
    assert_eq!(index.missing(&asked).unwrap(), [MessageId(2), MessageId(4)]);
}

/// Ce que coûtent les pires requêtes acceptées, sur des messages faits pour elles.
#[test]
#[ignore = "mesure : cargo test -p arcmail-search --release --test search -- --ignored --nocapture worst"]
fn worst_queries() {
    let dir = tempfile::tempdir().unwrap();
    let bodies = [
        "facture ".repeat(65_000),
        "facture suisse ".repeat(34_000),
        "a-1.b/2_c ".repeat(50_000),
    ];
    let docs = (0..300).map(|i| doc(i, "x", &bodies[usize::try_from(i % 3).unwrap()]));
    let index = filled(dir.path(), docs.collect());
    let many = |f: &dyn Fn(usize) -> String| (0..60).map(f).collect::<String>();
    for (name, q) in [
        ("mot", "facture".to_owned()),
        ("phrase de 8", format!("\"{}\"", "facture ".repeat(8))),
        ("phrase de 32", format!("\"{}\"", "facture ".repeat(32))),
        ("phrases", many(&|i| format!("\"facture x{i}\" "))),
        (
            "quatre phrases",
            (24..28)
                .map(|n| format!("\"{}\" ", "facture ".repeat(n)))
                .collect(),
        ),
        (
            "prefixes",
            many(&|i| format!("-{}* ", char::from(b'a' + (i % 26) as u8))),
        ),
        ("recolle", "a-1.b/2_c* ".into()),
    ] {
        let started = std::time::Instant::now();
        let total = index.search(&text(&q)).map(|p| p.total);
        println!("{name:16} {:?} {total:?}", started.elapsed());
    }
}
