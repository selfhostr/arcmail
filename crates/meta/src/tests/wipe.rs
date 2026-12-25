use super::*;
use crate::{RetentionPolicy, WipePass, lock};
use proptest::prelude::*;

const NONE: RetentionPolicy = RetentionPolicy {
    years: 0,
    fiscal_end_month: 12,
};

/// Combien de fois `mark` se lit dans le fichier de la base et dans son WAL.
fn found(f: &Fixture, mark: &str) -> usize {
    let base = f.db.path().to_str().unwrap();
    ["", "-wal"]
        .iter()
        .filter_map(|suffix| std::fs::read(format!("{base}{suffix}")).ok())
        .map(|bytes| {
            let mark = mark.as_bytes();
            bytes.windows(mark.len()).filter(|w| *w == mark).count()
        })
        .sum()
}

/// Un objet reconnaissable, court ou qui déborde de sa page.
fn body(mark: &str, n: usize) -> String {
    format!("{mark}-{n}-{}", "x".repeat(n * 731 % 9000))
}

fn fill(f: &Fixture, archive: ArchiveId, mark: &str, range: std::ops::Range<usize>) {
    let uid = |n: usize| imap(1, u32::try_from(n).unwrap() + 1);
    let mails: Vec<_> = range.map(|n| (uid(n), mail(&body(mark, n)))).collect();
    for lot in mails.chunks(7) {
        f.db.ingest_batch(&batch(archive, "INBOX", NOW, lot))
            .unwrap();
    }
}

fn wipe(f: &Fixture, limit: u32) -> WipePass {
    let mut pass = WipePass::default();
    while !f.db.wipe_step(&mut pass, limit, NOW).unwrap() {}
    pass
}

fn subjects(f: &Fixture) -> Vec<String> {
    let conn = rusqlite::Connection::open(f.db.path()).unwrap();
    let mut stmt = conn
        .prepare("SELECT subject FROM messages ORDER BY id")
        .unwrap();
    let rows = stmt.query_map([], |r| r.get(0)).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

/// Archivée, supprimée, purgée : ni la base ni son WAL n'en gardent un mot, et le voisin est intact.
#[test]
fn a_deleted_archive_leaves_nothing_in_the_file() {
    let f = fixture();
    f.db.set_retention_policy(NONE, 0, &[]).unwrap();
    let (gone, kept) = (f.archive("partie"), f.archive("gardee"));
    for n in 0..12 {
        fill(&f, gone, "SECRETEFFACE", n * 20..n * 20 + 20);
        fill(&f, kept, "VOISINGARDE", n * 20..n * 20 + 20);
    }
    let before: Vec<_> = subjects(&f)
        .into_iter()
        .filter(|s| s.contains("VOISINGARDE"))
        .collect();
    f.db.mark_archive_deleted(gone, 0, NOW, &[]).unwrap();
    f.purge_all(50);
    // Rouverte : le WAL, qui garde un temps les images d'avant, est reporté et vidé.
    let f = f.reopen();
    assert_eq!(found(&f, "SECRETEFFACE"), 0);
    // Une base neuve n'attend aucun passage.
    assert!(!f.db.wipe_due().unwrap());
    f.clean();
    assert_eq!(subjects(&f), before);
}

/// Une base de la version 0.1.0, où une archive a été supprimée sans rien effacer.
#[test]
fn what_an_older_version_left_behind_is_wiped_once() {
    let f = fixture();
    f.db.set_retention_policy(NONE, 0, &[]).unwrap();
    let (gone, kept) = (f.archive("partie"), f.archive("gardee"));
    fill(&f, gone, "SECRETEFFACE", 0..150);
    fill(&f, kept, "VOISINGARDE", 0..60);
    lock(&f.db.writer)
        .execute_batch("PRAGMA secure_delete=OFF; DELETE FROM meta WHERE key = 'wiped_at'")
        .unwrap();
    f.db.mark_archive_deleted(gone, 0, NOW, &[]).unwrap();
    f.purge_all(1000);
    let f = f.reopen();
    assert!(found(&f, "SECRETEFFACE") > 0, "l'essai n'essaie rien");
    assert!(f.db.wipe_due().unwrap());
    // Arrêté en route, il reprend.
    let mut pass = WipePass::default();
    for _ in 0..4 {
        assert!(!f.db.wipe_step(&mut pass, 10, NOW).unwrap());
    }
    let f = f.reopen();
    wipe(&f, 10);
    assert_eq!(found(&f, "SECRETEFFACE"), 0);
    assert!(!f.db.wipe_due().unwrap());
    assert_eq!(subjects(&f).len(), 60);
    f.clean();
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    /// Archivage et suppressions dans n'importe quel ordre, un passage n'importe quand : la base reste
    /// saine, tout ce qui vit se relit, rien de ce qui est mort ne reste.
    #[test]
    fn a_pass_at_any_time_changes_nothing_that_lives(
        steps in prop::collection::vec((0usize..3, 1usize..40), 4..14),
    ) {
        let f = fixture();
        f.db.set_retention_policy(NONE, 0, &[]).unwrap();
        let mut live: Vec<(ArchiveId, String)> = Vec::new();
        let mut dead: Vec<String> = Vec::new();
        for (i, (what, size)) in steps.iter().enumerate() {
            match what {
                0 | 1 => {
                    let mark = format!("MARQUE{i}Q");
                    let archive = f.archive(&mark);
                    fill(&f, archive, &mark, 0..*size);
                    live.push((archive, mark));
                }
                _ if !live.is_empty() => {
                    let (archive, mark) = live.remove(size % live.len());
                    f.db.mark_archive_deleted(archive, 0, NOW, &[]).unwrap();
                    f.purge_all(9);
                    dead.push(mark);
                }
                _ => {}
            }
            let before = subjects(&f);
            let pass = wipe(&f, 25);
            prop_assert_eq!(pass.skipped, 0);
            prop_assert_eq!(subjects(&f), before);
        }
        f.clean();
        for mark in dead {
            // Le nom de l'archive reste comme trace ; ce qu'elle contenait, non.
            prop_assert_eq!(found(&f, &format!("sujet {mark}")), 0);
        }
    }
}
