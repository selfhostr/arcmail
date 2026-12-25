//! Dossiers abîmés : tout se voit, rien n'est inventé, et ce qui est reconstructible l'est.

use crate::common::*;
use arcmail_control::{Access, Role};
use arcmail_core::{BlobHash, IngestOutcome, MessageId, PackId, TenantId};
use arcmail_engine::*;
use std::{
    collections::BTreeSet,
    fs,
    sync::{Arc, Mutex},
};

fn docs(n: usize) -> Vec<Vec<u8>> {
    let doc = |i: usize| file("d.bin", "application/octet-stream", noise(i as u64, 30_000));
    (0..n)
        .map(|i| mail(i, "contenu cherchable", vec![doc(i)]))
        .collect()
}

fn ids(w: &World) -> Vec<MessageId> {
    let mut all: Vec<_> = list_all(&w.t(), &w.admin, w.archive)
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    all.sort();
    all
}

#[test]
fn a_missing_pack_is_a_loud_alert_and_new_copies_heal_it() {
    let w = World::new();
    let raws = docs(6);
    // Deux lots de plus de 64 Kio : deux packs.
    w.put(&raws[..3]);
    put(&w.sink(), w.archive, "INBOX", 3, &raws[3..]).unwrap();
    w.check();
    let dir = w.tenant_dir().join("packs");
    let victim = pack_files(&w.tenant_dir())[0].clone();
    let w = w.reopen_with(|_| fs::remove_file(dir.join(&victim)).unwrap());
    let alerts = w.t().alerts(&w.admin).unwrap();
    assert_eq!(alerts[0].kind, AlertKind::PackMissing);
    assert_eq!(alerts[0].severity, Severity::Critical);
    assert!(victim.starts_with(&alerts[0].subject));
    let read = |id| w.t().raw_message(&w.admin, id);
    let lost: Vec<_> = ids(&w)
        .into_iter()
        .filter(|id| read(*id).is_err())
        .collect();
    assert!(!lost.is_empty() && lost.len() < raws.len());
    assert!(matches!(read(lost[0]), Err(EngineError::Damaged(_))));
    // Les métadonnées, elles, restent consultables.
    assert!(w.t().message(&w.admin, lost[0]).is_ok());

    // La source renvoie les messages : leurs contenus sont réécrits et tout se relit.
    w.put(&raws);
    for (id, raw) in ids(&w).into_iter().zip(&raws) {
        assert!(read(id).unwrap() == *raw);
    }
    let w = w.reopen();
    w.check();
}

#[test]
fn a_damaged_pack_never_gives_wrong_bytes() {
    let w = World::new();
    let raws = docs(6);
    w.put(&raws);
    w.check();
    let path = w
        .tenant_dir()
        .join("packs")
        .join(&pack_files(&w.tenant_dir())[0]);
    let mut bytes = fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    let w = w.reopen_with(|_| fs::write(&path, &bytes).unwrap());
    let mut damaged = 0;
    for id in ids(&w) {
        match w.t().raw_message(&w.admin, id) {
            Ok(raw) => assert!(raws.contains(&raw)),
            Err(EngineError::Damaged(_)) => damaged += 1,
            Err(e) => panic!("{e}"),
        }
    }
    assert!(damaged > 0);
    assert!(w.alert_kinds().contains(&AlertKind::PackDamaged));
    assert!(w.alert_kinds().contains(&AlertKind::MessageDamaged));

    // Coupé net, un pack scellé ressemble à un pack ouvert : la base sait qu'il ne l'est pas.
    let cut = bytes.len() - 200;
    let w = w.reopen_with(|_| fs::write(&path, &bytes[..cut]).unwrap());
    assert_eq!(w.alert_kinds(), [AlertKind::PackDamaged]);
}

/// Un mail neuf porte une pièce jointe déjà connue, mais dont le pack est abîmé et signalé. S'y fier
/// l'annoncerait archivé alors qu'il est déjà illisible, et que ses octets sont là.
#[test]
fn new_mail_does_not_rely_on_a_pack_known_to_be_damaged() {
    for found_by in ["lecture", "contrôle", "ouverture"] {
        let w = World::new();
        let shared = || file("commun.bin", "application/octet-stream", noise(7, 100_000));
        let (first, second) = (
            mail(1, "premier", vec![shared()]),
            mail(2, "second", vec![shared()]),
        );
        let one = w.put_one(&first);
        w.drain();
        let dir = w.tenant_dir().join("packs");
        let path = dir.join(&pack_files(&w.tenant_dir())[0]);
        let mut bytes = fs::read(&path).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 1;
        if found_by == "ouverture" {
            bytes.truncate(bytes.len() - 20);
        }
        let w = w.reopen_with(|_| fs::write(&path, &bytes).unwrap());
        if found_by == "lecture" {
            let read = w.t().raw_message(&w.admin, one);
            assert!(matches!(read, Err(EngineError::Damaged(_))), "{read:?}");
        }
        let w = if found_by == "contrôle" {
            w.t()
                .run_maintenance(&w.admin, MaintenanceTask::Scrub)
                .unwrap();
            // Le constat survit au redémarrage.
            w.reopen()
        } else {
            w
        };
        assert!(w.alert_kinds().contains(&AlertKind::PackDamaged));
        let two = w.put_one(&second);
        let read = |id| w.t().raw_message(&w.admin, id);
        assert!(read(two).is_ok_and(|raw| raw == second), "{found_by}");
        // L'ancien a perdu bien plus, dans le même bloc : il revient si la source le renvoie.
        assert!(read(one).is_err(), "{found_by}");
        w.put(std::slice::from_ref(&first));
        assert!(read(one).is_ok_and(|raw| raw == first), "{found_by}");
        let w = w.reopen();
        assert!(w.t().raw_message(&w.admin, two).unwrap() == second);
    }
}

#[test]
fn a_recipe_of_another_message_is_refused() {
    let w = World::new();
    w.put(&[mail(1, "un", vec![]), mail(2, "deux", vec![])]);
    let id = ids(&w)[0];
    let db = rusqlite::Connection::open(w.tenant_dir().join("meta.sqlite")).unwrap();
    db.execute(
        "UPDATE messages SET recipe_id = \
         (SELECT recipe_id FROM messages WHERE id <> ?1) WHERE id = ?1",
        [id.0],
    )
    .unwrap();
    let result = w.t().raw_message(&w.admin, id);
    assert!(matches!(result, Err(EngineError::Damaged(_))));
    assert_eq!(w.alert_kinds(), [AlertKind::MessageDamaged]);
}

/// La mémoire réservée pour lire un message vient de sa taille en base : une base qui le dit plus
/// petit qu'il n'est ne doit pas le faire reconstruire.
#[test]
fn a_message_longer_than_the_database_says_is_refused() {
    let w = World::new();
    w.put(&docs(1));
    let id = ids(&w)[0];
    let db = rusqlite::Connection::open(w.tenant_dir().join("meta.sqlite")).unwrap();
    db.execute("UPDATE messages SET raw_size = 100 WHERE id = ?1", [id.0])
        .unwrap();
    for result in [
        w.t().raw_message(&w.admin, id).map(drop),
        w.t().body_text(&w.admin, id).map(drop),
        w.t().attachment(&w.admin, id, 0).map(drop),
    ] {
        assert!(matches!(result, Err(EngineError::Damaged(_))), "{result:?}");
    }
}

/// Le corps d'un mail se lit, et son extrait se trouve, sans ouvrir ses pièces jointes.
#[test]
fn the_body_is_read_without_the_attachments() {
    let w = World::new();
    w.put(&docs(1));
    w.drain();
    let id = ids(&w)[0];
    let db = rusqlite::Connection::open(w.tenant_dir().join("meta.sqlite")).unwrap();
    // La pièce ne se lit plus : la moindre lecture échouerait.
    let moved = db
        .execute("UPDATE blobs SET entry = entry + 1000 WHERE kind = 2", [])
        .unwrap();
    assert_eq!(moved, 1);
    assert!(w.t().raw_message(&w.admin, id).is_err());
    assert!(
        w.t()
            .body_text(&w.admin, id)
            .unwrap()
            .contains("cherchable")
    );
    let request = SearchRequest {
        text: "cherchable".into(),
        ..Default::default()
    };
    let page = w.t().search(&w.admin, &request).unwrap();
    assert!(page.hits[0].snippet.is_some());
}

/// Le même pack, scellé par une copie du dossier qui a reçu d'autres messages : clé, identifiant et
/// format sont bons, seule l'empreinte trahit l'échange.
#[test]
fn another_version_of_a_sealed_pack_is_a_critical_alert() {
    let w = World::new();
    w.put_one(&mail(1, "commun", vec![]));
    w.drain();
    let World {
        engine,
        clock,
        tenant,
        account,
        archive,
        dir,
        ..
    } = w;
    drop(engine);
    let copy = Arc::new(tempdir());
    let status = std::process::Command::new("cp")
        .args(["-a", &format!("{}/.", dir.path().display())])
        .arg(copy.path())
        .status();
    assert!(status.unwrap().success());
    let resume = |dir: Arc<tempfile::TempDir>| {
        let engine = open(dir.path(), config(&clock)).unwrap();
        World {
            admin: login(&engine, "admin-client"),
            engine,
            clock: clock.clone(),
            tenant,
            account,
            archive,
            dir,
        }
    };
    let grow = |w: &World, seed| {
        let doc = file("d.bin", "application/octet-stream", noise(seed, 90_000));
        w.put_one(&mail(2, "différent", vec![doc]));
        assert_eq!(w.alert_kinds(), []);
        let packs = pack_files(&w.tenant_dir());
        assert_eq!(packs.len(), 1);
        w.tenant_dir().join("packs").join(&packs[0])
    };
    let (mine, other) = (resume(dir), resume(copy));
    let (to, from) = (grow(&mine, 1), grow(&other, 2));
    assert_eq!(to.file_name(), from.file_name());
    fs::copy(from, to).unwrap();
    let mine = mine.reopen();
    let alerts = mine.t().alerts(&mine.admin).unwrap();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].kind, AlertKind::PackDamaged);
    assert_eq!(alerts[0].severity, Severity::Critical);
    assert!(alerts[0].detail.contains("empreinte"), "{alerts:?}");
}

#[test]
fn unknown_packs_are_reported_and_kept() {
    let w = World::new();
    w.put(&docs(2));
    let packs = w.tenant_dir().join("packs");
    let copy = packs.join(format!("{}.pack", PackId::generate()));
    // Un fichier plein que la base n'a jamais vu : la base est plus ancienne que lui.
    let foreign = World::new();
    foreign.put(&[mail(77, "ailleurs", vec![])]);
    let theirs = foreign.tenant_dir().join("packs");
    let name = &pack_files(&foreign.tenant_dir())[0];
    fs::copy(theirs.join(name), &copy).unwrap();
    // Et un fichier coupé avant la fin de son en-tête : il n'a jamais rien contenu.
    let stub = packs.join(format!("{}.pack", PackId::generate()));
    fs::write(&stub, [0; 40]).unwrap();
    let w = w.reopen();
    w.drain();
    assert_eq!(w.alert_kinds(), [AlertKind::PackUnknown]);
    assert!(copy.exists());
    assert!(!stub.exists());
}

#[test]
fn a_lost_or_broken_index_is_rebuilt() {
    let w = World::new();
    let note = file("n.txt", "text/plain", "mirabelle ".repeat(20));
    w.put(&docs(3));
    let id = w.put_one(&mail(50, "x", vec![note]));
    w.check();
    let index = w.tenant_dir().join("index");
    let mut w = w;
    for damage in 0..3 {
        w = w.reopen_with(|c| {
            c.index.verify_checksums = true;
            match damage {
                // Une fusion de l'instance fermée peut encore écrire un instant.
                0 => {
                    let gone = (0..100).any(|_| {
                        let _ = fs::remove_dir_all(&index);
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        !index.exists()
                    });
                    assert!(gone);
                }
                1 => fs::write(index.join("meta.json"), b"{").unwrap(),
                _ => {
                    for entry in fs::read_dir(&index).unwrap() {
                        let path = entry.unwrap().path();
                        if path.extension().is_some_and(|e| e == "term" || e == "idx") {
                            fs::write(&path, [0; 64]).unwrap();
                        }
                    }
                }
            }
        });
        // L'archivage n'attend pas l'index.
        w.put_one(&mail(100 + damage, "nouveau", vec![]));
        w.check();
        assert_eq!(w.find("mirabelle"), [id], "dégât {damage}");
        assert_eq!(w.find("cherchable").len(), 3);
    }
}

/// L'écriture échoue, l'index se rouvre à son dernier état validé, et la file rejoue la suite.
#[test]
fn an_index_that_refuses_a_write_catches_up_by_itself() {
    use std::os::unix::fs::PermissionsExt;
    let w = World::new();
    let first = w.put_one(&mail(1, "chapitre premier", vec![]));
    w.drain();
    let index = w.tenant_dir().join("index");
    let mode = |m| fs::set_permissions(&index, fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    let second = w.put_one(&mail(2, "chapitre second", vec![]));
    let failed = w.t().run_pending(&w.admin);
    assert!(matches!(failed, Err(EngineError::Search(_))), "{failed:?}");
    assert!(w.t().backlog(&w.admin).unwrap().index > 0);
    mode(0o700);
    w.drain();
    let mut found = w.find("chapitre");
    found.sort();
    assert_eq!(found, [first, second]);
    w.check();
}

#[test]
fn a_crash_while_rebuilding_the_index_resumes_the_rebuild() {
    for (point, nth) in [
        ("index.destroyed", 1),
        ("index.requeued", 1),
        ("index.before_commit", 1),
        ("index.committed", 2),
    ] {
        let w = World::new();
        w.put(&docs(5));
        w.check();
        let index = w.tenant_dir().join("index");
        let left = Arc::new(Mutex::new(nth));
        let w = w.reopen_with(|c| {
            fs::write(index.join("meta.json"), b"{").unwrap();
            c.index_batch = 2;
            c.faults = Faults::new(move |p| {
                let mut left = left.lock().unwrap();
                if p == point {
                    *left -= 1;
                    if *left == 0 {
                        return Fault::Crash;
                    }
                }
                Fault::None
            });
        });
        let crashed = w.t().run_pending(&w.admin);
        assert!(matches!(crashed, Err(EngineError::Crashed)), "{point}");
        let w = w.reopen_with(|c| c.index_batch = 2);
        // Des résultats manquent encore, et la recherche le dit.
        let page = w.t().search(&w.admin, &SearchRequest::default()).unwrap();
        assert!(!page.complete && page.total < 5, "{point}");
        assert!(w.t().backlog(&w.admin).unwrap().index > 0);
        w.check();
        assert_eq!(w.find("cherchable").len(), 5, "{point}");
    }
}

#[test]
fn lost_texts_are_extracted_again() {
    let w = World::new();
    let note = file("n.txt", "text/plain", "mirabelle ".repeat(20));
    let id = w.put_one(&mail(1, "x", vec![note]));
    w.check();
    let texts = w.tenant_dir().join("texts.sqlite");
    let w = w.reopen_with(|_| fs::remove_file(&texts).unwrap());
    w.check();
    assert_eq!(w.find("mirabelle"), [id]);
}

#[test]
fn a_part_outlives_the_message_chosen_for_its_extraction() {
    let w = World::with(|c| {
        c.faults = Faults::new(|p| {
            if p == "extract.before" {
                Fault::Crash
            } else {
                Fault::None
            }
        });
    });
    let other = w
        .t()
        .create_archive(&w.admin, w.account, &named("B"))
        .unwrap();
    let note = || vec![file("n.txt", "text/plain", "mirabelle ".repeat(20))];
    put(&w.sink(), other, "INBOX", 0, &[mail(1, "x", note())]).unwrap();
    // Le plus récent est retenu pour l'extraction, puis supprimé avant qu'elle ait lieu.
    w.put(&[mail(2, "y", note())]);
    let crashed = w.t().run_pending(&w.admin);
    assert!(matches!(crashed, Err(EngineError::Crashed)));
    let w = w.reopen();
    assert_eq!(w.t().backlog(&w.admin).unwrap().extraction, 1);
    w.delete(w.archive);
    w.check();
    assert_eq!(w.find("mirabelle").len(), 1);
    let failed = w.t().extraction_failures(&w.admin, None, 10).unwrap();
    assert_eq!(failed, []);
}

#[test]
fn a_damaged_journal_stops_the_journal_not_the_archive() {
    let w = World::new();
    w.put(&docs(1));
    w.drain();
    let journal = w.tenant_dir().join("journal");
    let month = fs::read_dir(&journal)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .unwrap();
    let good = fs::read_to_string(&month).unwrap();
    let bad = good.replacen("\"seq\":2", "\"seq\":9", 1);
    let w = w.reopen_with(|_| fs::write(&month, bad).unwrap());
    let id = w.put_one(&mail(9, "archivé malgré tout", vec![]));
    assert!(w.t().run_pending(&w.admin).is_err());
    assert!(w.t().raw_message(&w.admin, id).is_ok());
    assert!(!w.t().verify_journal(&w.admin).unwrap().is_clean());
    let waiting = w.t().backlog(&w.admin).unwrap().journal;
    assert!(waiting > 0);
    // Le fichier abîmé n'a pas été touché.
    assert!(fs::read_to_string(&month).unwrap().contains("\"seq\":9"));

    // Restauré, le journal reprend où il en était.
    let w = w.reopen_with(|_| fs::write(&month, &good).unwrap());
    w.check();
    assert_eq!(w.t().backlog(&w.admin).unwrap().journal, 0);
    let batches = |k: &&String| **k == "batch_archived";
    let kinds = journal_kinds(&w.tenant_dir());
    assert_eq!(kinds.iter().filter(batches).count(), 2);
}

#[test]
fn an_interrupted_tenant_deletion_is_finished_or_undone() {
    let crash_at = |point: &'static str| {
        move |c: &mut EngineConfig| {
            c.faults = Faults::new(move |p| {
                if p == point {
                    Fault::Crash
                } else {
                    Fault::None
                }
            });
        }
    };
    let w = World::with(crash_at("tenant.before_delete"));
    w.put(&docs(1));
    let result = w.engine.delete_tenant(&root(), w.tenant);
    assert!(matches!(result, Err(EngineError::Crashed)));
    let w = w.reopen_with(crash_at("tenant.key_destroyed"));
    assert_eq!(w.contents()[&w.archive].len(), 1);

    let result = w.engine.delete_tenant(&root(), w.tenant);
    assert!(matches!(result, Err(EngineError::Crashed)));
    let left = w.tenant_dir();
    assert!(left.exists());
    let stranger = w
        .dir
        .path()
        .join("tenants")
        .join(TenantId::generate().to_string());
    fs::create_dir(&stranger).unwrap();
    let World {
        engine, clock, dir, ..
    } = w;
    drop(engine);
    // Rouvert sans se connecter : l'administrateur est parti avec le client.
    let engine = open(dir.path(), config(&clock)).unwrap();
    assert!(!left.exists());
    // Un dossier inconnu n'est jamais effacé.
    assert!(stranger.exists());
    let alerts = engine.alerts(&root()).unwrap();
    let kinds: Vec<_> = alerts.iter().map(|a| a.kind).collect();
    assert_eq!(
        kinds,
        [AlertKind::TenantLeftover, AlertKind::BackupNotConfigured]
    );
}

#[test]
fn a_known_message_purged_in_the_middle_of_a_batch_is_stored_again() {
    // Purge entière juste avant la transaction d'un lot qui croyait le message connu.
    let gate: Arc<Mutex<Option<(TenantHandle, Access)>>> = Arc::default();
    let armed = Arc::clone(&gate);
    let w = World::with(|c| {
        c.faults = Faults::new(move |point| {
            let ready = point == "ingest.before_commit";
            let armed = ready.then(|| armed.lock().unwrap().take()).flatten();
            if let Some((tenant, access)) = armed {
                tenant.run_pending(&access).unwrap();
            }
            Fault::None
        });
    });
    let t = w.t();
    let other = t.create_archive(&w.admin, w.account, &named("B")).unwrap();
    let raws = docs(3);
    w.put(&raws);
    w.delete(w.archive);
    *gate.lock().unwrap() = Some((t, w.admin.clone()));
    let out = put(&w.sink(), other, "INBOX", 0, &raws).unwrap();
    assert!(gate.lock().unwrap().is_none(), "la purge n'a pas eu lieu");
    for outcome in out {
        assert!(matches!(outcome, IngestOutcome::Stored(_)));
    }
    w.check();
    let kept: Vec<_> = w.contents()[&other].iter().map(|(_, h)| *h).collect();
    let expected: Vec<_> = raws.iter().map(|r| BlobHash::of(r)).collect();
    assert_eq!(kept, expected);
}

/// Recréée vide, la base ferait disparaître tout le courrier sans un mot, puis ses sauvegardes à
/// mesure qu'elles expirent.
#[test]
fn a_lost_database_is_never_replaced_by_an_empty_one() {
    for emptied in [false, true] {
        let w = World::new();
        w.put(&docs(3));
        w.check();
        let before = w.contents();
        let files = pack_files(&w.tenant_dir());
        let (other, other_admin, ..) = populate(&w.engine, "voisin");
        let db = w.tenant_dir().join("meta.sqlite");
        let kept = w.dir.path().join("ailleurs.sqlite");
        let mut w = w.reopen_with(|_| {
            fs::rename(&db, &kept).unwrap();
            if emptied {
                fs::write(&db, "").unwrap();
            }
        });
        // Le refus tient au redémarrage suivant.
        for _ in 0..2 {
            let refused = w.engine.tenant(&w.admin, w.tenant);
            assert!(matches!(refused, Err(EngineError::Meta(_))), "{refused:?}");
            let alerts = w.engine.alerts(&root()).unwrap();
            assert_eq!(alerts[0].kind, AlertKind::TenantUnavailable);
            assert_eq!(alerts[0].subject, w.tenant.to_string());
            assert_eq!(
                fs::metadata(&db).ok().map(|m| m.len()),
                emptied.then_some(0)
            );
            assert_eq!(pack_files(&w.tenant_dir()), files);
            w.engine.tenant(&other_admin, other).unwrap();
            w = w.reopen();
        }
        fs::rename(&kept, &db).unwrap();
        assert_eq!(w.contents(), before);
        w.check();
    }
}

/// Deux packs laissés ouverts, et le second qui ne se lit pas un instant : le premier, déjà repris,
/// ne doit pas bloquer les essais suivants.
#[test]
fn a_passing_read_error_does_not_stop_an_archive_for_good() {
    use std::{
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicBool, Ordering},
    };
    let full = Arc::new(AtomicBool::new(false));
    let hook = Arc::clone(&full);
    let w = World::with(|c| {
        c.faults = Faults::new(move |p| {
            if p == "pack.before_flush" && hook.load(Ordering::SeqCst) {
                Fault::DiskFull
            } else {
                Fault::None
            }
        });
    });
    let put_at =
        |w: &World, n: usize| put(&w.sink(), w.archive, "INBOX", n, &[mail(n, "x", vec![])]);
    put_at(&w, 1).unwrap();
    full.store(true, Ordering::SeqCst);
    assert!(put_at(&w, 2).is_err());
    full.store(false, Ordering::SeqCst);
    put_at(&w, 2).unwrap();
    let names = pack_files(&w.tenant_dir());
    assert_eq!(names.len(), 2);
    let second = w.tenant_dir().join("packs").join(&names[1]);
    let mode = |m| fs::set_permissions(&second, fs::Permissions::from_mode(m)).unwrap();
    let w = w.reopen_with(|_| mode(0));
    assert!(put_at(&w, 3).is_err());
    mode(0o600);
    put_at(&w, 3).unwrap();
    w.check();
    assert_eq!(w.contents()[&w.archive].len(), 3);
}

/// Un volume absent ressemble à des clients neufs. Recréés vides, ils rempliraient les sauvegardes
/// de rien, jusqu'à ce que les bonnes expirent.
#[test]
fn tenants_without_a_folder_are_refused_and_never_recreated() {
    for whole_volume in [false, true] {
        let w = World::new();
        w.put(&docs(3));
        w.check();
        let before = w.contents();
        let (other, other_admin, ..) = populate(&w.engine, "voisin");
        let tenants = w.dir.path().join("tenants");
        let missing = if whole_volume {
            tenants.clone()
        } else {
            w.tenant_dir()
        };
        let kept = w.dir.path().join("ailleurs");
        let mut w = w.reopen_with(|_| {
            fs::rename(&missing, &kept).unwrap();
            if whole_volume {
                // Le point de montage, vide.
                fs::create_dir(&tenants).unwrap();
            }
        });
        for _ in 0..2 {
            let refused = w.engine.tenant(&w.admin, w.tenant);
            assert!(matches!(refused, Err(EngineError::Meta(_))), "{refused:?}");
            let neighbour = w.engine.tenant(&other_admin, other);
            assert_eq!(neighbour.is_err(), whole_volume, "{neighbour:?}");
            drop(neighbour);
            let alerts = w.engine.alerts(&root()).unwrap();
            let mut named: Vec<_> = alerts
                .iter()
                .filter(|a| a.kind == AlertKind::TenantUnavailable)
                .map(|a| a.subject.clone())
                .collect();
            named.sort();
            let mut expected = vec![w.tenant.to_string()];
            expected.extend(whole_volume.then(|| other.to_string()));
            expected.sort();
            assert_eq!(named, expected);
            assert!(!w.tenant_dir().exists(), "dossier recréé");
            // Un nouveau client se crée quand même, et ne rouvre pas la porte aux autres.
            let name = format!("neuf {}", fs::read_dir(&tenants).unwrap().count());
            w.engine.create_tenant(&root(), &name).unwrap();
            assert!(w.engine.tenant(&w.admin, w.tenant).is_err());
            w = w.reopen();
        }
        if whole_volume {
            fs::remove_dir_all(&missing).unwrap();
        }
        fs::rename(&kept, &missing).unwrap();
        assert_eq!(w.contents(), before);
        w.engine.tenant(&other_admin, other).unwrap();
        w.check();
    }
}

/// Arrêt juste après l'inscription d'un client : il n'a pas encore de dossier, et n'a rien à perdre.
#[test]
fn an_interrupted_creation_is_finished_at_the_next_start() {
    let witness = |w: &World| w.dir.path().join("creating.json");
    for point in [
        "tenant.before_register",
        "tenant.registered",
        "tenant.created",
    ] {
        let w = World::new();
        assert!(!witness(&w).exists());
        let ids = |w: &World| -> BTreeSet<_> {
            let all = w.engine.control().list_tenants(&root()).unwrap();
            all.into_iter().map(|t| t.id).collect()
        };
        let before = ids(&w);
        let w = w.reopen_with(|c| {
            c.faults = Faults::new(move |p| {
                if p == point {
                    Fault::Crash
                } else {
                    Fault::None
                }
            });
        });
        assert!(w.engine.create_tenant(&root(), "coupé").is_err());
        assert!(witness(&w).exists());
        let w = w.reopen();
        assert!(!witness(&w).exists(), "{point}");
        let created: Vec<_> = ids(&w).difference(&before).copied().collect();
        assert_eq!(
            created.len(),
            usize::from(point != "tenant.before_register")
        );
        if let Some(id) = created.first().copied() {
            let admin = user(&w.engine, id, "admin-coupé", Role::Admin, &[]);
            w.engine.tenant(&admin, id).unwrap();
            // Le témoin ne sert qu'une fois : ce client est maintenant comme les autres.
            let dir = w.dir.path().join("tenants").join(id.to_string());
            let w = w.reopen_with(|_| fs::remove_dir_all(&dir).unwrap());
            assert!(w.engine.tenant(&admin, id).is_err());
            assert!(!dir.exists());
        }
    }
}

/// Le disque refuse le dossier du nouveau client : la création suivante la termine, sans oublier
/// que celle-ci a commencé.
#[test]
fn a_failed_creation_can_be_finished_later() {
    let w = World::new();
    let tenants = w.dir.path().join("tenants");
    let mode = |m| {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tenants, fs::Permissions::from_mode(m)).unwrap();
    };
    mode(0o500);
    assert!(w.engine.create_tenant(&root(), "refusé").is_err());
    assert!(w.engine.create_tenant(&root(), "suivant").is_err());
    mode(0o700);
    w.engine.create_tenant(&root(), "suivant").unwrap();
    let all = w.engine.control().list_tenants(&root()).unwrap();
    assert_eq!(all.len(), 3);
    for t in all {
        w.engine.tenant(&root(), t.id).unwrap();
    }
    assert!(!w.dir.path().join("creating.json").exists());
    // Un nom refusé ne laisse rien derrière lui.
    assert!(w.engine.create_tenant(&root(), "").is_err());
    assert!(!w.dir.path().join("creating.json").exists());
}

/// Coupure pendant le tout premier lot d'un pack : le second bloc a atteint le disque, pas le premier. La
/// base n'en cite rien : ce pack est écarté, sans alerte, et le lot se rejoue.
#[test]
fn a_new_pack_whose_first_block_never_reached_the_disk_is_set_aside() {
    let crash = Faults::new(|point| match point {
        "ingest.before_commit" => Fault::Crash,
        _ => Fault::None,
    });
    let w = World::with(|c| c.compression.block_size = 4 << 10);
    // Un bloc par pièce.
    let doc = |n| file("d.bin", "application/octet-stream", noise(n, 9000));
    let raw = mail(1, "perdu", (0..5).map(doc).collect());
    let w = w.reopen_with(|c| {
        c.compression.block_size = 4 << 10;
        c.faults = crash;
    });
    assert!(put(&w.sink(), w.archive, "INBOX", 0, std::slice::from_ref(&raw)).is_err());
    let packs = w.tenant_dir().join("packs");
    let pack = packs.join(&pack_files(&w.tenant_dir())[0]);
    let w = w.reopen_with(|c| {
        c.compression.block_size = 4 << 10;
        let mut bytes = fs::read(&pack).unwrap();
        assert!(bytes.len() > 20_000);
        bytes[128..4096].fill(0);
        fs::write(&pack, bytes).unwrap();
    });
    w.put(&[raw]);
    w.drain();
    assert_eq!(w.alert_kinds(), []);
    assert!(!pack.exists());
    w.check();
}
