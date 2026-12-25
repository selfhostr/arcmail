//! Une bonne copie ne cède jamais sa place à une moins bonne, et une sauvegarde douteuse ne passe
//! pas pour une réussite.

use crate::{backup::*, common::*, helpers::*};
use arcmail_control::MasterKeySource;
use arcmail_core::PackId;
use arcmail_engine::*;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

fn copy_of(w: &World, copies: &Path, id: PackId) -> PathBuf {
    let dir = copies.join("packs").join(w.tenant.to_string());
    dir.join(format!("{id}.pack"))
}

fn manifest(copies: &Path, snapshot: &str) -> PathBuf {
    copies
        .join("snapshots")
        .join(snapshot)
        .join("manifest.json")
}

/// Contrôle une sauvegarde nommée, et rend le nombre de messages abîmés qu'elle contient.
fn damaged_in(copies: &Path, snapshot: &str, key: MasterKeySource) -> u64 {
    let check = verify_backup(&root(), copies, Some(snapshot), key).unwrap();
    assert!(is_sound(&check), "{snapshot} {check:?}");
    check.tenants.iter().map(|t| t.damaged_message_count).sum()
}

fn backup_alert(w: &World) -> bool {
    let alerts = w.engine.alerts(&root()).unwrap();
    alerts.iter().any(|a| a.kind == AlertKind::BackupFailed)
}

/// Le manifeste précédent ne se lit plus et l'original s'est abîmé : la copie partagée est la
/// dernière bonne.
#[test]
fn a_good_copy_outlives_its_original_without_any_manifest() {
    let w = filled();
    let key = paper_key(&w);
    let copies = on_disk();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    let victim = packs(&w).into_iter().find(|p| p.sealed).unwrap();
    let kept = copy_of(&w, copies.path(), victim.id);
    let good = fs::read(&kept).unwrap();
    let path = manifest(copies.path(), &first.snapshot);
    let readable = fs::read(&path).unwrap();
    fs::write(&path, "{").unwrap();
    flip(&pack_path(&w, victim.id), good.len() / 2);

    w.clock.advance(60);
    let second = w.engine.backup(&root(), copies.path()).unwrap();
    assert!(fs::read(&kept).unwrap() == good, "bonne copie remplacée");
    assert_eq!(second.packs_damaged, []);
    assert_eq!(damaged_in(copies.path(), &second.snapshot, source(&key)), 0);
    // Une sauvegarde perdue ne se dit pas seulement dans un journal technique.
    assert!(backup_alert(&w));
    fs::write(&path, readable).unwrap();
    assert_eq!(damaged_in(copies.path(), &first.snapshot, source(&key)), 0);
    w.clock.advance(60);
    w.engine.backup(&root(), copies.path()).unwrap();
    assert!(!backup_alert(&w));
}

/// Le journal garde pour toujours la trace d'une heure confirmée puis reculée, ou d'un rapport de contrôle
/// perdu. Il accepte l'écriture, donc ne se remplace pas : les sauvegardes doivent rester complètes
/// et les anciennes expirer.
#[test]
fn a_lasting_trace_in_the_journal_does_not_make_backups_incomplete_for_ever() {
    for clock in [true, false] {
        let w = filled();
        settings(&w, |s| s.backup.keep_days = 3);
        let key = paper_key(&w);
        let copies = on_disk();
        let first = w.engine.backup(&root(), copies.path()).unwrap();
        w.drain();
        if clock {
            w.live(DAY);
            w.put_one(&with_doc(49, 50));
            w.drain();
            w.clock.advance(-600);
            confirm_clock(&w);
            w.put_one(&with_doc(50, 50));
            w.drain();
        } else {
            task(&w, MaintenanceTask::Scrub);
            fs::remove_dir_all(w.tenant_dir().join("journal/scrub")).unwrap();
        }
        assert!(!w.t().verify_journal(&w.admin).unwrap().is_clean());
        assert!(w.t().replace_journal(&w.admin).is_err());
        w.clock.advance(5 * DAY);
        let second = w.engine.backup(&root(), copies.path()).unwrap();
        assert_eq!(second.warnings, Vec::<String>::new());
        assert_eq!(second.expired, [first.snapshot]);
        assert!(!backup_alert(&w));
        assert_eq!(damaged_in(copies.path(), &second.snapshot, source(&key)), 0);
    }
}

/// Un journal qui refuse l'écriture, lui, se remplace : d'ici là, aucune ancienne copie n'expire.
#[test]
fn a_blocked_journal_makes_backups_incomplete_until_it_is_replaced() {
    let w = filled();
    settings(&w, |s| s.backup.keep_days = 3);
    let copies = on_disk();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    w.drain();
    let month = w.tenant_dir().join("journal/2026-12.jsonl");
    let text = fs::read_to_string(&month).unwrap();
    let w = w.reopen_with(|c| {
        small(c);
        fs::write(&month, text.replacen("archive", "ardoise", 1)).unwrap();
    });
    w.clock.advance(5 * DAY);
    let second = w.engine.backup(&root(), copies.path()).unwrap();
    assert!(second.expired.is_empty() && backup_alert(&w));
    w.t().replace_journal(&w.admin).unwrap();
    w.clock.advance(5 * DAY);
    let third = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(third.expired, [first.snapshot, second.snapshot]);
    assert!(!backup_alert(&w));
}

/// Une instance restaurée reprend un pack resté ouvert et le remplit d'autre chose : même nom,
/// autre contenu, même dossier de sauvegarde.
#[test]
fn two_versions_of_a_pack_do_not_overwrite_each_other() {
    for extra in [5, 7] {
        let w = World::with(small);
        w.put(&[with_doc(0, 0)]);
        w.drain();
        let key = paper_key(&w);
        let copies = on_disk();
        let first = w.engine.backup(&root(), copies.path()).unwrap();
        let open = packs(&w);
        assert!(open.len() == 1 && !open[0].sealed);
        let fill = |w: &World, from: usize, count: usize| {
            let batch: Vec<_> = (from..from + count).map(|i| with_doc(i, i)).collect();
            put(&w.sink(), w.archive, "INBOX", from, &batch).unwrap();
            w.drain();
            let sealed = packs(w).into_iter().find(|p| p.id == open[0].id).unwrap();
            assert!(sealed.sealed);
        };
        fill(&w, 10, 5);
        w.clock.advance(60);
        let second = w.engine.backup(&root(), copies.path()).unwrap();

        let target = Arc::new(on_disk());
        let name = Some(first.snapshot.as_str());
        restore_backup(&root(), copies.path(), name, target.path(), source(&key)).unwrap();
        let restored = reopen_restored(target, &key, &w);
        fill(&restored, 50, extra);
        restored
            .engine
            .resume_backups(&root(), copies.path())
            .unwrap();
        restored.clock.advance(60);
        let third = restored.engine.backup(&root(), copies.path()).unwrap();
        restored.clock.advance(60);
        let fourth = restored.engine.backup(&root(), copies.path()).unwrap();
        for snapshot in [&first, &second, &third, &fourth] {
            let lost = damaged_in(copies.path(), &snapshot.snapshot, source(&key));
            assert_eq!(lost, 0, "{extra} {}", snapshot.snapshot);
        }
        let into = Arc::new(on_disk());
        let name = Some(third.snapshot.as_str());
        restore_backup(&root(), copies.path(), name, into.path(), source(&key)).unwrap();
        let again = reopen_restored(into, &key, &w);
        assert_eq!(again.contents(), restored.contents());
    }
}

#[test]
fn a_damaged_copy_is_not_replaced_by_a_worse_one() {
    let w = filled();
    let key = paper_key(&w);
    let victim = packs(&w).into_iter().find(|p| p.sealed).unwrap();
    let (path, size) = (
        pack_path(&w, victim.id),
        usize::try_from(victim.size).unwrap(),
    );
    flip(&path, size / 4);
    let copies = on_disk();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    let lost = damaged_in(copies.path(), &first.snapshot, source(&key));
    let kept = copy_of(&w, copies.path(), victim.id);
    let before = fs::read(&kept).unwrap();

    let own = |report: &BackupReport| {
        let dir = report.path.join("tenants").join(w.tenant.to_string());
        dir.join("packs").join(format!("{}.pack", victim.id))
    };

    // Inchangé : rien de plus à garder.
    w.clock.advance(60);
    let same = w.engine.backup(&root(), copies.path()).unwrap();
    assert!(!own(&same).exists());

    flip(&path, size * 3 / 4);
    w.clock.advance(60);
    let second = w.engine.backup(&root(), copies.path()).unwrap();
    assert!(fs::read(&kept).unwrap() == before, "copie remplacée");
    assert!(own(&second).is_file());
    let worse = damaged_in(copies.path(), &second.snapshot, source(&key));
    assert!(worse >= lost, "{worse} {lost}");
    assert_eq!(
        damaged_in(copies.path(), &first.snapshot, source(&key)),
        lost
    );

    // Réparé, l'original remplace la copie abîmée pour toutes les sauvegardes.
    flip(&path, size / 4);
    flip(&path, size * 3 / 4);
    w.clock.advance(60);
    let healed = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(healed.packs_damaged, []);
    assert_eq!(damaged_in(copies.path(), &healed.snapshot, source(&key)), 0);
}

/// Une base qui se contredit donne une copie que la restauration refuse : elle ne doit pas faire
/// partir les sauvegardes d'avant.
#[test]
fn an_inconsistent_database_does_not_age_out_the_good_backups() {
    let w = filled();
    settings(&w, |s| s.backup.keep_days = 3);
    let key = paper_key(&w);
    let copies = on_disk();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    let db = rusqlite::Connection::open(w.tenant_dir().join("meta.sqlite")).unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys = OFF;
         INSERT INTO message_blobs (message_id, blob_id) VALUES (999999, 999999);",
    )
    .unwrap();
    w.live(5 * DAY);
    let second = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(second.expired, Vec::<String>::new());
    assert!(!second.warnings.is_empty());
    assert!(backup_alert(&w));
    let status = w.engine.backup_status(&root()).unwrap();
    assert!(matches!(status.last_outcome, Some(TaskOutcome::Partial(_))));
    assert!(status.last_success_at < status.last_finished_at);
    assert_eq!(damaged_in(copies.path(), &first.snapshot, source(&key)), 0);

    db.execute("DELETE FROM message_blobs WHERE message_id = 999999", [])
        .unwrap();
    w.live(5 * DAY);
    let third = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(third.expired, [first.snapshot, second.snapshot]);
    assert!(!backup_alert(&w));
    assert_eq!(damaged_in(copies.path(), &third.snapshot, source(&key)), 0);
}

/// Le support a menti : ce qu'il rend n'est pas ce qu'on lui a écrit. La nouvelle sauvegarde n'en
/// remplace aucune, et la suivante ne se fie pas à sa copie.
#[test]
fn a_backup_that_does_not_read_back_expires_nothing() {
    let trap = Trap::default();
    let w = World::with(|c| {
        small(c);
        c.faults = trap.faults();
    });
    settings(&w, |s| s.backup.keep_days = 3);
    let key = paper_key(&w);
    let copies = on_disk();
    w.put(&[with_doc(0, 0)]);
    w.drain();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    let batch: Vec<_> = (10..22).map(|i| with_doc(i, i)).collect();
    put(&w.sink(), w.archive, "INBOX", 10, &batch).unwrap();
    w.drain();
    let victim = packs(&w).into_iter().find(|p| p.sealed).unwrap();
    let kept = copy_of(&w, copies.path(), victim.id);
    let middle = usize::try_from(victim.size / 2).unwrap();
    let target = kept.clone();
    trap.set("backup.pack_copied", move || flip(&target, middle));

    w.live(5 * DAY);
    let second = w.engine.backup(&root(), copies.path()).unwrap();
    assert!(!trap.is_set());
    assert_eq!(second.expired, Vec::<String>::new());
    assert_eq!(second.packs_damaged, [victim.id]);
    assert!(backup_alert(&w));
    assert_eq!(damaged_in(copies.path(), &first.snapshot, source(&key)), 0);

    w.live(5 * DAY);
    let third = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(third.packs_damaged, []);
    assert_eq!(third.expired, [first.snapshot, second.snapshot]);
    assert!(!backup_alert(&w));
    assert_eq!(damaged_in(copies.path(), &third.snapshot, source(&key)), 0);
}

/// Entre la liste des fichiers du journal et leur copie, un administrateur remplace le journal : le
/// nouveau porte le même nom que l'ancien.
#[test]
fn a_journal_replaced_during_its_copy_is_copied_again() {
    let trap = Trap::default();
    let w = World::new();
    for n in 0..6 {
        put(&w.sink(), w.archive, "INBOX", n, &[mail(n, "x", vec![])]).unwrap();
        w.drain();
    }
    let month = w.tenant_dir().join("journal/2026-12.jsonl");
    let w = w.reopen_with(|c| {
        c.faults = trap.faults();
        let text = fs::read_to_string(&month).unwrap();
        fs::write(&month, text.replacen("\"seq\":2", "\"seq\":9", 1)).unwrap();
    });
    let copies = on_disk();
    let (t, admin) = (w.t(), w.admin.clone());
    trap.set("backup.tenant_database", move || {
        t.replace_journal(&admin).unwrap();
    });
    let torn = w.engine.backup(&root(), copies.path());
    assert!(!trap.is_set());
    assert!(torn.is_err(), "ancien journal absent : {torn:?}");
    assert!(list_backups(&root(), copies.path()).unwrap().is_empty());
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    let journal = report
        .path
        .join("tenants")
        .join(w.tenant.to_string())
        .join("journal");
    assert!(journal.join("replaced/0001/2026-12.jsonl").is_file());
    let key = paper_key(&w);
    assert_eq!(damaged_in(copies.path(), &report.snapshot, source(&key)), 0);
}

/// Sans le verrou de livraison, le journal copié contiendrait des événements que la base copiée
/// croit encore à livrer, ou n'a jamais vus.
#[test]
fn nothing_reaches_the_journal_between_the_two_copies() {
    let trap = Trap::default();
    let w = World::with(|c| {
        small(c);
        c.faults = trap.faults();
    });
    w.put(&[mail(1, "en attente", vec![])]);
    let before = w.contents();
    let (sender, receiver) = std::sync::mpsc::channel();
    let (t, sink, admin, archive) = (w.t(), w.sink(), w.admin.clone(), w.archive);
    trap.set("backup.database_copied", move || {
        let late = std::thread::spawn(move || {
            // L'archivage, lui, n'attend pas la fin de la copie.
            put(&sink, archive, "INBOX", 500, &[mail(500, "tard", vec![])]).unwrap();
            sender.send(()).unwrap();
            t.run_pending(&admin).unwrap();
        });
        receiver.recv_timeout(Duration::from_secs(20)).unwrap();
        // Largement de quoi livrer, si rien ne l'empêchait.
        std::thread::sleep(Duration::from_millis(500));
        assert!(!late.is_finished(), "livré pendant la copie");
    });
    let copies = on_disk();
    w.engine.backup(&root(), copies.path()).unwrap();
    assert!(!trap.is_set());
    let key = paper_key(&w);
    let target = Arc::new(on_disk());
    restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    let restored = reopen_restored(target, &key, &w);
    assert_eq!(restored.contents(), before);
    restored.check();
    w.check();
}

#[test]
fn an_unreadable_newest_backup_is_not_skipped_in_silence() {
    let w = filled();
    let key = paper_key(&w);
    let copies = on_disk();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    w.put_one(&mail(500, "seulement dans la seconde", vec![]));
    w.clock.advance(DAY);
    let second = w.engine.backup(&root(), copies.path()).unwrap();
    fs::write(manifest(copies.path(), &second.snapshot), "{").unwrap();

    let target = on_disk();
    let into = |n: &str| target.path().join(n);
    let refused = restore_backup(&root(), copies.path(), None, &into("a"), source(&key));
    match refused {
        Err(EngineError::BackupUnusable { snapshot, .. }) => assert_eq!(snapshot, second.snapshot),
        other => panic!("{other:?}"),
    }
    assert!(verify_backup(&root(), copies.path(), None, source(&key)).is_err());
    // Choisie en connaissance de cause.
    let name = Some(first.snapshot.as_str());
    restore_backup(&root(), copies.path(), name, &into("b"), source(&key)).unwrap();
}

#[test]
fn a_backup_that_panics_is_a_recorded_failure() {
    let w = World::with(|c| {
        c.faults = Faults::new(|p| {
            assert!(p != "backup.started", "panique voulue par l'essai");
            Fault::None
        });
    });
    let copies = on_disk();
    assert!(w.engine.backup(&root(), copies.path()).is_err());
    let status = w.engine.backup_status(&root()).unwrap();
    assert_eq!((status.failures, status.running_since), (1, None));
    assert!(backup_alert(&w));
}

/// Un jeton révoqué, une session fermée ou un utilisateur retiré depuis la sauvegarde ne reviennent pas
/// en silence avec elle.
#[test]
fn a_restore_does_not_bring_back_withdrawn_accesses_in_silence() {
    use arcmail_control::{NewApiToken, NewUser, Role};
    let w = filled();
    let key = paper_key(&w);
    let control = w.engine.control();
    let new = NewUser {
        login: "parti",
        password: PASSWORD,
    };
    let gone = control.create_user(&root(), new, false).unwrap();
    let new = NewApiToken {
        name: "volé",
        role: Role::Auditor,
        accounts: &[],
        expires_at: None,
    };
    let (token, secret) = control.create_api_token(&w.admin, w.tenant, new).unwrap();
    let session = control.login("admin-client", PASSWORD, "essai").unwrap();
    let copies = on_disk();
    w.engine.backup(&root(), copies.path()).unwrap();
    control.revoke_api_token(&w.admin, w.tenant, token).unwrap();
    control.logout(session.secret.expose()).unwrap();
    control.delete_user(&root(), gone).unwrap();

    let target = Arc::new(on_disk());
    let report = restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    assert!(report.access.users.iter().any(|u| u.login == "parti"));
    assert_eq!(report.access.tokens[0].id, token);
    let back = reopen_restored(target, &key, &w);
    let control = back.engine.control();
    assert!(control.authenticate(secret.expose()).is_err());
    assert!(control.authenticate(session.secret.expose()).is_err());
    let told = || {
        let mut all = back.engine.alerts(&root()).unwrap().into_iter();
        all.find(|a| a.kind == AlertKind::AccessRestored)
    };
    let alert = told().unwrap();
    assert!(alert.detail.contains("1 jeton"), "{}", alert.detail);
    control.settle_restored_access(&root(), &[]).unwrap();
    assert!(told().is_none());
    assert!(control.authenticate(secret.expose()).is_err());
}
