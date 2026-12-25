//! Le support de sauvegarde s'use : ses copies sont relues et refaites, et un dégât n'empêche pas de
//! restaurer tout le reste.

use crate::{backup::*, common::*, helpers::*};
use arcmail_core::PackId;
use arcmail_engine::*;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

fn copy_of(w: &World, copies: &Path, id: PackId) -> PathBuf {
    let dir = copies.join("packs").join(w.tenant.to_string());
    dir.join(format!("{id}.pack"))
}

fn sealed(w: &World) -> Pack {
    let all = packs(w).into_iter();
    let mut cited: Vec<_> = all.filter(|p| p.sealed && p.live_bytes > 0).collect();
    cited.sort_by_key(|p| p.id);
    cited.remove(0)
}

use arcmail_meta::Pack;

/// Dans l'index du pack : aucun message lu au hasard ne le voit.
fn spoil_index(path: &Path) {
    let len = fs::metadata(path).unwrap().len();
    flip(path, usize::try_from(len).unwrap() - 240 - 20);
}

fn accepting() -> RestoreOptions {
    RestoreOptions {
        accept_damage: true,
        ..Default::default()
    }
}

pub fn configured(w: &World, copies: &Path) {
    settings(w, |s| s.backup.destination = Some(copies.to_path_buf()));
}

#[test]
fn a_copy_that_rots_is_found_in_its_turn_and_made_again() {
    let w = filled();
    let copies = on_disk();
    configured(&w, copies.path());
    settings(&w, |s| s.scrub.period_days = 3);
    w.engine.backup(&root(), copies.path()).unwrap();
    let victim = sealed(&w);
    let kept = copy_of(&w, copies.path(), victim.id);
    let good = fs::read(&kept).unwrap();
    spoil_index(&kept);

    let mut repaired = Vec::new();
    for _ in 0..5 {
        w.live(DAY);
        let report = w.engine.backup(&root(), copies.path()).unwrap();
        assert!(report.packs_checked > 0);
        // Ce n'est pas la sauvegarde qui est en faute : elle est entière à la fin.
        assert_eq!(report.warnings, Vec::<String>::new());
        repaired.extend(report.packs_repaired);
    }
    assert_eq!(repaired, [victim.id]);
    assert!(fs::read(&kept).unwrap() == good);
    let seen = w.engine.backup_copies(&root()).unwrap();
    assert_eq!(seen.repaired.len(), 1);
    assert_eq!(
        (seen.repaired[0].pack, seen.repaired[0].tenant),
        (victim.id, w.tenant)
    );
    assert!(seen.damaged.is_empty() && seen.oldest_check.is_some());
    let check = verify_backup(&root(), copies.path(), None, source(&paper_key(&w))).unwrap();
    assert!(check.is_faithful(), "{check:?}");
}

/// Un message tiré au hasard tombe dessus : la copie n'attend pas son tour.
#[test]
fn a_copy_that_does_not_read_back_is_made_again_at_once() {
    let w = filled();
    let copies = on_disk();
    w.engine.backup(&root(), copies.path()).unwrap();
    for pack in packs(&w).into_iter().filter(|p| p.sealed) {
        let len = usize::try_from(pack.size).unwrap();
        flip(&copy_of(&w, copies.path(), pack.id), len / 2);
    }
    w.clock.advance(60);
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(report.warnings, Vec::<String>::new());
    assert!(!report.packs_repaired.is_empty());
    let check = verify_backup(&root(), copies.path(), None, source(&paper_key(&w))).unwrap();
    assert!(check.is_faithful(), "{check:?}");
}

/// Copie disparue ou tronquée : même sort, et l'original est vérifié avant de servir.
#[test]
fn a_missing_copy_comes_back_only_from_a_sound_original() {
    let w = filled();
    let copies = on_disk();
    configured(&w, copies.path());
    w.engine.backup(&root(), copies.path()).unwrap();
    let victim = sealed(&w);
    let kept = copy_of(&w, copies.path(), victim.id);
    fs::remove_file(&kept).unwrap();
    w.clock.advance(60);
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(report.packs_repaired, [victim.id]);

    spoil_index(&kept);
    let bad = fs::read(&kept).unwrap();
    let half = usize::try_from(victim.size).unwrap() / 2;
    flip(&pack_path(&w, victim.id), half);
    settings(&w, |s| s.scrub.period_days = 1);
    w.live(2 * DAY);
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(report.packs_repaired, []);
    assert!(fs::read(&kept).unwrap() == bad, "copie remplacée par pire");
    assert_eq!(w.engine.backup_copies(&root()).unwrap().damaged.len(), 1);
    // L'original réparé, la copie l'est au passage suivant.
    flip(&pack_path(&w, victim.id), half);
    w.live(DAY);
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(report.packs_repaired, [victim.id]);
    assert!(w.engine.backup_copies(&root()).unwrap().damaged.is_empty());
}

#[test]
fn everything_sound_comes_back_despite_a_damaged_pack() {
    for gone in [false, true] {
        let w = filled();
        // Dans d'autres packs que celui qui va s'abîmer.
        for n in 20..24 {
            w.put_one(&with_doc(n, n));
        }
        w.drain();
        let before = w.contents().remove(&w.archive).unwrap();
        let key = paper_key(&w);
        let copies = on_disk();
        w.engine.backup(&root(), copies.path()).unwrap();
        let victim = sealed(&w);
        let kept = copy_of(&w, copies.path(), victim.id);
        if gone {
            fs::remove_file(&kept).unwrap();
        } else {
            flip(&kept, usize::try_from(victim.size).unwrap() / 2);
        }

        let refused = on_disk();
        let plain = restore_backup(&root(), copies.path(), None, refused.path(), source(&key));
        assert!(plain.is_err());
        assert!(!refused.path().join("control.sqlite").exists());

        let target = Arc::new(on_disk());
        let options = accepting();
        let report = restore_backup_with(
            &root(),
            copies.path(),
            None,
            target.path(),
            source(&key),
            &options,
        )
        .unwrap();
        assert!(!report.check.is_faithful());
        let check = &report.check.tenants[0];
        assert!(!check.accepted_problems.is_empty() && check.problems.is_empty());
        let lost = usize::try_from(check.damaged_message_count).unwrap();
        assert!(lost > 0 && lost < before.len(), "{lost}");
        assert_eq!(check.touched.len(), lost);
        assert!(
            check
                .touched
                .iter()
                .all(|t| !t.subject.is_empty() && t.folder == "INBOX")
        );
        let list = fs::read_to_string(&report.touched_lists[0]).unwrap();
        assert!(list.contains(&check.touched[0].subject));

        let back = reopen_restored(target, &key, &w);
        // Dit dès l'ouverture, avant tout contrôle.
        assert!(back.alert_kinds().contains(&AlertKind::MessageDamaged));
        back.drain();
        let t = back.t();
        let listed = list_all(&t, &back.admin, back.archive);
        assert_eq!(listed.len(), before.len());
        let mut unread = 0;
        for (origin, message) in listed {
            match t.raw_message(&back.admin, message) {
                Ok(raw) => {
                    let hash = arcmail_core::BlobHash::of(&raw);
                    assert!(before.contains(&(origin, hash)));
                }
                Err(_) => unread += 1,
            }
        }
        assert_eq!(unread, lost);
        let note = journal_lines(&back.tenant_dir())
            .into_iter()
            .find(|l| l["type"] == "backup_restored")
            .unwrap();
        assert_eq!(note["data"]["accepted_damage"]["messages"], lost);
    }
}

/// Une base réécrite pourrait envoyer un mot de passe ailleurs : aucun accord ne la fait reprendre. Son
/// client manque, les autres reviennent, et sa copie d'avant sert si on la demande.
#[test]
fn a_changed_database_is_never_accepted_but_does_not_stop_the_others() {
    let w = filled();
    let (other, admin2, _, archive2) = populate(&w.engine, "voisin");
    let sink = w
        .engine
        .tenant(&admin2, other)
        .unwrap()
        .sink(&admin2)
        .unwrap();
    put(&sink, archive2, "INBOX", 0, &[mail(900, "voisin", vec![])]).unwrap();
    let key = paper_key(&w);
    let copies = on_disk();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    w.clock.advance(60);
    let second = w.engine.backup(&root(), copies.path()).unwrap();
    let base = second.path.join("tenants").join(w.tenant.to_string());
    flip(&base.join("meta.sqlite"), 5000);
    let restore = |options: &RestoreOptions| {
        let dir = on_disk();
        restore_backup_with(
            &root(),
            copies.path(),
            None,
            dir.path(),
            source(&key),
            options,
        )
    };
    assert!(restore(&RestoreOptions::default()).is_err());
    let report = restore(&accepting()).unwrap();
    assert_eq!(report.check.missing.len(), 1);
    assert_eq!(report.check.missing[0].tenant, w.tenant);
    assert_eq!(
        report.check.missing[0].last_copy,
        Some(first.snapshot.clone())
    );
    assert_eq!(report.check.tenants.len(), 1);
    let report = restore(&RestoreOptions {
        earlier_copies: true,
        ..accepting()
    })
    .unwrap();
    assert_eq!(report.check.earlier[0].snapshot, first.snapshot);
    assert!(report.check.missing.is_empty());
}

#[test]
fn a_damaged_control_database_is_lent_by_the_nearest_backup() {
    let w = filled();
    let key = paper_key(&w);
    let copies = on_disk();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    w.clock.advance(60);
    w.put(&[with_doc(77, 77)]);
    let before = w.contents();
    let second = w.engine.backup(&root(), copies.path()).unwrap();
    flip(&second.path.join("control.sqlite"), 5000);
    let target = Arc::new(on_disk());
    assert!(restore_backup(&root(), copies.path(), None, on_disk().path(), source(&key)).is_err());
    let options = accepting();
    let from = copies.path();
    let report =
        restore_backup_with(&root(), from, None, target.path(), source(&key), &options).unwrap();
    assert!(report.check.accepted_problems[0].contains(&first.snapshot));
    let back = reopen_restored(target, &key, &w);
    // Le courrier est celui de la sauvegarde demandée.
    assert_eq!(back.contents(), before);
}

/// Un client refusé, moteur en marche : même accord, même liste.
#[test]
fn one_tenant_comes_back_despite_a_damaged_pack() {
    let w = filled();
    let copies = on_disk();
    w.engine.backup(&root(), copies.path()).unwrap();
    let victim = sealed(&w);
    flip(
        &copy_of(&w, copies.path(), victim.id),
        usize::try_from(victim.size).unwrap() / 2,
    );
    let (dir, moved) = (w.tenant_dir(), w.dir.path().join("volume"));
    let w = w.reopen_with(|c| {
        small(c);
        fs::rename(&dir, &moved).unwrap();
    });
    let restore = |accept| {
        w.engine
            .restore_tenant_accepting(&root(), w.tenant, copies.path(), None, accept)
    };
    assert!(restore(false).is_err());
    let report = restore(true).unwrap();
    assert!(!report.check.touched.is_empty());
    assert!(report.touched_list.unwrap().is_file());
    assert!(w.alert_kinds().contains(&AlertKind::PackDamaged));
}
