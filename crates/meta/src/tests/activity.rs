use super::*;
use crate::{JobState, SizeMismatches, SyncCounters};

#[test]
fn jobs_and_sync_runs() {
    let f = fixture();
    let a = f.archive("a");
    let job = f.db.start_job("purge", Some(a), "0", NOW).unwrap();
    f.db.update_job(job, JobState::Failed, "1", Some("disque plein"), NOW + 1)
        .unwrap();
    let read = f.db.jobs(None, 10).unwrap().remove(0);
    assert_eq!(read.state, JobState::Failed);
    assert_eq!(read.error.as_deref(), Some("disque plein"));
    assert!(f.db.update_job(99, JobState::Done, "", None, NOW).is_err());

    let run = f.db.start_sync_run(a, NOW).unwrap();
    let counters = SyncCounters {
        stored: 1,
        deduplicated: 2,
        present: 3,
        failed: 4,
        bytes: 5,
        size_mismatches: 6,
        expired: 7,
    };
    f.db.finish_sync_run(run, counters, None, NOW + 9).unwrap();
    let read = f.db.sync_runs(a, None, 10).unwrap().remove(0);
    assert_eq!((read.counters, read.finished_at), (counters, Some(NOW + 9)));
    assert!(f.db.finish_sync_run(99, counters, None, NOW).is_err());
}

#[test]
fn size_mismatches_stay_until_they_are_seen() {
    let f = fixture();
    let (a, b) = (f.archive("a"), f.archive("b"));
    let counted = |n| SyncCounters {
        size_mismatches: n,
        ..Default::default()
    };
    let unseen = || {
        let all = f.db.size_mismatches().unwrap();
        let brief = |m: &SizeMismatches| (m.archive, m.count, m.first_at, m.last_at);
        all.iter().map(brief).collect::<Vec<_>>()
    };
    let run = f.db.start_sync_run(a, NOW).unwrap();
    f.db.record_size_mismatches(run, 2, NOW + 1).unwrap();
    // Le même total, puis un total plus ancien arrivé en retard, n'ajoutent rien.
    f.db.record_size_mismatches(run, 2, NOW + 2).unwrap();
    f.db.record_size_mismatches(run, 1, NOW + 2).unwrap();
    assert_eq!(unseen(), [(a, 2, NOW + 1, NOW + 1)]);
    // Vus pendant l'exécution : la suite est signalée à son tour.
    f.db.acknowledge_size_mismatches(a, 2, &[]).unwrap();
    assert_eq!(unseen(), []);
    f.db.finish_sync_run(run, counted(5), None, NOW + 3)
        .unwrap();
    assert_eq!(unseen(), [(a, 3, NOW + 3, NOW + 3)]);

    // Une exécution coupée garde ce qu'elle avait déjà compté.
    let cut = f.db.start_sync_run(a, NOW + 4).unwrap();
    f.db.record_size_mismatches(cut, 1, NOW + 5).unwrap();
    f.db.finish_sync_run(cut, counted(0), Some("arrêt"), NOW + 6)
        .unwrap();
    let last = f.db.sync_runs(a, None, 1).unwrap().remove(0);
    assert_eq!(last.counters.size_mismatches, 1);
    assert_eq!(unseen(), [(a, 4, NOW + 3, NOW + 5)]);

    // On ne confirme que ce qu'on a vu, et seulement l'archive citée.
    let other = f.db.start_sync_run(b, NOW).unwrap();
    f.db.finish_sync_run(other, counted(7), None, NOW + 7)
        .unwrap();
    let late = f.db.acknowledge_size_mismatches(a, 3, &[]);
    assert!(matches!(late, Err(Error::Conflict(_))));
    f.db.acknowledge_size_mismatches(a, 4, &[]).unwrap();
    assert_eq!(unseen(), [(b, 7, NOW + 7, NOW + 7)]);
    // Une exécution sans écart ne ramène rien.
    let calm = f.db.start_sync_run(a, NOW + 8).unwrap();
    f.db.finish_sync_run(calm, counted(0), None, NOW + 9)
        .unwrap();
    assert_eq!(unseen().len(), 1);
    f.db.mark_archive_deleted(b, 0, NOW + 10, &[]).unwrap();
    assert_eq!(unseen(), []);
}

#[test]
fn integrity_reports_without_fixing() {
    let f = fixture();
    let a = f.archive("a");
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]))
        .unwrap();
    f.clean();
    crate::lock(&f.db.writer)
        .execute_batch(
            "INSERT INTO blobs SELECT NULL, zeroblob(32), kind, size, 0, pack_num, 9, 9 FROM blobs; \
             UPDATE packs SET dead_bytes = 3; UPDATE archives SET instance_count = 0; \
             INSERT INTO threads (digest, key) VALUES (x'00', 'vide'); UPDATE instances SET thread_id = NULL;",
        )
        .unwrap();
    let problems = f.db.check_integrity().unwrap();
    assert_eq!(problems.len(), 5, "{problems:?}");
    assert_eq!(f.db.check_integrity().unwrap(), problems);
}

/// Une requête sans fin : seul l'arrêt demandé la termine.
#[test]
fn a_check_can_be_stopped_in_the_middle_of_a_query() {
    let f = fixture();
    let conn = f.db.open_reader().unwrap();
    let endless = || -> crate::Result<Option<i64>> {
        let sql = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) \
                   SELECT COUNT(*) FROM c";
        Ok(Some(conn.query_row(sql, [], |r| r.get(0))?))
    };
    let start = std::time::Instant::now();
    let going = || start.elapsed().as_millis() < 300;
    assert_eq!(
        crate::maintenance::stoppable(&conn, &going, endless).unwrap(),
        None
    );
    // La connexion resservirait.
    let one = || {
        Ok(Some(
            conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?,
        ))
    };
    let found = crate::maintenance::stoppable(&conn, &|| true, one).unwrap();
    assert_eq!(found, Some(1));
    // Une vraie erreur n'est pas prise pour un arrêt.
    let broken = || Ok(Some(conn.execute("SELECT absent", [])?));
    assert!(crate::maintenance::stoppable(&conn, &|| false, broken).is_err());
    assert_eq!(f.db.check_integrity_while(|| false).unwrap(), None);
}

/// Entre deux requêtes du contrôle, plus aucun lecteur ne retient le WAL : il se reporte en entier.
#[test]
fn a_long_check_lets_the_wal_go_between_its_queries() {
    let f = fixture();
    let a = f.archive("a");
    let caller = std::thread::current().id();
    let emptied = std::sync::atomic::AtomicU32::new(0);
    let going = || {
        // Le guetteur regarde aussi, pendant les requêtes : ce n'est pas lui qu'on suit.
        if std::thread::current().id() == caller {
            let n = emptied.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let one = (imap(1, n + 1), mail(&format!("m{n}")));
            f.db.ingest_batch(&batch(a, "INBOX", NOW, &[one])).unwrap();
            let busy: i64 = crate::lock(&f.db.writer)
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
                .unwrap();
            assert_eq!(busy, 0, "le contrôle retient le WAL");
        }
        true
    };
    assert_eq!(f.db.check_integrity_while(going).unwrap(), Some(vec![]));
    assert!(emptied.into_inner() > 10);
}

#[test]
fn online_backup_is_a_usable_database() {
    let f = fixture();
    let a = f.archive("a");
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]))
        .unwrap();
    let path = f.dir.path().join("copie.sqlite");
    f.db.backup_to(&path).unwrap();
    assert!(matches!(f.db.backup_to(&path), Err(Error::Conflict(_))));
    let copy = MetaDb::open(&path, f.tenant).unwrap();
    assert_eq!(copy.client_stats().unwrap(), f.db.client_stats().unwrap());
    assert!(copy.check_integrity().unwrap().is_empty());
}
