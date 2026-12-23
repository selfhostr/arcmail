//! Perte acceptée : les sauvegardes redeviennent complètes, et rien d'autre ne change.

use crate::{backup::*, common::*, helpers::*};
use arcmail_core::PackId;
use arcmail_engine::*;
use std::{fs, path::Path};

/// Un client dont un pack scellé, parmi d'autres, s'est abîmé avant toute sauvegarde. Petits
/// blocs : un seul dégât n'emporte pas tout le pack.
fn wounded(remove: bool) -> (World, PackId) {
    let config = |c: &mut EngineConfig| {
        small(c);
        c.compression.block_size = 8 << 10;
    };
    let w = World::with(config);
    settings(&w, |s| s.backup.keep_days = 3);
    for lot in [0..6, 6..12] {
        let mails: Vec<_> = lot.clone().map(|i| with_doc(i, i)).collect();
        put(&w.sink(), w.archive, "INBOX", lot.start, &mails).unwrap();
    }
    w.drain();
    let victim = packs(&w).into_iter().find(|p| p.sealed).unwrap();
    let path = pack_path(&w, victim.id);
    if remove {
        fs::remove_file(&path).unwrap();
    } else {
        flip(&path, usize::try_from(victim.size / 4).unwrap());
    }
    // Rouvert : rien ne doit venir du cache.
    (w.reopen_with(config), victim.id)
}

fn next_backup(w: &World, copies: &Path) -> BackupReport {
    w.live(5 * DAY);
    w.engine.backup(&root(), copies).unwrap()
}

fn failing(w: &World) -> bool {
    let alerts = w.engine.alerts(&root()).unwrap();
    alerts.iter().any(|a| a.kind == AlertKind::BackupFailed)
}

#[test]
fn an_accepted_loss_lets_old_backups_expire_and_erases_nothing() {
    for remove in [false, true] {
        let (w, pack) = wounded(remove);
        // Un même message dans deux archives : touché une fois, dans les deux.
        let other = w
            .t()
            .create_archive(&w.admin, w.account, &named("B"))
            .unwrap();
        put(&w.sink(), other, "INBOX", 0, &[with_doc(0, 0)]).unwrap();
        w.drain();
        let copies = on_disk();
        let first = next_backup(&w, copies.path());
        let second = next_backup(&w, copies.path());
        assert!(second.expired.is_empty() && failing(&w));
        assert_eq!(second.packs_damaged, [pack]);
        assert_eq!(second.accepted_losses, []);

        let loss = w.t().pack_loss(&root(), pack).unwrap();
        assert!(!loss.problems.is_empty() && loss.contents > 0);
        let readable = |archive| {
            let all = list_all(&w.t(), &w.admin, archive);
            let ok = |m| w.t().raw_message(&w.admin, m).is_ok();
            (all.len(), all.iter().filter(|(_, m)| ok(*m)).count())
        };
        let lost = |archive| {
            let (all, ok) = readable(archive);
            u64::try_from(all - ok).unwrap()
        };
        // Exactement ce que la lecture de chaque message constate.
        let mut expected: Vec<_> = [w.archive, other]
            .map(|archive| ArchiveLoss {
                archive,
                messages: lost(archive),
            })
            .into();
        expected.retain(|l| l.messages > 0);
        assert_eq!(loss.archives, expected);
        assert_eq!(loss.messages, lost(w.archive));

        let before = (pack_files(&w.tenant_dir()), readable(w.archive));
        let accepted = w
            .t()
            .accept_pack_loss(&root(), pack, &loss.confirmation)
            .unwrap();
        assert_eq!(accepted.messages, loss.messages);
        assert_eq!(accepted.archives, loss.archives);
        assert_eq!(before, (pack_files(&w.tenant_dir()), readable(w.archive)));

        // Elle tient au redémarrage, et le journal la garde.
        let w = w.reopen_with(small);
        let kept = w.t().accepted_losses(&root()).unwrap();
        assert_eq!(kept, std::slice::from_ref(&accepted));
        w.drain();
        let line = journal_lines(&w.tenant_dir())
            .into_iter()
            .find(|l| l["type"] == "pack_loss_accepted")
            .unwrap();
        assert_eq!(line["data"]["pack"], pack.to_string());
        assert_eq!(line["data"]["messages"], loss.messages);
        assert_eq!(line["actor"]["kind"], "operator");

        let third = next_backup(&w, copies.path());
        assert_eq!(third.expired, [first.snapshot, second.snapshot]);
        assert_eq!(
            (&third.warnings[..], &third.packs_damaged[..]),
            (&[][..], &[][..])
        );
        assert_eq!(
            third.accepted_losses,
            [BackupLoss {
                tenant: w.tenant,
                pack,
                messages: loss.messages,
                accepted_at: accepted.accepted_at,
            }]
        );
        assert!(!failing(&w));
        match w.engine.backup_status(&root()).unwrap().last_outcome {
            Some(TaskOutcome::Done(text)) => assert!(text.contains("perte acceptée"), "{text}"),
            other => panic!("{other:?}"),
        }
        // La copie dit toujours ce qui manque, et le client aussi.
        let key = paper_key(&w);
        let check = verify_backup(&root(), copies.path(), None, source(&key)).unwrap();
        assert!(check.is_faithful(), "{check:?}");
        assert_eq!(check.tenants[0].damaged_message_count, loss.messages);
        assert!(w.t().pack_loss(&root(), pack).is_ok());
        assert!(w.alert_kinds().contains(&AlertKind::MessageDamaged));
    }
}

#[test]
fn only_the_described_loss_is_accepted_and_only_by_the_operator() {
    let (w, pack) = wounded(false);
    let t = w.t();
    assert!(matches!(
        t.pack_loss(&w.admin, pack),
        Err(EngineError::Forbidden)
    ));
    let loss = t.pack_loss(&root(), pack).unwrap();
    assert!(matches!(
        t.accept_pack_loss(&w.admin, pack, &loss.confirmation),
        Err(EngineError::Forbidden)
    ));
    assert!(matches!(
        t.accepted_losses(&w.admin),
        Err(EngineError::Forbidden)
    ));
    for wrong in ["", "oui", &loss.confirmation[1..]] {
        assert!(matches!(
            t.accept_pack_loss(&root(), pack, wrong),
            Err(EngineError::Conflict(_))
        ));
    }
    let unknown = t.pack_loss(&root(), PackId::generate());
    assert!(matches!(unknown, Err(EngineError::NotFound)));
    let healthy = packs(&w).into_iter().find(|p| p.id != pack).unwrap();
    let nothing = t.pack_loss(&root(), healthy.id);
    assert!(matches!(nothing, Err(EngineError::Invalid(_))));
    assert_eq!(t.accepted_losses(&root()).unwrap(), []);
    w.drain();
    let kinds = journal_kinds(&w.tenant_dir());
    assert!(!kinds.iter().any(|k| k == "pack_loss_accepted"));
}

/// Le pack continue de se dégrader : ce n'est plus la perte acceptée.
#[test]
fn a_greater_loss_is_not_the_accepted_one() {
    let (w, pack) = wounded(false);
    let copies = on_disk();
    let first = next_backup(&w, copies.path());
    let loss = w.t().pack_loss(&root(), pack).unwrap();
    let path = pack_path(&w, pack);
    let size = usize::try_from(fs::metadata(&path).unwrap().len()).unwrap();
    flip(&path, size * 3 / 4);
    let greater = w.t().pack_loss(&root(), pack).unwrap();
    assert!(greater.contents > loss.contents, "{greater:?} {loss:?}");
    // La confirmation d'avant ne vaut plus.
    let stale = w.t().accept_pack_loss(&root(), pack, &loss.confirmation);
    assert!(matches!(stale, Err(EngineError::Conflict(_))));
    flip(&path, size * 3 / 4);
    w.t()
        .accept_pack_loss(&root(), pack, &loss.confirmation)
        .unwrap();
    flip(&path, size * 3 / 4);
    let second = next_backup(&w, copies.path());
    assert_eq!(
        (second.expired.len(), &second.packs_damaged[..]),
        (0, &[pack][..])
    );
    assert!(failing(&w));
    // Une perte moindre, elle, est couverte.
    w.t()
        .accept_pack_loss(&root(), pack, &greater.confirmation)
        .unwrap();
    flip(&path, size * 3 / 4);
    let third = next_backup(&w, copies.path());
    assert_eq!(third.accepted_losses.len(), 1);
    assert_eq!(third.expired, [first.snapshot, second.snapshot]);
}

/// Le fichier revient, par un contrôle ou par une sauvegarde : le pack reprend sa place normale, et
/// une nouvelle perte serait à accepter de nouveau.
#[test]
fn a_pack_that_reads_again_is_no_longer_a_loss() {
    for by_backup in [false, true] {
        let (w, pack) = wounded(false);
        let copies = on_disk();
        let loss = w.t().pack_loss(&root(), pack).unwrap();
        w.t()
            .accept_pack_loss(&root(), pack, &loss.confirmation)
            .unwrap();
        let with_loss = next_backup(&w, copies.path());
        assert_eq!(with_loss.accepted_losses.len(), 1);
        let path = pack_path(&w, pack);
        let quarter = usize::try_from(fs::metadata(&path).unwrap().len() / 4).unwrap();
        flip(&path, quarter);
        if !by_backup {
            task(&w, MaintenanceTask::Scrub);
            assert_eq!(w.t().accepted_losses(&root()).unwrap(), []);
        }
        let healed = next_backup(&w, copies.path());
        assert_eq!(w.t().accepted_losses(&root()).unwrap(), []);
        assert_eq!(
            (healed.accepted_losses.len(), healed.packs_damaged.len()),
            (0, 0)
        );
        let key = paper_key(&w);
        let check = verify_backup(&root(), copies.path(), None, source(&key)).unwrap();
        assert_eq!(check.tenants[0].damaged_message_count, 0);
        flip(&path, quarter);
        assert!(w.t().pack_loss(&root(), pack).is_ok());
        assert_eq!(w.t().accepted_losses(&root()).unwrap(), []);
    }
}

#[test]
fn an_accepted_loss_leaves_with_its_pack_and_survives_a_crash() {
    let bomb = Bomb::default();
    let (w, pack) = wounded(false);
    let w = w.reopen_with(|c| {
        small(c);
        c.faults = bomb.faults();
    });
    let loss = w.t().pack_loss(&root(), pack).unwrap();
    bomb.arm("loss.recorded", 1);
    let cut = w.t().accept_pack_loss(&root(), pack, &loss.confirmation);
    assert!(bomb.hit() && matches!(cut, Err(EngineError::Crashed)));
    // Le journal en parle, mais rien n'est accepté : à refaire, sans dégât.
    let w = w.reopen_with(small);
    assert_eq!(w.t().accepted_losses(&root()).unwrap(), []);
    w.t()
        .accept_pack_loss(&root(), pack, &loss.confirmation)
        .unwrap();
    assert_eq!(w.t().accepted_losses(&root()).unwrap().len(), 1);
    w.delete(w.archive);
    w.drain();
    task(&w, MaintenanceTask::Scrub);
    assert_eq!(w.t().accepted_losses(&root()).unwrap(), []);
    w.check();
}
