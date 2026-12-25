use crate::{common::*, helpers::*};
use arcmail_control::{MasterKeySource, Secret};
use arcmail_engine::*;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempDir;

/// La clé telle que l'administrateur l'a notée.
pub fn paper_key(w: &World) -> String {
    let secret = w.engine.control().export_master_key(&root()).unwrap();
    secret.expose().to_owned()
}

pub fn source(key: &str) -> MasterKeySource {
    MasterKeySource::Value(Secret::new(key.to_owned()))
}

pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push(path);
        }
    }
    out.sort();
    out
}

pub fn filled() -> World {
    let w = World::with(small);
    w.put(&(0..12).map(|i| with_doc(i, i)).collect::<Vec<_>>());
    w.drain();
    w
}

/// Ouvre un dossier restauré avec la clé notée, sans fichier de clé.
pub fn reopen_restored(dir: Arc<TempDir>, key: &str, w: &World) -> World {
    // Mêmes réglages que l'original.
    let mut c = config(&w.clock);
    small(&mut c);
    let engine = Engine::open(dir.path(), source(key), c).unwrap();
    let admin = login(&engine, "admin-client");
    World {
        engine,
        clock: w.clock.clone(),
        tenant: w.tenant,
        admin,
        account: w.account,
        archive: w.archive,
        dir,
    }
}

#[test]
fn everything_comes_back_after_losing_the_data_folder() {
    let w = filled();
    let (second, admin2, _, archive2) = populate(&w.engine, "voisin");
    let t2 = w.engine.tenant(&admin2, second).unwrap();
    let sink2 = t2.sink(&admin2).unwrap();
    put(&sink2, archive2, "INBOX", 0, &[mail(900, "voisin", vec![])]).unwrap();
    let before = (w.contents(), contents(&t2, &admin2));
    let key = paper_key(&w);
    let copies = on_disk();
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!((report.tenants, report.warnings.len()), (2, 0));
    assert!(report.packs_copied > 0 && report.packs_damaged.is_empty());
    assert!(report.reminder.contains("clé maître"));
    // Écrit après : pas dans la sauvegarde.
    w.put_one(&mail(500, "trop tard", vec![]));

    let check = verify_backup(&root(), copies.path(), None, source(&key)).unwrap();
    assert!(check.is_faithful(), "{check:?}");
    assert_eq!(check.key_fingerprint, report.key_fingerprint);

    // Le dossier d'origine disparaît, clé comprise.
    let lost = w.dir.path().to_path_buf();
    drop((t2, sink2, w));
    assert!(!lost.exists());

    let target = Arc::new(on_disk());
    let restored =
        restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    assert!(restored.check.is_faithful());
    let clock = Clock::new();
    let engine = Engine::open(target.path(), source(&key), config(&clock)).unwrap();
    for (name, expected) in [("client", &before.0), ("voisin", &before.1)] {
        let admin = login(&engine, &format!("admin-{name}"));
        let id = engine
            .control()
            .list_tenants(&root())
            .unwrap()
            .into_iter()
            .find(|t| t.name == name)
            .unwrap()
            .id;
        let t = engine.tenant(&admin, id).unwrap();
        assert_eq!(&contents(&t, &admin), expected, "{name}");
        t.run_pending(&admin).unwrap();
        assert_eq!(t.alerts(&admin).unwrap(), []);
        let dir = target.path().join("tenants").join(id.to_string());
        check_tenant(&t, &admin, &dir);
        let kinds = journal_kinds(&dir);
        assert!(kinds.contains(&"backup_restored".into()), "{kinds:?}");
    }
}

#[test]
fn the_master_key_is_never_in_a_backup() {
    let w = filled();
    let key = paper_key(&w);
    let copies = on_disk();
    w.engine.backup(&root(), copies.path()).unwrap();
    let raw = fs::read(w.dir.path().join("master.key")).unwrap();
    let raw = raw.trim_ascii();
    for path in files(copies.path()) {
        let bytes = fs::read(&path).unwrap();
        for secret in [key.as_bytes(), raw] {
            let found = bytes.windows(secret.len()).any(|s| s == secret);
            assert!(!found, "clé dans {}", path.display());
        }
        assert!(!path.to_string_lossy().contains("master"));
    }
    let manifest = files(copies.path())
        .into_iter()
        .find(|p| p.ends_with("manifest.json"))
        .unwrap();
    let text = fs::read_to_string(manifest).unwrap();
    for word in ["clé maître", "index", "texts.sqlite", "key_fingerprint"] {
        assert!(text.contains(word), "{word}");
    }
}

#[test]
fn sealed_packs_are_copied_once() {
    let w = filled();
    let copies = on_disk();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    let second = w.engine.backup(&root(), copies.path()).unwrap();
    assert_ne!(first.snapshot, second.snapshot);
    assert_eq!(
        (second.packs_copied, second.packs_reused),
        (0, first.packs_copied)
    );
    w.put(&(20..32).map(|i| with_doc(i, i)).collect::<Vec<_>>());
    w.clock.advance(3600);
    let third = w.engine.backup(&root(), copies.path()).unwrap();
    assert!(third.packs_copied > 0 && third.packs_reused >= first.packs_copied);
    let key = paper_key(&w);
    for snapshot in list_backups(&root(), copies.path()).unwrap() {
        assert_eq!(snapshot.problem, None);
        let name = Some(snapshot.name.as_str());
        let check = verify_backup(&root(), copies.path(), name, source(&key)).unwrap();
        assert!(is_sound(&check), "{check:?}");
    }
}

#[test]
fn any_change_is_seen_and_never_restored() {
    let w = filled();
    let key = paper_key(&w);
    let copies = on_disk();
    w.engine.backup(&root(), copies.path()).unwrap();
    let target = on_disk();
    let mut seen = 0;
    for path in files(copies.path()) {
        if path.ends_with("lock") || path.ends_with("arcmail-backup.json") {
            continue;
        }
        let what = path.display();
        let original = fs::read(&path).unwrap();
        let faithful = || {
            let check = verify_backup(&root(), copies.path(), None, source(&key));
            check.is_ok_and(|c| c.is_faithful())
        };
        flip(&path, original.len() / 2);
        assert!(!faithful(), "{what} modifié sans qu'on le voie");
        let into = target.path().join(seen.to_string());
        let restored = restore_backup(&root(), copies.path(), None, &into, source(&key));
        assert!(restored.is_err(), "{what} restauré");
        assert!(!into.join("control.sqlite").exists());

        fs::remove_file(&path).unwrap();
        assert!(!faithful(), "{what} absent sans qu'on le voie");
        fs::write(&path, &original).unwrap();
        assert!(faithful());
        seen += 1;
    }
    assert!(seen >= 7, "{seen}");

    // Une restauration à moitié faite ne s'ouvre pas comme une instance neuve.
    let half = (0..seen)
        .map(|n| target.path().join(n.to_string()))
        .find(|d| d.join("tenants").is_dir())
        .unwrap();
    assert!(Engine::open(&half, source(&key), config(&w.clock)).is_err());

    // Un fichier en trop est signalé aussi.
    let snapshot = files(copies.path())
        .into_iter()
        .find(|p| p.ends_with("manifest.json"))
        .unwrap();
    fs::write(snapshot.with_file_name("intrus"), "x").unwrap();
    let check = verify_backup(&root(), copies.path(), None, source(&key)).unwrap();
    assert!(!check.is_faithful());
}

/// Un manifeste réécrit avec soin, aux empreintes toujours justes, reste un faux.
#[test]
fn a_coherent_but_rewritten_manifest_is_refused() {
    let w = filled();
    let key = paper_key(&w);
    let copies = on_disk();
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    let path = report.path.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["created_at"] = (NOW - DAY).into();
    fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    let check = verify_backup(&root(), copies.path(), None, source(&key));
    assert!(
        matches!(check, Err(EngineError::BackupUnusable { .. })),
        "{check:?}"
    );
}

/// Entre la copie de la base et celle des packs, tout ce que la base cite est supprimé, purgé et
/// compacté. La sauvegarde garde l'état du moment où elle a commencé.
#[test]
fn packs_wait_for_the_backup_before_they_go() {
    let trap = Trap::default();
    let w = World::with(|c| {
        small(c);
        c.faults = trap.faults();
    });
    let b = half_dead(&w);
    let before = w.contents();
    let copies = on_disk();
    let (t, admin) = (w.t(), w.admin.clone());
    trap.set("backup.tenant_database", move || {
        t.run_maintenance(&admin, MaintenanceTask::Compact).unwrap();
        t.delete_archive(&admin, b).unwrap();
        t.run_pending(&admin).unwrap();
    });
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    assert!(!trap.is_set());
    assert_eq!(report.packs_damaged, []);
    let key = paper_key(&w);
    let target = Arc::new(on_disk());
    restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    let restored = reopen_restored(target, &key, &w);
    assert_eq!(restored.contents(), before);
    // Ce qui attendait la fin de la sauvegarde est effacé ensuite.
    w.drain();
    assert_eq!(pack_files(&w.tenant_dir()).len(), 0);
    w.check();
}

#[test]
fn the_wrong_key_and_the_wrong_places_are_refused() {
    let w = filled();
    let copies = on_disk();
    w.engine.backup(&root(), copies.path()).unwrap();
    let other = World::new();
    let wrong = paper_key(&other);
    assert!(verify_backup(&root(), copies.path(), None, source(&wrong)).is_err());
    let key = paper_key(&w);
    // Dossier non vide, sauvegarde inconnue, chemin qui sort du dossier.
    let used = on_disk();
    fs::write(used.path().join("a"), "a").unwrap();
    assert!(restore_backup(&root(), copies.path(), None, used.path(), source(&key)).is_err());
    assert_eq!(fs::read_dir(used.path()).unwrap().count(), 1);
    for name in ["inconnue", "../snapshots", ""] {
        assert!(verify_backup(&root(), copies.path(), Some(name), source(&key)).is_err());
    }

    let refused = |engine: &Engine, dir: &Path| {
        let result = engine.backup(&root(), dir);
        assert!(matches!(result, Err(EngineError::Backup(_))), "{result:?}");
    };
    refused(&w.engine, &w.dir.path().join("tenants"));
    refused(&w.engine, &copies.path().join("absent"));
    refused(&w.engine, used.path());
    refused(&other.engine, copies.path());
    let alerts = w.engine.alerts(&root()).unwrap();
    assert_eq!(alerts[0].kind, AlertKind::BackupFailed);
    w.engine.backup(&root(), copies.path()).unwrap();
    assert!(w.engine.alerts(&root()).unwrap().is_empty());
}

#[test]
fn a_deleted_archive_leaves_the_backups_after_the_delay() {
    let w = World::with(small);
    settings(&w, |s| s.backup.keep_days = 7);
    let (owner, [other]) = account(&w, "parti");
    put(
        &w.sink(),
        other,
        "INBOX",
        0,
        &[with_doc(700, 700), with_doc(701, 701)],
    )
    .unwrap();
    w.t().delete_account(&w.admin, owner).unwrap();
    let b = half_dead(&w);
    let old: Vec<_> = packs(&w).iter().map(|p| p.id).collect();
    let copies = on_disk();
    let copied = |id: &arcmail_core::PackId| {
        let dir = copies.path().join("packs").join(w.tenant.to_string());
        dir.join(format!("{id}.pack")).is_file()
    };
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    assert!(old.iter().any(copied));
    task(&w, MaintenanceTask::Compact);
    w.live(6 * DAY);
    let kept = w.engine.backup(&root(), copies.path()).unwrap();
    assert!(kept.expired.is_empty() && old.iter().any(copied));
    w.live(2 * DAY);
    let last = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(last.expired, [first.snapshot]);
    let live: Vec<_> = packs(&w).iter().map(|p| p.id).collect();
    for id in old.iter().filter(|id| !live.contains(id)) {
        assert!(!copied(id), "{id} encore dans les sauvegardes");
    }
    let key = paper_key(&w);
    let check = verify_backup(&root(), copies.path(), None, source(&key)).unwrap();
    assert!(check.is_faithful(), "{check:?}");
    assert_eq!(w.contents()[&b].len(), 6);

    // Ni l'archive ni le compte supprimés ne reviennent avec la restauration.
    let target = Arc::new(on_disk());
    restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    let restored = reopen_restored(target, &key, &w);
    assert_eq!(restored.contents(), w.contents());
    let accounts = restored.t().accounts(&restored.admin).unwrap();
    assert_eq!(accounts.len(), 1);
    restored.check();
}

/// Faite pendant que l'horloge avançait, une sauvegarde passerait un an pour la plus récente.
#[test]
fn the_latest_backup_is_the_last_one_made_whatever_its_date() {
    let w = World::with(small);
    settings(&w, |s| s.backup.keep_days = 7);
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    let copies = on_disk();
    w.clock.jump(365 * DAY);
    let wrong = w.engine.backup(&root(), copies.path()).unwrap();
    w.clock.advance(-365 * DAY);
    w.live(DAY);
    w.put_one(&mail(2, "après la correction", vec![]));
    w.drain();
    let right = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(right.warnings, Vec::<String>::new());
    let before = w.contents();
    let key = paper_key(&w);
    let target = Arc::new(on_disk());
    let report = restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    assert_eq!(report.check.snapshot, right.snapshot);
    assert_eq!(reopen_restored(target, &key, &w).contents(), before);

    // Elle expire aussi à son tour, comme si elle datait de la suivante.
    w.live(7 * DAY);
    let kept = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(kept.expired, Vec::<String>::new());
    w.live(DAY);
    let last = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(last.expired, [wrong.snapshot, right.snapshot]);
}

/// L'horloge saute de cent jours, puis on la corrige : aucune copie n'a vieilli.
#[test]
fn a_clock_ahead_expires_no_backup() {
    let w = World::with(small);
    settings(&w, |s| s.backup.keep_days = 7);
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    let copies = on_disk();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    w.clock.jump(100 * DAY);
    let wrong = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(wrong.expired, Vec::<String>::new());
    assert!(wrong.warnings.iter().any(|w| w.contains("horloge")));
    assert!(w.alert_kinds().contains(&AlertKind::ClockUnconfirmed));
    let after = verify_backup(&root(), copies.path(), None, source(&paper_key(&w))).unwrap();
    assert!(after.is_faithful(), "{after:?}");

    w.clock.advance(-99 * DAY);
    let right = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!((right.expired.len(), right.warnings.len()), (0, 0));
    assert_eq!(list_backups(&root(), copies.path()).unwrap().len(), 3);

    // Un long arrêt, cette fois : l'heure confirmée, les anciennes expirent.
    w.clock.jump(100 * DAY);
    confirm_clock(&w);
    let last = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(last.expired, [first.snapshot, right.snapshot]);
}

#[test]
fn a_known_damage_is_told_apart_from_a_bad_copy() {
    let w = filled();
    let victim = packs(&w).into_iter().find(|p| p.sealed).unwrap();
    flip(
        &pack_path(&w, victim.id),
        usize::try_from(victim.size / 2).unwrap(),
    );
    let copies = on_disk();
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(report.packs_damaged, [victim.id]);
    let key = paper_key(&w);
    let check = verify_backup(&root(), copies.path(), None, source(&key)).unwrap();
    assert!(check.is_faithful(), "{check:?}");
    let tenant = &check.tenants[0];
    assert!(!tenant.known_problems.is_empty() && tenant.damaged_message_count > 0);
    // Ce qui reste se restaure quand même.
    let target = Arc::new(on_disk());
    restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    let restored = reopen_restored(target, &key, &w);
    let t = restored.t();
    let all = list_all(&t, &restored.admin, restored.archive);
    let readable = all
        .iter()
        .filter(|(_, m)| t.raw_message(&restored.admin, *m).is_ok())
        .count();
    let lost = usize::try_from(tenant.damaged_message_count).unwrap();
    assert_eq!((all.len(), readable), (12, 12 - lost));
}

/// Sans exécuteur ni planificateur : l'alerte ne dépend pas de la boucle qui sauvegarde.
#[test]
fn a_late_backup_shows_even_if_nothing_runs() {
    let w = filled();
    let alerts = || w.engine.alerts(&root()).unwrap();
    let kinds = || alerts().iter().map(|a| a.kind).collect::<Vec<_>>();
    // Rien de réglé : dit une fois pour l'instance, sans gravité, et pas chez les clients.
    assert_eq!(kinds(), [AlertKind::BackupNotConfigured]);
    assert_eq!(alerts()[0].severity, Severity::Info);
    assert_eq!(alerts()[0].count, 1);
    assert_eq!(w.alert_kinds(), []);

    // Réglée mais jamais lancée.
    let copies = on_disk();
    settings(&w, |s| {
        s.backup.destination = Some(copies.path().to_path_buf())
    });
    assert_eq!(kinds(), []);
    w.clock.advance(2 * DAY - 1);
    settings(&w, |s| s.backup.keep_days = 9);
    assert_eq!(kinds(), []);
    w.clock.advance(1);
    assert_eq!(kinds(), [AlertKind::BackupLate]);
    assert_eq!(alerts()[0].severity, Severity::Warning);
    assert!(alerts()[0].detail.contains("aucune sauvegarde réussie"));

    // Une réussite l'efface, son âge la ramène, même entretien désactivé ou moteur rouvert.
    w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(kinds(), []);
    settings(&w, |s| s.enabled = false);
    w.clock.advance(2 * DAY);
    let w = w.reopen();
    let late = w.engine.alerts(&root()).unwrap();
    assert_eq!(late.len(), 1);
    assert_eq!(late[0].kind, AlertKind::BackupLate);
    assert_eq!(late[0].first_at, late[0].last_at);
    assert!(late[0].detail.contains("2026-12-"), "{}", late[0].detail);
    assert!(late[0].detail.contains("désactivé"), "{}", late[0].detail);

    // Des réglages illisibles ne rendent pas la question muette.
    fs::write(w.dir.path().join("maintenance.json"), "{").unwrap();
    let broken = w.engine.alerts(&root()).unwrap();
    assert_eq!(broken[0].kind, AlertKind::BackupLate);
}

/// Trop long pour la suite : cent sauvegardes sur un vrai disque. Le mécanisme est vérifié par
/// `locks::tests::a_shared_lock_is_released_at_once`. À lancer avec
/// `cargo test -p arcmail-engine --test maintenance -- --ignored backups_follow`.
#[test]
#[ignore = "une minute sur disque"]
fn backups_follow_one_another_while_processes_start() {
    let w = World::new();
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    let copies = on_disk();
    while_launching(|| {
        for _ in 0..100 {
            w.engine.backup(&root(), copies.path()).unwrap();
        }
    });
}

/// Ramène la base d'un client à la version 1 du schéma.
fn downgrade(meta: &Path) {
    let v1 = include_str!("../../../meta/src/schema_v1.sql");
    let start = v1.find("CREATE TABLE legal_holds").unwrap();
    let holds = &v1[start..start + v1[start..].find(");").unwrap() + 2];
    let conn = rusqlite::Connection::open(meta).unwrap();
    conn.execute_batch(&format!(
        "ALTER TABLE archives DROP COLUMN import_only; DROP TABLE legal_holds; {holds}
         DROP TABLE cleanup_policies; DROP TABLE cleanup_runs; DROP TABLE cleanup_marks;
         DROP TABLE server_removals; DROP TABLE backup_mark;
         DROP TABLE expiry_policy; DROP TABLE expiry_runs; DROP TABLE expired_messages;
         ALTER TABLE sync_runs DROP COLUMN expired;
         PRAGMA user_version = 1;"
    ))
    .unwrap();
}

#[test]
fn a_tenant_that_cannot_be_copied_stays_closed_and_a_backup_drops_the_copies() {
    let w = filled();
    let (other, ..) = populate(&w.engine, "voisin");
    let (clock, dir, tenant) = (w.clock.clone(), Arc::clone(&w.dir), w.tenant);
    drop(w);
    let base = dir
        .path()
        .join("tenants")
        .join(other.to_string())
        .join("meta.sqlite");
    downgrade(&base);
    // Un dossier à la place du fichier provisoire : la copie échoue.
    let partial = base.with_file_name("meta.sqlite.avant-migration.partial");
    fs::create_dir(&partial).unwrap();

    let engine = open(dir.path(), config(&clock)).unwrap();
    assert!(engine.tenant(&root(), tenant).is_ok());
    let refused = engine.tenant(&root(), other).err().unwrap().to_string();
    assert!(refused.contains("octets nécessaires"), "{refused}");
    let alerts = engine.alerts(&root()).unwrap();
    assert!(
        alerts
            .iter()
            .any(|a| a.kind == AlertKind::TenantUnavailable)
    );

    fs::remove_dir(&partial).unwrap();
    engine.tenant(&root(), other).unwrap();
    let copy = base.with_file_name("meta.sqlite.avant-migration");
    let control = dir.path().join("control.sqlite.avant-migration");
    fs::write(&control, "copie").unwrap();
    assert!(copy.exists());
    let copies = on_disk();
    engine.backup(&root(), copies.path()).unwrap();
    assert!(!copy.exists() && !control.exists());
}
