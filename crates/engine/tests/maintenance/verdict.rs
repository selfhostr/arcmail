//! « Fidèle » veut dire que rien ne manque par rapport à la dernière sauvegarde.

use crate::{backup::*, common::*, copies::configured, helpers::*};
use arcmail_engine::*;
use std::{fs, path::Path};

fn restore(w: &World, copies: &Path, name: Option<&str>, accept: bool) -> Result<RestoreReport> {
    let options = RestoreOptions {
        accept_damage: accept,
        ..Default::default()
    };
    let (dir, key) = (on_disk(), paper_key(w));
    restore_backup_with(&root(), copies, name, dir.path(), source(&key), &options)
}

/// Deux sauvegardes, trois messages arrivés entre les deux.
fn two(w: &World, copies: &Path) -> (BackupReport, BackupReport) {
    let first = w.engine.backup(&root(), copies).unwrap();
    w.clock.advance(3 * 3600);
    w.put(&(500..503).map(|n| with_doc(n, n)).collect::<Vec<_>>());
    w.drain();
    (first, w.engine.backup(&root(), copies).unwrap())
}

#[test]
fn an_older_backup_is_never_taken_in_silence() {
    let w = filled();
    let copies = on_disk();
    let (first, second) = two(&w, copies.path());
    let last = restore(&w, copies.path(), None, false).unwrap().check;
    assert_eq!((last.is_faithful(), &last.newer[..]), (true, &[][..]));

    let older = restore(&w, copies.path(), Some(&first.snapshot), false).unwrap();
    let verdict = older.check.verdict();
    assert_eq!(verdict.outcome, Outcome::Incomplete);
    assert_eq!(older.check.newer[0].snapshot, second.snapshot);
    assert_eq!(older.check.newer[0].lost_messages, Some(3));
    assert!(verdict.reasons[0].contains("3 h après"), "{verdict:?}");

    // La contrôler n'est pas la restaurer : elle est saine, et l'écart est dit.
    let name = Some(&first.snapshot[..]);
    let sound = verify_backup(&root(), copies.path(), name, source(&paper_key(&w))).unwrap();
    assert!(sound.is_faithful(), "{:?}", sound.verdict());
    let told = sound.warnings.iter().any(|t| t.contains(&second.snapshot));
    assert!(told, "{:?}", sound.warnings);

    // La dernière ne dit plus ce qu'elle contenait, de quatre façons.
    let manifest = second.path.join("manifest.json");
    let seal = second.path.join("manifest.seal");
    let (text, sealed) = (fs::read(&manifest).unwrap(), fs::read(&seal).unwrap());
    let spoil: [&dyn Fn(); 4] = [
        &|| fs::remove_file(&manifest).unwrap(),
        &|| fs::write(&manifest, &text[..text.len() / 2]).unwrap(),
        &|| flip(&seal, 40),
        &|| fs::remove_file(&seal).unwrap(),
    ];
    for (n, spoil) in spoil.iter().enumerate() {
        spoil();
        for accept in [false, true] {
            match restore(&w, copies.path(), None, accept) {
                Err(EngineError::BackupUnusable {
                    snapshot, other, ..
                }) => {
                    assert_eq!(snapshot, second.snapshot, "{n}");
                    assert_eq!(other.as_ref(), Some(&first.snapshot), "{n}");
                }
                other => panic!("{n} : {other:?}"),
            }
        }
        // Nommée, l'autre revient, et ce n'est pas passé sous silence.
        let named = restore(&w, copies.path(), Some(&first.snapshot), false).unwrap();
        let verdict = named.check.verdict();
        assert_eq!(verdict.outcome, Outcome::Incomplete, "{n}");
        assert!(verdict.reasons[0].contains(&second.snapshot), "{verdict:?}");
        fs::write(&manifest, &text).unwrap();
        fs::write(&seal, &sealed).unwrap();
    }
    // Ce que la ligne de commande montre avant de demander confirmation.
    let chosen = choose_backup(&root(), copies.path(), None).unwrap();
    assert_eq!((chosen.info.name, chosen.newer), (second.snapshot, vec![]));
    let chosen = choose_backup(&root(), copies.path(), Some(&first.snapshot)).unwrap();
    assert_eq!(chosen.newer.len(), 1);
}

/// Sans sceau qui le couvre, un journal coupé net ne se voit pas à la relecture.
#[test]
fn a_lost_journal_is_never_called_faithful() {
    let w = filled();
    let copies = on_disk();
    let made = w.engine.backup(&root(), copies.path()).unwrap();
    let journal = made.path.join("tenants").join(w.tenant.to_string());
    let journal = files(&journal.join("journal"))
        .into_iter()
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .unwrap();
    let text = fs::read_to_string(&journal).unwrap();
    let line = text.find('\n').unwrap() + 1;
    let spoil: [&dyn Fn(); 3] = [
        &|| fs::remove_file(&journal).unwrap(),
        &|| fs::write(&journal, "").unwrap(),
        &|| fs::write(&journal, &text[..line]).unwrap(),
    ];
    for (n, spoil) in spoil.iter().enumerate() {
        spoil();
        assert!(restore(&w, copies.path(), None, false).is_err());
        let check = restore(&w, copies.path(), None, true).unwrap().check;
        let verdict = check.verdict();
        assert_eq!(verdict.outcome, Outcome::Incomplete, "{n}");
        assert!(verdict.reasons[0].contains("journal"), "{verdict:?}");
        assert_eq!(check.tenants[0].damaged_files.len(), 1);
        fs::write(&journal, &text).unwrap();
    }
    let whole = restore(&w, copies.path(), None, true).unwrap();
    assert!(whole.check.is_faithful());
}

#[test]
fn a_backup_with_a_hole_says_so() {
    let w = filled();
    let copies = on_disk();
    let good = w.engine.backup(&root(), copies.path()).unwrap();
    assert!(good.verdict().is_faithful());
    w.put(&[with_doc(600, 600)]);
    w.drain();
    let victim = packs(&w).into_iter().find(|p| !p.sealed).unwrap();
    let half = usize::try_from(victim.size).unwrap() / 2;
    flip(&pack_path(&w, victim.id), half);
    w.clock.advance(60);
    let verdict = w.engine.backup(&root(), copies.path()).unwrap().verdict();
    assert_eq!(verdict.outcome, Outcome::Incomplete);
    assert!(!verdict.reasons.is_empty());
}

/// Un client remis depuis une copie nommée, alors qu'une plus récente existe.
#[test]
fn one_tenant_from_an_older_copy_is_told_too() {
    let w = filled();
    let copies = on_disk();
    let (first, second) = two(&w, copies.path());
    let (dir, moved) = (w.tenant_dir(), w.dir.path().join("volume"));
    let w = w.reopen_with(|c| {
        small(c);
        fs::rename(&dir, &moved).unwrap();
    });
    let name = Some(first.snapshot.as_str());
    let report = w
        .engine
        .restore_tenant(&root(), w.tenant, copies.path(), name);
    let report = report.unwrap();
    assert_eq!(report.newer[0].snapshot, second.snapshot);
    assert_eq!(report.newer[0].lost_messages, Some(3));
    assert_eq!(report.verdict().outcome, Outcome::Incomplete);
}

/// Les fichiers propres à une sauvegarde n'ont pas de double : leur usure se dit avant qu'on en ait besoin.
#[test]
fn a_kept_backup_that_rots_is_found_in_its_turn() {
    let w = filled();
    let copies = on_disk();
    configured(&w, copies.path());
    settings(&w, |s| s.scrub.period_days = 3);
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    let base = first.path.join("tenants").join(w.tenant.to_string());
    let base = base.join("meta.sqlite");
    flip(&base, 5000);
    let mut found = None;
    for day in 1..=4 {
        w.live(DAY);
        let report = w.engine.backup(&root(), copies.path()).unwrap();
        // Celle de ce jour n'y est pour rien.
        assert!(report.verdict().is_faithful(), "{report:?}");
        if !report.snapshots_damaged.is_empty() {
            assert_eq!(
                report.snapshots_damaged,
                std::slice::from_ref(&first.snapshot)
            );
            assert!(report.warnings.iter().any(|t| t.contains("meta.sqlite")));
            found = found.or(Some(day));
        }
    }
    assert!(found.is_some_and(|day| day <= 3), "{found:?}");
    let seen = w.engine.backup_copies(&root()).unwrap();
    assert_eq!(
        seen.damaged_snapshots,
        std::slice::from_ref(&first.snapshot)
    );
    let alerts = w.engine.alerts(&root()).unwrap();
    assert!(alerts.iter().any(|a| a.kind == AlertKind::BackupFailed));
    // Relue bonne, il n'y a plus rien à en dire.
    flip(&base, 5000);
    w.live(DAY);
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(report.snapshots_damaged, Vec::<String>::new());
}
