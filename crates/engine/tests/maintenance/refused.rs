//! Client refusé : les autres restent sauvegardés, ses copies restent, et il en revient.

use crate::{backup::*, common::*, helpers::*};
use arcmail_control::{Access, Role};
use arcmail_core::{ArchiveId, IngestSink, TenantId};
use arcmail_engine::*;
use arcmail_meta::MetaDb;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempDir;

/// Le second client de l'instance.
struct Other {
    tenant: TenantId,
    archive: ArchiveId,
}

impl Other {
    fn admin(&self, w: &World) -> Access {
        login(&w.engine, "admin-voisin")
    }

    fn handle(&self, w: &World) -> TenantHandle {
        w.engine.tenant(&self.admin(w), self.tenant).unwrap()
    }

    fn put(&self, w: &World, n: usize) {
        let (t, admin) = (self.handle(w), self.admin(w));
        let sink = t.sink(&admin).unwrap();
        put(&sink, self.archive, "INBOX", n, &[with_doc(n, n)]).unwrap();
        t.run_pending(&admin).unwrap();
    }

    fn contents(&self, w: &World) -> Contents {
        contents(&self.handle(w), &self.admin(w))
    }
}

/// Deux clients avec du courrier, et une semaine de garde.
fn pair() -> (World, Other) {
    let w = filled();
    settings(&w, |s| s.backup.keep_days = 7);
    let (tenant, _, _, archive) = populate(&w.engine, "voisin");
    let other = Other { tenant, archive };
    for n in 800..806 {
        other.put(&w, n);
    }
    (w, other)
}

/// Le temps passe, serveur allumé : chaque client qui s'ouvre voit l'heure avancer.
fn live(w: &World, days: i64) {
    for _ in 0..days {
        w.clock.advance(DAY);
        for tenant in w.engine.control().list_tenants(&root()).unwrap() {
            if let Ok(tenant) = w.engine.tenant(&root(), tenant.id) {
                tenant.clock(&root()).unwrap();
            }
        }
    }
}

fn next_backup(w: &World, copies: &Path, days: i64) -> BackupReport {
    live(w, days);
    w.engine.backup(&root(), copies).unwrap()
}

fn aside(w: &World) -> PathBuf {
    w.dir.path().join("ailleurs")
}

/// Le dossier du client disparaît, comme un volume non monté.
fn hide(w: World) -> World {
    let (from, to) = (w.tenant_dir(), aside(&w));
    w.reopen_with(|c| {
        small(c);
        fs::rename(&from, &to).unwrap();
    })
}

/// Et revient, intact.
fn bring_back(w: World) -> World {
    let (from, to) = (aside(&w), w.tenant_dir());
    w.reopen_with(|c| {
        small(c);
        fs::rename(&from, &to).unwrap();
    })
}

fn failing(w: &World) -> Option<String> {
    let alerts = w.engine.alerts(&root()).unwrap();
    let found = alerts
        .into_iter()
        .find(|a| a.kind == AlertKind::BackupFailed);
    found.map(|a| a.detail)
}

/// Sauvegardes d'où ce client se relit en entier.
fn copies_of(copies: &Path, key: &str, tenant: TenantId) -> usize {
    let all = list_backups(&root(), copies).unwrap();
    let good = all.iter().filter(|s| {
        let check = verify_backup(&root(), copies, Some(&s.name), source(key)).unwrap();
        let mut tenants = check.tenants.iter();
        assert_eq!(check.problems, Vec::<String>::new());
        tenants.any(|t| t.tenant == tenant && t.problems.is_empty() && t.messages > 0)
    });
    good.count()
}

#[test]
fn a_refused_tenant_does_not_stop_the_backup_of_the_others() {
    let (w, other) = pair();
    let key = paper_key(&w);
    let copies = on_disk();
    next_backup(&w, copies.path(), 0);
    next_backup(&w, copies.path(), 1);
    assert_eq!(failing(&w), None);
    let w = hide(w);
    for n in 0..4 {
        other.put(&w, 900 + n);
        next_backup(&w, copies.path(), 5);
        let detail = failing(&w).expect("alerte levée");
        assert!(detail.contains(&w.tenant.to_string()), "{detail}");
        assert!(!detail.contains(&other.tenant.to_string()), "{detail}");
        let status = w.engine.backup_status(&root()).unwrap();
        let outcome = status.last_outcome.unwrap();
        assert!(matches!(outcome, TaskOutcome::Partial(_)), "{outcome:?}");
    }
    // Vingt jours plus tard : les siennes sont toutes là, les anciennes des autres non.
    assert_eq!(copies_of(copies.path(), &key, w.tenant), 2);
    assert_eq!(copies_of(copies.path(), &key, other.tenant), 2);
}

fn names(copies: &Path) -> Vec<String> {
    let all = list_backups(&root(), copies).unwrap();
    all.into_iter().map(|s| s.name).collect()
}

fn shared_packs(copies: &Path, tenant: TenantId) -> usize {
    let dir = copies.join("packs").join(tenant.to_string());
    fs::read_dir(dir).map_or(0, Iterator::count)
}

/// Le client refusé est nommé, avec sa dernière copie, partout où quelqu'un regarde.
#[test]
fn an_incomplete_backup_names_what_it_lacks() {
    let (w, other) = pair();
    let key = paper_key(&w);
    let copies = on_disk();
    let whole = next_backup(&w, copies.path(), 0);
    assert_eq!((whole.tenants, &whole.missing[..]), (2, &[][..]));
    let w = hide(w);
    let partial = next_backup(&w, copies.path(), 1);
    assert_eq!(partial.tenants, 1);
    let [missing] = &partial.missing[..] else {
        panic!("{:?}", partial.missing);
    };
    assert_eq!(missing.tenant, w.tenant);
    assert_eq!(missing.last_copy.as_ref(), Some(&whole.snapshot));
    assert!(missing.reason.contains("absent ou vide"), "{missing}");
    assert!(partial.warnings.iter().any(|t| t.contains(&whole.snapshot)));

    let listed = list_backups(&root(), copies.path()).unwrap();
    let lacking: Vec<_> = listed.iter().map(|s| s.missing.clone()).collect();
    assert_eq!(lacking, [vec![], vec![w.tenant]]);
    let check = verify_backup(&root(), copies.path(), None, source(&key)).unwrap();
    assert_eq!(check.missing, partial.missing);
    assert!(!check.is_faithful() && check.problems.is_empty());
    assert_eq!(check.tenants.len(), 1);
    assert_eq!(check.tenants[0].tenant, other.tenant);
    assert!(check.tenants[0].problems.is_empty());
}

/// Son dossier a disparu pendant que le client était ouvert : la même chose, sans l'ouverture.
#[test]
fn a_tenant_that_cannot_be_copied_does_not_stop_the_others() {
    let (w, other) = pair();
    let copies = on_disk();
    let whole = next_backup(&w, copies.path(), 0);
    w.t();
    fs::rename(w.tenant_dir(), aside(&w)).unwrap();
    let partial = next_backup(&w, copies.path(), 1);
    let missing: Vec<_> = partial.missing.iter().map(|m| m.tenant).collect();
    assert_eq!((partial.tenants, &missing[..]), (1, &[w.tenant][..]));
    assert_eq!(partial.missing[0].last_copy, Some(whole.snapshot));
    let work = partial.path.join("tenants");
    let saved: Vec<_> = fs::read_dir(work).unwrap().collect();
    assert_eq!(saved.len(), 1);
    assert!(!other.contents(&w).is_empty());
}

/// Une sauvegarde qui n'aurait aucun client passerait pour la plus récente.
#[test]
fn a_backup_without_any_tenant_is_not_published() {
    let w = filled();
    settings(&w, |s| s.backup.keep_days = 1);
    let copies = on_disk();
    let whole = next_backup(&w, copies.path(), 0);
    let w = hide(w);
    w.clock.advance(10 * DAY);
    let refused = w.engine.backup(&root(), copies.path());
    assert!(
        matches!(refused, Err(EngineError::Backup(_))),
        "{refused:?}"
    );
    assert!(failing(&w).is_some());
    assert_eq!(names(copies.path()), [whole.snapshot]);
}

/// Revenu, le client a encore une durée de garde pour s'apercevoir que ce n'est pas la bonne copie.
#[test]
fn copies_of_a_tenant_expire_again_after_it_comes_back() {
    let (w, other) = pair();
    let key = paper_key(&w);
    let copies = on_disk();
    let first = next_backup(&w, copies.path(), 0);
    let w = hide(w);
    // Une rotation entre-temps : la copie réduite s'ouvre toujours avec la clé de son époque.
    w.engine
        .control()
        .rotate_master_key(&root(), |_| {})
        .unwrap();
    let packs = shared_packs(copies.path(), w.tenant);
    for days in [6, 6] {
        next_backup(&w, copies.path(), days);
    }
    // La première a expiré : il n'en reste que lui.
    let reduced = format!("{}-garde", first.snapshot);
    assert_eq!(names(copies.path())[0], reduced);
    let check = verify_backup(&root(), copies.path(), Some(&reduced), source(&key)).unwrap();
    assert_eq!(check.problems, Vec::<String>::new());
    let there: Vec<_> = check.tenants.iter().map(|t| t.tenant).collect();
    let gone: Vec<_> = check.missing.iter().map(|t| t.tenant).collect();
    assert_eq!((there, gone), (vec![w.tenant], vec![other.tenant]));
    assert_eq!(shared_packs(copies.path(), w.tenant), packs);

    let w = bring_back(w);
    // Absent douze jours, il ne sait pas si l'horloge avance : rien n'expire avant qu'on le dise.
    let unsure = next_backup(&w, copies.path(), 0);
    assert!(unsure.expired.is_empty() && unsure.warnings[0].contains("horloge"));
    confirm_clock(&w);
    for (days, kept) in [(1, true), (5, true), (2, false)] {
        let report = next_backup(&w, copies.path(), days);
        assert_eq!(report.warnings, Vec::<String>::new());
        assert_eq!(names(copies.path()).contains(&reduced), kept, "{days}");
    }
    assert_eq!(failing(&w), None);
    let key = paper_key(&w);
    let last = verify_backup(&root(), copies.path(), None, source(&key)).unwrap();
    assert!(last.is_faithful());
}

/// Un pack que plus aucun manifeste ne cite est peut-être tout ce qui reste du client.
#[test]
fn packs_of_a_refused_tenant_are_never_swept() {
    let (w, other) = pair();
    let copies = on_disk();
    let first = next_backup(&w, copies.path(), 0);
    let mine = shared_packs(copies.path(), w.tenant);
    assert!(mine > 0 && shared_packs(copies.path(), other.tenant) > 0);
    fs::remove_dir_all(first.path).unwrap();
    let w = hide(w);
    next_backup(&w, copies.path(), 1);
    assert_eq!(shared_packs(copies.path(), w.tenant), mine);
    let w = bring_back(w);
    next_backup(&w, copies.path(), 1);
    assert_eq!(shared_packs(copies.path(), w.tenant), mine);
}

#[test]
fn a_crash_while_reducing_a_backup_loses_no_copy() {
    for point in [
        "backup.before_reduce",
        "backup.reduced",
        "backup.before_sweep",
    ] {
        let bomb = Bomb::default();
        let (w, _) = pair();
        let key = paper_key(&w);
        let copies = on_disk();
        next_backup(&w, copies.path(), 0);
        next_backup(&w, copies.path(), 1);
        let w = hide(w).reopen_with(|c| {
            small(c);
            c.faults = bomb.faults();
        });
        live(&w, 20);
        bomb.arm(point, 1);
        let result = w.engine.backup(&root(), copies.path());
        assert!(matches!(result, Err(EngineError::Crashed)), "{result:?}");
        assert!(bomb.hit(), "{point}");
        assert!(copies_of(copies.path(), &key, w.tenant) >= 2, "{point}");
        let w = w.reopen_with(small);
        next_backup(&w, copies.path(), 1);
        assert!(copies_of(copies.path(), &key, w.tenant) >= 2, "{point}");
        let left = fs::read_dir(copies.path().join("snapshots")).unwrap();
        for entry in left {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(!name.contains('.'), "{point} {name}");
        }
        let w = bring_back(w);
        confirm_clock(&w);
        for _ in 0..3 {
            next_backup(&w, copies.path(), 5);
        }
        assert!(names(copies.path()).iter().all(|n| !n.contains("garde")));
        assert_eq!(failing(&w), None);
    }
}

/// Sans liens (disque externe, partage réseau), la réduction copie et relit.
#[test]
fn reducing_works_without_hard_links_and_never_seals_a_forgery() {
    let (w, _) = pair();
    let key = paper_key(&w);
    let copies = on_disk();
    let first = next_backup(&w, copies.path(), 0);
    let second = next_backup(&w, copies.path(), 1);
    // Une date réécrite dans la seconde : son sceau ne vaut plus rien.
    let path = second.path.join("manifest.json");
    let original = fs::read(&path).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_slice(&original).unwrap();
    manifest["engine"] = "autre".into();
    fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    // Et un fichier abîmé dans une troisième.
    let third = next_backup(&w, copies.path(), 1);
    let meta = third.path.join("tenants").join(w.tenant.to_string());
    let meta = meta.join("meta.sqlite");
    let good = fs::read(&meta).unwrap();
    flip(&meta, good.len() / 2);

    let w = hide(w).reopen_with(|c| {
        small(c);
        c.faults = Faults::new(|point| match point {
            "backup.link" => Fault::DiskFull,
            _ => Fault::None,
        });
    });
    let report = next_backup(&w, copies.path(), 20);
    assert_eq!(report.expired, std::slice::from_ref(&first.snapshot));
    let kept = names(copies.path());
    let expected = [
        format!("{}-garde", first.snapshot),
        second.snapshot.clone(),
        third.snapshot.clone(),
        report.snapshot.clone(),
    ];
    assert_eq!(kept, expected);
    let named = |name: &str| report.warnings.iter().any(|t| t.contains(name));
    assert!(named(&second.snapshot) && named(&third.snapshot));
    let check = verify_backup(&root(), copies.path(), Some(&kept[0]), source(&key)).unwrap();
    assert_eq!((check.problems.len(), check.tenants.len()), (0, 1));
    assert!(check.tenants[0].problems.is_empty());
}

/// La trace d'une restauration dans le journal du client.
fn restore_line(w: &World) -> serde_json::Value {
    let mut lines = journal_lines(&w.tenant_dir());
    lines.retain(|l| l["type"] == "backup_restored");
    assert_eq!(lines.len(), 1);
    lines.remove(0)
}

fn restore(
    copies: &Path,
    snapshot: Option<&str>,
    key: &str,
    earlier_copies: bool,
) -> (Arc<TempDir>, RestoreReport) {
    let target = Arc::new(on_disk());
    let options = RestoreOptions {
        earlier_copies,
        ..Default::default()
    };
    let report = restore_backup_with(
        &root(),
        copies,
        snapshot,
        target.path(),
        source(key),
        &options,
    );
    (target, report.unwrap())
}

#[test]
fn restoring_an_incomplete_backup_says_what_is_missing() {
    let (w, other) = pair();
    let key = paper_key(&w);
    let copies = on_disk();
    let first = next_backup(&w, copies.path(), 0);
    let old = w.contents();
    w.put_one(&mail(500, "arrivé entre les deux", vec![]));
    let second = next_backup(&w, copies.path(), 1);
    let before = (w.contents(), other.contents(&w));
    let w = hide(w);
    next_backup(&w, copies.path(), 1);

    // Sans rien demander : l'autre revient, celui-ci est nommé et refusé, jamais recréé vide.
    let target = Arc::new(on_disk());
    let plain = restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    assert!(!plain.check.is_faithful() && plain.check.earlier.is_empty());
    assert_eq!(plain.check.missing[0].tenant, w.tenant);
    let last = plain.check.missing[0].last_copy.as_ref();
    assert_eq!(last, Some(&second.snapshot));
    let restored = reopen_restored(target, &key, &w);
    let refused = restored.engine.tenant(&restored.admin, w.tenant);
    assert!(matches!(refused, Err(EngineError::Meta(_))), "{refused:?}");
    assert!(!restored.tenant_dir().exists());
    assert_eq!(other.contents(&restored), before.1);

    // Sur demande : sa dernière bonne copie.
    let (target, report) = restore(copies.path(), None, &key, true);
    // Son courrier d'après manque : jamais « fidèle ».
    assert!(!report.check.is_faithful(), "{report:?}");
    assert_eq!(report.check.tenants.len(), 2);
    let [earlier] = &report.check.earlier[..] else {
        panic!("{:?}", report.check.earlier);
    };
    assert_eq!(
        (earlier.tenant, &earlier.snapshot),
        (w.tenant, &second.snapshot)
    );
    assert_eq!(earlier.passed_over, Vec::<String>::new());
    let restored = reopen_restored(target, &key, &w);
    assert_eq!((restored.contents(), other.contents(&restored)), before);
    restored.check();
    let line = restore_line(&restored);
    assert_eq!(line["data"]["snapshot"], second.snapshot);

    // La dernière est abîmée : celle d'avant, et pourquoi.
    let id = w.tenant.to_string();
    let meta = |s: &BackupReport| s.path.join("tenants").join(&id).join("meta.sqlite");
    let half = |p: &Path| usize::try_from(fs::metadata(p).unwrap().len() / 2).unwrap();
    flip(&meta(&second), half(&meta(&second)));
    let (target, report) = restore(copies.path(), None, &key, true);
    assert_eq!(report.check.earlier[0].snapshot, first.snapshot);
    assert_eq!(report.check.earlier[0].passed_over.len(), 1);
    assert!(report.check.earlier[0].passed_over[0].contains(&second.snapshot));
    assert_eq!(reopen_restored(target, &key, &w).contents(), old);

    // Plus aucune : le client reste absent, les autres sont là.
    flip(&meta(&first), half(&meta(&first)));
    let (target, report) = restore(copies.path(), None, &key, true);
    assert!(report.check.earlier.is_empty());
    let reason = &report.check.missing[0].reason;
    assert!(reason.contains(&first.snapshot) && reason.contains(&second.snapshot));
    let restored = reopen_restored(target, &key, &w);
    assert!(restored.engine.tenant(&restored.admin, w.tenant).is_err());
    assert!(!restored.tenant_dir().exists());
    assert_eq!(other.contents(&restored), before.1);
}

/// La base se lit encore, mais le client ne s'ouvre pas.
fn jam(w: World, change: impl FnOnce(&mut EngineConfig)) -> World {
    let folder = w.tenant_dir().join("maintenance");
    let w = w.reopen_with(|c| {
        small(c);
        change(c);
        fs::remove_dir_all(&folder).unwrap();
        fs::write(&folder, "ni dossier, ni rien").unwrap();
    });
    assert!(w.engine.tenant(&w.admin, w.tenant).is_err());
    w
}

fn replaced(w: &World) -> PathBuf {
    w.dir.path().join("tenants").join("replaced")
}

#[test]
fn one_tenant_comes_back_from_a_backup_and_nothing_else_moves() {
    for whole in [false, true] {
        let (w, other) = pair();
        let copies = on_disk();
        let saved = next_backup(&w, copies.path(), 0);
        let before = w.contents();
        let late = w.put_one(&mail(500, "après la copie", vec![]));
        assert!(w.t().raw_message(&w.admin, late).is_ok());
        other.put(&w, 950);
        let neighbour = other.contents(&w);
        let restore = |w: &World| {
            w.engine
                .restore_tenant(&root(), w.tenant, copies.path(), None)
        };
        // La sauvegarde date d'avant la rotation : la clé d'aujourd'hui suffit.
        w.engine
            .control()
            .rotate_master_key(&root(), |_| {})
            .unwrap();
        let open = restore(&w);
        assert!(matches!(open, Err(EngineError::Conflict(_))), "{open:?}");
        assert!(!replaced(&w).exists());

        // Refusé, dossier là ou non.
        let w = if whole { hide(w) } else { jam(w, |_| {}) };
        let files_before = files(&if whole { aside(&w) } else { w.tenant_dir() });
        let report = restore(&w).unwrap();
        assert_eq!(report.snapshot, saved.snapshot);
        assert_eq!(report.check.problems, Vec::<String>::new());
        assert_eq!((w.contents(), other.contents(&w)), (before, neighbour));
        if whole {
            // Plus personne ne sait ce qui a été décidé depuis la copie.
            assert_eq!(w.alert_kinds(), [AlertKind::RulesUnconfirmed]);
            w.t().confirm_rules(&root()).unwrap();
        }
        w.check();
        let line = restore_line(&w);
        assert_eq!(line["data"]["snapshot"], saved.snapshot);
        assert_eq!(w.engine.alerts(&root()).unwrap(), []);

        if whole {
            assert_eq!(report.set_aside, None);
            assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
            assert_eq!(files(&aside(&w)), files_before);
        } else {
            // L'ancien est là, entier, et le message arrivé après la copie avec lui.
            let kept = report.set_aside.unwrap();
            assert!(kept.starts_with(replaced(&w)));
            assert_eq!(report.warnings, Vec::<String>::new());
            assert_eq!(
                line["data"]["set_aside"],
                *kept.file_name().unwrap().to_str().unwrap()
            );
            for file in files_before {
                let name = file.strip_prefix(w.tenant_dir()).unwrap();
                let sql = name.to_string_lossy().contains("sqlite-");
                assert!(sql || kept.join(name).is_file(), "{}", name.display());
            }
            fs::remove_file(kept.join("maintenance")).unwrap();
            let w = w.reopen_with(|c| {
                small(c);
                fs::remove_dir_all(w_dir(&kept)).unwrap();
                fs::rename(&kept, w_dir(&kept)).unwrap();
            });
            assert!(w.t().raw_message(&w.admin, late).is_ok());
            continue;
        }
        // Et tout tient au redémarrage, sauvegarde comprise.
        let w = w.reopen_with(small);
        w.check();
        assert_eq!(next_backup(&w, copies.path(), 1).missing, []);
    }
}

/// `tenants/replaced/<client>-<date>` : le dossier du client.
fn w_dir(kept: &Path) -> PathBuf {
    let name = kept.file_name().unwrap().to_str().unwrap();
    let (id, _) = name.split_at(36);
    kept.parent().unwrap().with_file_name(id)
}

#[test]
fn a_tenant_comes_back_from_the_last_copy_made_whatever_its_date() {
    let (w, _) = pair();
    let copies = on_disk();
    w.clock.jump(365 * DAY);
    w.engine.backup(&root(), copies.path()).unwrap();
    w.clock.advance(-365 * DAY);
    w.put_one(&mail(500, "après la correction", vec![]));
    let before = w.contents();
    let right = next_backup(&w, copies.path(), 1);
    let w = hide(w);
    let restored = w
        .engine
        .restore_tenant(&root(), w.tenant, copies.path(), None)
        .unwrap();
    assert_eq!(restored.snapshot, right.snapshot);
    assert_eq!(w.contents(), before);
}

#[test]
fn a_bad_copy_or_the_wrong_caller_changes_nothing() {
    let (w, other) = pair();
    let copies = on_disk();
    let first = next_backup(&w, copies.path(), 0);
    let second = next_backup(&w, copies.path(), 1);
    let w = jam(w, |_| {});
    let before = files(&w.tenant_dir());
    let restore = |access: &Access, tenant, name: Option<&str>| {
        w.engine.restore_tenant(access, tenant, copies.path(), name)
    };
    let forbidden = restore(&w.admin, w.tenant, None);
    assert!(matches!(forbidden, Err(EngineError::Forbidden)));
    let hidden = restore(&other.admin(&w), w.tenant, None);
    assert!(matches!(hidden, Err(EngineError::NotFound)));
    let unknown = restore(&root(), TenantId::generate(), None);
    assert!(matches!(unknown, Err(EngineError::NotFound)));
    let healthy = restore(&root(), other.tenant, None);
    assert!(matches!(healthy, Err(EngineError::Conflict(_))));

    let id = w.tenant.to_string();
    let meta = second.path.join("tenants").join(&id).join("meta.sqlite");
    let middle = usize::try_from(fs::metadata(&meta).unwrap().len() / 2).unwrap();
    flip(&meta, middle);
    // La plus récente est abîmée : jamais une autre à sa place sans le dire.
    let bad = restore(&root(), w.tenant, None);
    assert!(matches!(bad, Err(EngineError::Backup(_))), "{bad:?}");
    assert!(restore(&root(), w.tenant, Some("inconnue")).is_err());
    assert_eq!(files(&w.tenant_dir()), before);
    let tenants = w.dir.path().join("tenants");
    assert_eq!(fs::read_dir(&tenants).unwrap().count(), 2);
    let named = restore(&root(), w.tenant, Some(&first.snapshot)).unwrap();
    assert_eq!(named.snapshot, first.snapshot);
    w.check();

    // Supprimé, sa clé n'existe plus : rien ne le ramène. L'ancien dossier, lui, se signale.
    w.engine.delete_tenant(&root(), w.tenant).unwrap();
    let gone = restore(&root(), w.tenant, Some(&first.snapshot));
    assert!(matches!(gone, Err(EngineError::NotFound)), "{gone:?}");
    let left = |w: &World| {
        let alerts = w.engine.alerts(&root()).unwrap();
        let left = alerts
            .iter()
            .filter(|a| a.kind == AlertKind::TenantLeftover);
        left.map(|a| a.subject.clone()).collect::<Vec<_>>()
    };
    let kept = named.set_aside.unwrap();
    let kept = kept.file_name().unwrap().to_str().unwrap();
    assert_eq!(left(&w), [kept]);
    // Encore signalé au démarrage suivant. L'administrateur du client est parti avec lui.
    let World {
        engine, clock, dir, ..
    } = w;
    drop(engine);
    let engine = open(dir.path(), config(&clock)).unwrap();
    let alerts = engine.alerts(&root()).unwrap();
    assert!(alerts.iter().any(|a| a.subject == kept));
}

#[test]
fn a_crash_during_the_restore_of_a_tenant_is_only_to_be_redone() {
    for point in [
        "restore_tenant.ready",
        "restore_tenant.set_aside",
        "restore_tenant.placed",
    ] {
        let bomb = Bomb::default();
        let (w, other) = pair();
        let copies = on_disk();
        next_backup(&w, copies.path(), 0);
        let target = HoldTarget::Archive(w.archive);
        w.t().add_hold(&w.admin, target, "litige").unwrap();
        let before = (w.contents(), other.contents(&w));
        let w = jam(w, |c| c.faults = bomb.faults());
        bomb.arm(point, 1);
        let result = w
            .engine
            .restore_tenant(&root(), w.tenant, copies.path(), None);
        assert!(matches!(result, Err(EngineError::Crashed)), "{result:?}");
        assert!(bomb.hit());
        let w = w.reopen_with(small);
        let refused = w.engine.tenant(&w.admin, w.tenant).is_err();
        assert_eq!(refused, point != "restore_tenant.placed", "{point}");
        // La copie préparée ne reste pas, et personne ne la prend pour un client inconnu.
        let ready = format!("{}.restoring", w.tenant);
        assert!(!w.dir.path().join("tenants").join(ready).exists());
        let alerts = w.engine.alerts(&root()).unwrap();
        assert!(alerts.iter().all(|a| a.kind != AlertKind::TenantLeftover));
        if refused {
            w.engine
                .restore_tenant(&root(), w.tenant, copies.path(), None)
                .unwrap();
        }
        assert_eq!((w.contents(), other.contents(&w)), before);
        // L'ancienne base est déjà de côté : ses gels comptent, mais elle n'est peut-être plus la
        // dernière.
        assert_eq!(w.t().holds(&w.admin).unwrap().len(), 1, "{point}");
        if point == "restore_tenant.set_aside" {
            assert_eq!(w.alert_kinds(), [AlertKind::RulesUnconfirmed]);
            w.t().confirm_rules(&root()).unwrap();
        }
        w.check();
        assert_eq!(fs::read_dir(replaced(&w)).unwrap().count(), 1, "{point}");
        let tenants = w.dir.path().join("tenants");
        assert_eq!(fs::read_dir(tenants).unwrap().count(), 3, "{point}");
    }
}

/// Un droit donné sur un compte créé après la copie : le compte suivant ne doit pas en hériter.
#[test]
fn a_new_account_never_takes_the_number_of_a_lost_one() {
    let (w, _) = pair();
    let key = paper_key(&w);
    let copies = on_disk();
    next_backup(&w, copies.path(), 0);
    let (lost, _) = account::<0>(&w, "perdu");
    let reader = user(&w.engine, w.tenant, "lecteur", Role::User, &[lost]);
    assert!(reader.can_read_account(w.tenant, lost));
    let w = jam(w, |_| {});
    // Les droits d'aujourd'hui, le courrier d'hier : par un client seul, ou par toute l'instance.
    let incomplete = next_backup(&w, copies.path(), 1);
    let name = Some(incomplete.snapshot.as_str());
    let (target, report) = restore(copies.path(), name, &key, true);
    assert_eq!(report.check.earlier.len(), 1);
    w.engine
        .restore_tenant(&root(), w.tenant, copies.path(), None)
        .unwrap();
    for w in [&w, &reopen_restored(target, &key, &w)] {
        let accounts = w.t().accounts(&w.admin).unwrap();
        assert_eq!(accounts.len(), 1);
        let (new, _) = account::<0>(w, "nouveau");
        assert_ne!(new, lost);
        let reader = login(&w.engine, "lecteur");
        assert!(reader.can_read_account(w.tenant, lost));
        assert!(!reader.can_read_account(w.tenant, new));
        assert_eq!(w.t().accounts(&reader).unwrap(), []);
    }
}

/// Un gel posé après la copie disparaîtrait avec l'ancien dossier, et une archive supprimée depuis
/// revient.
#[test]
fn what_was_decided_after_the_copy_is_told() {
    let (w, _) = pair();
    let copies = on_disk();
    let named = named("Provisoire");
    let gone = w.t().create_archive(&w.admin, w.account, &named).unwrap();
    put(
        &w.sink(),
        gone,
        "INBOX",
        0,
        &[mail(700, "à oublier", vec![])],
    )
    .unwrap();
    w.t()
        .add_hold(&w.admin, HoldTarget::Archive(w.archive), "connu")
        .unwrap();
    next_backup(&w, copies.path(), 0);
    w.delete(gone);
    w.drain();
    let target = HoldTarget::Account(w.account);
    w.t().add_hold(&w.admin, target, "depuis").unwrap();
    let policy = RetentionPolicy {
        years: 10,
        fiscal_end_month: 6,
    };
    w.t().set_retention_policy(&w.admin, policy).unwrap();
    let w = jam(w, |_| {});
    let report = w
        .engine
        .restore_tenant(&root(), w.tenant, copies.path(), None)
        .unwrap();
    assert_eq!(report.warnings.len(), 3, "{:?}", report.warnings);
    let told = [
        format!("archive {gone} supprimée"),
        format!("compte {}", w.account),
        "10 an(s)".to_owned(),
    ];
    for (warning, told) in report.warnings.iter().zip(told) {
        assert!(warning.contains(&told), "{warning}");
    }
    w.drain();
    let line = restore_line(&w);
    assert_eq!(line["data"]["warnings"].as_array().unwrap().len(), 3);
    // Revenue, elle se supprime comme n'importe quelle autre, une fois les règles relues.
    assert!(w.contents().contains_key(&gone));
    assert!(w.t().delete_archive(&w.admin, gone).is_err());
    for hold in w.t().holds(&w.admin).unwrap() {
        w.t().release_hold(&w.admin, hold.id).unwrap();
    }
    assert_eq!(w.t().retention_policy(&w.admin).unwrap(), policy);
    w.t().set_retention_policy(&w.admin, years(0)).unwrap();
    w.delete(gone);
    w.drain();
    assert!(!w.contents().contains_key(&gone));
}

/// Pendant une sauvegarde, la copie pourrait expirer sous les yeux de qui la lit.
#[test]
fn nothing_is_restored_or_abandoned_during_a_backup() {
    let trap = Trap::default();
    let (w, _) = pair();
    let copies = on_disk();
    next_backup(&w, copies.path(), 0);
    let w = jam(w, |c| c.faults = trap.faults());
    let (engine, tenant) = (w.engine.clone(), w.tenant);
    let from = copies.path().to_path_buf();
    trap.set("backup.control_copied", move || {
        let restored = engine.restore_tenant(&root(), tenant, &from, None);
        assert!(matches!(restored, Err(EngineError::Conflict(_))));
        let loss = engine.tenant_loss(&root(), tenant);
        assert!(matches!(loss, Err(EngineError::Conflict(_))));
        let gone = engine.abandon_tenant(&root(), tenant, "");
        assert!(matches!(gone, Err(EngineError::Conflict(_))));
    });
    assert_eq!(next_backup(&w, copies.path(), 1).missing.len(), 1);
    assert!(!trap.is_set());
}

fn loss(w: &World) -> Result<TenantLoss> {
    w.engine.tenant_loss(&root(), w.tenant)
}

fn abandon(w: &World, loss: &TenantLoss) -> Result<AbandonedTenant> {
    let confirmation = &loss.confirmation;
    w.engine.abandon_tenant(&root(), w.tenant, confirmation)
}

#[test]
fn a_refused_tenant_without_any_copy_can_be_abandoned() {
    let (w, other) = pair();
    let key = paper_key(&w);
    let copies = on_disk();
    let neighbour = other.contents(&w);
    assert!(matches!(loss(&w), Err(EngineError::Conflict(_))));
    let w = hide(w);
    let found = loss(&w).unwrap();
    assert_eq!((&found.name[..], &found.searched), ("client", &None));
    assert!(found.rules_unreadable.is_some());
    for told in ["ILLISIBLES", "aucune copie n'a été cherchée", "client"] {
        assert!(found.statement.contains(told), "{}", found.statement);
    }

    // Personne d'autre, et pas sans confirmation.
    let by = |access: &Access| {
        w.engine
            .abandon_tenant(access, w.tenant, &found.confirmation)
    };
    assert!(matches!(by(&w.admin), Err(EngineError::Forbidden)));
    assert!(matches!(by(&other.admin(&w)), Err(EngineError::NotFound)));
    let wrong = w.engine.abandon_tenant(&root(), w.tenant, "oui");
    assert!(matches!(wrong, Err(EngineError::Conflict(_))));
    // Un dossier de sauvegarde réglé depuis : ce n'est plus la même question.
    next_backup(&w, copies.path(), 1);
    settings(&w, |s| {
        s.backup.destination = Some(copies.path().to_path_buf());
    });
    assert!(matches!(abandon(&w, &found), Err(EngineError::Conflict(_))));
    let found = loss(&w).unwrap();
    assert!(found.statement.contains("Aucune copie dans"));
    assert!(w.engine.abandoned_tenants(&root()).unwrap().is_empty());
    assert!(failing(&w).is_some());

    let done = abandon(&w, &found).unwrap();
    assert_eq!((done.tenant, &done.by[..]), (w.tenant, "operator"));
    assert_eq!(done.rules_unreadable, found.rules_unreadable);
    {
        let gone = w.engine.tenant(&root(), w.tenant);
        assert!(matches!(gone, Err(EngineError::NotFound)));
        assert_eq!(other.contents(&w), neighbour);
        let kept = w.engine.abandoned_tenants(&root()).unwrap();
        assert_eq!(kept, std::slice::from_ref(&done));
        let forbidden = w.engine.abandoned_tenants(&other.admin(&w));
        assert!(matches!(forbidden, Err(EngineError::Forbidden)));
        // Les sauvegardes redeviennent complètes, et gardent la trace.
        let report = next_backup(&w, copies.path(), 1);
        assert_eq!((report.missing, report.warnings), (vec![], vec![]));
        assert_eq!(w.engine.alerts(&root()).unwrap(), []);
        let (target, _) = restore(copies.path(), None, &key, false);
        let engine = Engine::open(target.path(), source(&key), config(&w.clock)).unwrap();
        assert_eq!(engine.abandoned_tenants(&root()).unwrap(), kept);
    }
}

#[test]
fn rules_still_readable_are_respected_before_abandoning() {
    let (w, _) = pair();
    let hold = w
        .t()
        .add_hold(&w.admin, HoldTarget::Archive(w.archive), "litige")
        .unwrap();
    let w = jam(w, |_| {});
    assert!(matches!(loss(&w), Err(EngineError::LegalHold)));
    let meta = || MetaDb::open(w.tenant_dir().join("meta.sqlite"), w.tenant).unwrap();
    meta().release_hold(hold, NOW, &[]).unwrap();
    let ten = RetentionPolicy {
        years: 10,
        fiscal_end_month: 12,
    };
    let none = meta().set_retention_policy(ten, 0, &[]).unwrap();
    assert!(matches!(loss(&w), Err(EngineError::Retained(_))));
    meta().set_retention_policy(none, 0, &[]).unwrap();
    let found = loss(&w).unwrap();
    assert_eq!(found.rules_unreadable, None);
    assert!(found.statement.contains("aucun ne s'y oppose"));
    // Gelé entre la question et la réponse.
    let target = HoldTarget::Account(w.account);
    let again = meta().add_hold(target, "litige", NOW, &[]).unwrap();
    assert!(matches!(abandon(&w, &found), Err(EngineError::LegalHold)));
    assert!(w.tenant_dir().join("meta.sqlite").is_file());
    meta().release_hold(again, NOW, &[]).unwrap();
    abandon(&w, &found).unwrap();
    assert!(!w.tenant_dir().exists());
}

/// Un client refusé ne voit plus l'heure passer. Quand sa rétention finit, l'administrateur la
/// confirme avec l'abandon.
#[test]
fn a_retention_that_ends_while_the_tenant_is_refused_does_not_hold_forever() {
    let (w, _) = pair();
    let one = RetentionPolicy {
        years: 1,
        fiscal_end_month: 12,
    };
    w.t().set_retention_policy(&w.admin, one).unwrap();
    let w = jam(w, |_| {});
    assert!(matches!(loss(&w), Err(EngineError::Retained(_))));
    w.clock.advance(3 * 365 * DAY);
    let found = loss(&w).unwrap();
    assert!(
        found.statement.contains("2029-11-30"),
        "{}",
        found.statement
    );
    // Ce qui est confirmé est la date lue, pas celle d'un autre saut.
    w.clock.advance(DAY);
    assert!(matches!(abandon(&w, &found), Err(EngineError::Conflict(_))));
    abandon(&w, &loss(&w).unwrap()).unwrap();
    assert!(!w.tenant_dir().exists());
}

#[test]
fn a_tenant_with_a_copy_or_a_doubt_is_not_abandoned() {
    let (w, _) = pair();
    let copies = on_disk();
    let destination = copies.path().join("copies");
    fs::create_dir(&destination).unwrap();
    settings(&w, |s| s.backup.destination = Some(destination.clone()));
    let saved = next_backup(&w, &destination, 0);
    let w = hide(w);
    assert!(matches!(loss(&w), Err(EngineError::Conflict(_))));
    // Une sauvegarde illisible le contient peut-être.
    let manifest = saved.path.join("manifest.json");
    let good = fs::read(&manifest).unwrap();
    fs::write(&manifest, "{").unwrap();
    assert!(matches!(loss(&w), Err(EngineError::Backup(_))));
    fs::write(&manifest, good).unwrap();
    // Un support non monté laisse un dossier vide, ou rien.
    let away = copies.path().join("ailleurs");
    fs::rename(&destination, &away).unwrap();
    assert!(matches!(loss(&w), Err(EngineError::Backup(_))));
    fs::create_dir(&destination).unwrap();
    assert!(matches!(loss(&w), Err(EngineError::Backup(_))));
    fs::remove_dir(&destination).unwrap();
    fs::rename(&away, &destination).unwrap();
    w.engine
        .restore_tenant(&root(), w.tenant, &destination, None)
        .unwrap();
    w.t().confirm_rules(&root()).unwrap();
    w.check();

    // Une base trop récente pour cette version n'est pas une base perdue.
    let (w, _) = pair();
    let path = w.tenant_dir().join("meta.sqlite");
    let w = w.reopen_with(|c| {
        small(c);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA user_version = 999").unwrap();
    });
    assert!(matches!(loss(&w), Err(EngineError::Conflict(_))));
}

#[test]
fn a_database_from_another_version_is_not_a_lost_one() {
    let (w, _) = pair();
    let path = w.tenant_dir().join("meta.sqlite");
    let w = w.reopen_with(|c| {
        small(c);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE venue_d_ailleurs (id INTEGER)")
            .unwrap();
    });
    assert!(w.engine.tenant(&w.admin, w.tenant).is_err());
    assert!(matches!(loss(&w), Err(EngineError::Conflict(_))));
}

#[test]
fn a_crash_while_abandoning_leaves_no_silent_half() {
    for point in ["abandon.recorded", "abandon.key_destroyed"] {
        let bomb = Bomb::default();
        let (w, _) = pair();
        let w = jam(w, |c| c.faults = bomb.faults());
        let found = loss(&w).unwrap();
        bomb.arm(point, 1);
        let result = abandon(&w, &found);
        assert!(matches!(result, Err(EngineError::Crashed)), "{result:?}");
        let w = w.reopen_with(small);
        let done = point == "abandon.key_destroyed";
        let listed = w.engine.abandoned_tenants(&root()).unwrap().len();
        assert_eq!(listed, usize::from(done), "{point}");
        assert_eq!(w.tenant_dir().exists(), !done, "{point}");
        if !done {
            let found = loss(&w).unwrap();
            abandon(&w, &found).unwrap();
        }
        assert_eq!(w.engine.abandoned_tenants(&root()).unwrap().len(), 1);
        assert!(!w.tenant_dir().exists());
    }
}

fn years(years: u32) -> RetentionPolicy {
    RetentionPolicy {
        years,
        fiscal_end_month: 12,
    }
}

/// Un client, un message : les règles n'ont pas besoin de plus.
fn single() -> World {
    let w = World::with(small);
    w.put(&[mail(1, "x", vec![])]);
    w.drain();
    w
}

/// Abîme la base d'un client fermé.
fn spoil(w: &World, sql: &str) {
    let base = rusqlite::Connection::open(w.tenant_dir().join("meta.sqlite")).unwrap();
    base.execute_batch(sql).unwrap();
}

fn restore_from(w: &World, copies: &Path) -> TenantRestoreReport {
    let restore = w.engine.restore_tenant(&root(), w.tenant, copies, None);
    restore.unwrap()
}

#[test]
fn a_damaged_released_hold_does_not_hide_a_readable_retention() {
    let w = single();
    let target = HoldTarget::Archive(w.archive);
    let hold = w.t().add_hold(&w.admin, target, "ancien").unwrap();
    w.t().release_hold(&w.admin, hold).unwrap();
    w.t().set_retention_policy(&w.admin, years(10)).unwrap();
    let w = jam(w, |_| {});
    spoil(&w, "UPDATE legal_holds SET created_at = 'abîmé'");
    assert!(matches!(loss(&w), Err(EngineError::Retained(_))));
}

#[test]
fn a_damaged_row_never_hides_the_others() {
    let w = single();
    let other = named("Autre");
    w.t().create_archive(&w.admin, w.account, &other).unwrap();
    for target in [
        HoldTarget::Archive(w.archive),
        HoldTarget::Account(w.account),
    ] {
        w.t().add_hold(&w.admin, target, "litige").unwrap();
    }
    w.t().set_retention_policy(&w.admin, years(10)).unwrap();
    let w = jam(w, |_| {});
    spoil(
        &w,
        "UPDATE legal_holds SET released_at = 'abîmé' WHERE archive_id IS NOT NULL;
         UPDATE archives SET created_at = 'abîmé' WHERE name = 'Autre';",
    );
    assert!(matches!(loss(&w), Err(EngineError::LegalHold)));
    spoil(&w, "DELETE FROM legal_holds WHERE account_id IS NOT NULL");
    assert!(matches!(loss(&w), Err(EngineError::Retained(_))));
    // Plus rien ne prouve un blocage : illisible, et c'est dit.
    spoil(&w, "UPDATE retention SET years = 0");
    assert!(loss(&w).unwrap().rules_unreadable.is_some());
}

#[test]
fn a_hold_placed_after_the_copy_survives_the_restore() {
    let w = single();
    let copies = on_disk();
    next_backup(&w, copies.path(), 0);
    let target = HoldTarget::Archive(w.archive);
    w.t().add_hold(&w.admin, target, "litige").unwrap();
    assert!(w.t().delete_archive(&w.admin, w.archive).is_err());
    let w = jam(w, |_| {});
    restore_from(&w, copies.path());
    let refused = w.t().delete_archive(&w.admin, w.archive);
    assert!(matches!(refused, Err(EngineError::Retained(c)) if c.held));
    assert!(w.t().delete_account(&w.admin, w.account).is_err());
    let holds = w.t().holds(&w.admin).unwrap();
    assert_eq!((holds.len(), &holds[0].reason[..]), (1, "litige"));
    // Rien ne reste à confirmer : l'ancienne base se lisait en entier.
    w.check();
    let lines = journal_lines(&w.tenant_dir());
    assert!(lines.iter().any(|l| l["type"] == "hold_placed"));
}

#[test]
fn a_longer_retention_set_after_the_copy_survives_the_restore() {
    let w = single();
    let copies = on_disk();
    next_backup(&w, copies.path(), 0);
    w.t().set_retention_policy(&w.admin, years(10)).unwrap();
    assert!(w.t().delete_archive(&w.admin, w.archive).is_err());
    let w = jam(w, |_| {});
    restore_from(&w, copies.path());
    assert!(w.t().delete_archive(&w.admin, w.archive).is_err());
    assert!(w.t().delete_account(&w.admin, w.account).is_err());
    assert_eq!(w.t().retention_policy(&w.admin).unwrap(), years(10));
}

/// La copie n'a pas le courrier récent qui interdisait la suppression.
#[test]
fn a_deletion_refused_before_the_restore_is_refused_after() {
    let w = single();
    let copies = on_disk();
    let (t, admin) = (w.t(), &w.admin);
    t.set_retention_policy(admin, years(1)).unwrap();
    let mut old = incoming(&mail(700, "ancien", vec![]), "un/700");
    old.internal_date = Some(NOW - 10 * 365 * DAY);
    let early = t
        .create_archive(admin, w.account, &named("Vieille"))
        .unwrap();
    let account = t
        .create_account(admin, &import_only("second"), None)
        .unwrap();
    let only = t.create_archive(admin, account, &named("Seule")).unwrap();
    for archive in [early, only] {
        let sink = w.sink();
        run(sink.ingest(archive, &path("INBOX"), vec![old.clone()], vec![], None)).unwrap();
    }
    assert!(t.deletion_check(admin, early).unwrap().allowed());
    assert!(t.account_deletion_check(admin, account).unwrap().allowed());
    next_backup(&w, copies.path(), 0);
    let late = [mail(701, "récent", vec![])];
    put(&w.sink(), early, "INBOX", 0, &late).unwrap();
    let new = t.create_archive(admin, account, &named("Depuis")).unwrap();
    put(&w.sink(), new, "INBOX", 0, &late).unwrap();
    assert!(t.delete_archive(admin, early).is_err());
    assert!(t.delete_account(admin, account).is_err());
    drop(t);

    let w = jam(w, |_| {});
    restore_from(&w, copies.path());
    let (t, admin) = (w.t(), &w.admin);
    assert!(t.delete_archive(admin, early).is_err());
    assert!(t.delete_account(admin, account).is_err());
    // Un gel visible, avec sa raison, qu'une personne peut lever.
    let holds = t.holds(admin).unwrap();
    assert_eq!(holds.len(), 2, "{holds:?}");
    for hold in holds {
        assert!(hold.reason.contains("2028-01-01"), "{}", hold.reason);
        t.release_hold(admin, hold.id).unwrap();
    }
    t.delete_account(admin, account).unwrap();
}

/// Restaurer une sauvegarde ancienne n'oublie pas ce que les suivantes savent.
#[test]
fn a_full_restore_keeps_the_rules_of_newer_backups() {
    let w = single();
    let key = paper_key(&w);
    let copies = on_disk();
    let first = next_backup(&w, copies.path(), 0);
    let target = HoldTarget::Archive(w.archive);
    let hold = w.t().add_hold(&w.admin, target, "levé depuis").unwrap();
    next_backup(&w, copies.path(), 1);
    w.t().release_hold(&w.admin, hold).unwrap();
    w.t().set_retention_policy(&w.admin, years(10)).unwrap();
    next_backup(&w, copies.path(), 1);
    let (target, report) = restore(copies.path(), Some(&first.snapshot), &key, false);
    assert_eq!(report.check.warnings.len(), 1, "{report:?}");
    let restored = reopen_restored(target, &key, &w);
    assert!(
        restored
            .t()
            .delete_archive(&restored.admin, w.archive)
            .is_err()
    );
    // La plus récente fait foi : un gel levé depuis ne revient pas.
    assert_eq!(restored.t().holds(&restored.admin).unwrap(), []);
    restored.check();
}

/// Une copie écartée parce qu'un fichier est abîmé dit encore ce qui interdit de supprimer.
#[test]
fn an_earlier_copy_keeps_the_rules_of_the_one_passed_over() {
    let (w, _) = pair();
    let key = paper_key(&w);
    let copies = on_disk();
    let first = next_backup(&w, copies.path(), 0);
    let target = HoldTarget::Account(w.account);
    w.t().add_hold(&w.admin, target, "litige").unwrap();
    let second = next_backup(&w, copies.path(), 1);
    let w = hide(w);
    next_backup(&w, copies.path(), 1);
    let tenant = second.path.join("tenants").join(w.tenant.to_string());
    flip(&tenant.join("journal/2026-12.jsonl"), 20);
    let (target, report) = restore(copies.path(), None, &key, true);
    assert_eq!(report.check.earlier[0].snapshot, first.snapshot);
    let restored = reopen_restored(target, &key, &w);
    assert!(
        restored
            .t()
            .delete_archive(&restored.admin, w.archive)
            .is_err()
    );
}

fn unconfirmed<T: std::fmt::Debug>(done: Result<T>) -> bool {
    matches!(done, Err(EngineError::RulesUnconfirmed(_)))
}

/// L'ancien dossier a disparu : un gel posé depuis la copie a pu partir avec lui.
#[test]
fn unknown_rules_block_every_deletion_until_they_are_confirmed() {
    let w = single();
    let key = paper_key(&w);
    let copies = on_disk();
    let going = w
        .t()
        .create_archive(&w.admin, w.account, &named("Partante"))
        .unwrap();
    put(
        &w.sink(),
        going,
        "INBOX",
        0,
        &[mail(700, "en cours", vec![])],
    )
    .unwrap();
    w.delete(going);
    next_backup(&w, copies.path(), 0);
    let left = |w: &World| {
        let path = w.tenant_dir().join("meta.sqlite");
        let base = rusqlite::Connection::open(path).unwrap();
        let count = "SELECT COUNT(*) FROM instances WHERE archive_id = ?1";
        base.query_row(count, [going.0], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let w = hide(w);
    let report = restore_from(&w, copies.path());
    assert!(report.warnings[0].contains("toute suppression est refusée"));

    let blocked = |w: &World| {
        let (t, admin) = (w.t(), &w.admin);
        assert_eq!(w.alert_kinds(), [AlertKind::RulesUnconfirmed]);
        assert!(unconfirmed(t.deletion_check(admin, w.archive)));
        assert!(unconfirmed(t.delete_archive(admin, w.archive)));
        assert!(unconfirmed(t.account_deletion_check(admin, w.account)));
        assert!(unconfirmed(t.delete_account(admin, w.account)));
        let old = t.expiry_status(admin).unwrap();
        assert_eq!(old.blockers, [ExpiryBlocker::Rules]);
        assert!(matches!(
            t.preview_expiry(admin, 1),
            Err(EngineError::Invalid(_))
        ));
        drop(t);
        assert!(unconfirmed(w.engine.delete_tenant(&root(), w.tenant)));
        // Une suppression demandée avant la copie attend aussi.
        w.drain();
        assert_eq!(left(w), 1);
    };
    blocked(&w);
    // Ni un redémarrage ni une nouvelle sauvegarde ne l'oublient.
    let w = w.reopen_with(small);
    blocked(&w);
    next_backup(&w, copies.path(), 1);
    let (target, _) = restore(copies.path(), None, &key, false);
    blocked(&reopen_restored(target, &key, &w));

    let by_client = w.t().confirm_rules(&w.admin);
    assert!(matches!(by_client, Err(EngineError::Forbidden)));
    assert!(w.t().unconfirmed_rules(&root()).unwrap().is_some());
    w.t().confirm_rules(&root()).unwrap();
    assert_eq!(w.t().unconfirmed_rules(&root()).unwrap(), None);
    w.drain();
    assert_eq!(left(&w), 0);
    w.delete(w.archive);
    w.drain();
    let lines = journal_lines(&w.tenant_dir());
    let confirmed = lines.iter().filter(|l| l["type"] == "rules_confirmed");
    assert_eq!(confirmed.count(), 1);
    let w = w.reopen_with(small);
    assert_eq!(w.t().alerts(&w.admin).unwrap(), []);
}

/// Ce qui se lit est repris, et le reste est à confirmer.
#[test]
fn rules_read_in_part_are_kept_and_still_to_be_confirmed() {
    let damages = [
        "UPDATE retention SET years = 'dix'",
        "UPDATE archives SET account_id = 'abîmé' WHERE name = 'Autre'",
        "DELETE FROM meta WHERE key = 'tenant_id'",
        // Un index qui n'est plus celui de sa table : seul le contrôle complet le voit.
        "PRAGMA writable_schema = ON;
         UPDATE sqlite_master SET rootpage = (SELECT rootpage FROM sqlite_master \
          WHERE name = 'jobs') WHERE name = 'archives_deleting';",
    ];
    let mut w = single();
    let other = named("Autre");
    w.t().create_archive(&w.admin, w.account, &other).unwrap();
    let copies = on_disk();
    next_backup(&w, copies.path(), 0);
    for damage in damages {
        let target = HoldTarget::Archive(w.archive);
        w.t().add_hold(&w.admin, target, "litige").unwrap();
        w = jam(w, |_| {});
        spoil(&w, damage);
        restore_from(&w, copies.path());
        let refused = w.t().delete_archive(&w.admin, w.archive);
        assert!(matches!(refused, Err(EngineError::Retained(_))), "{damage}");
        let hold = w.t().holds(&w.admin).unwrap()[0].id;
        w.t().release_hold(&w.admin, hold).unwrap();
        let refused = w.t().delete_archive(&w.admin, w.archive);
        assert!(unconfirmed(refused), "{damage}");
        w.t().confirm_rules(&root()).unwrap();
        w.t().deletion_check(&w.admin, w.archive).unwrap();
    }
}

/// Quelqu'un qui n'a que le dossier y pose une sauvegarde « plus récente », sans sceau : elle ne fait pas
/// oublier le gel de la vraie.
#[test]
fn an_unsealed_newer_backup_never_makes_a_hold_forgotten() {
    let w = filled();
    let key = paper_key(&w);
    let copies = on_disk();
    let first = w.engine.backup(&root(), copies.path()).unwrap();
    w.clock.advance(60);
    let target = HoldTarget::Archive(w.archive);
    w.t().add_hold(&w.admin, target, "litige").unwrap();
    let second = w.engine.backup(&root(), copies.path()).unwrap();
    // La fausse : la première, sans gel, renommée et numérotée après la vraie.
    let name = "29990101T000000Z";
    let fake = copies.path().join("snapshots").join(name);
    let copied = std::process::Command::new("cp")
        .arg("-a")
        .args([&first.path, &fake])
        .status();
    assert!(copied.unwrap().success());
    let manifest = fs::read_to_string(fake.join("manifest.json")).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    manifest["snapshot"] = name.into();
    manifest["number"] = 99.into();
    fs::write(fake.join("manifest.json"), manifest.to_string()).unwrap();

    let into = Arc::new(on_disk());
    let from = Some(first.snapshot.as_str());
    let report = restore_backup(&root(), copies.path(), from, into.path(), source(&key)).unwrap();
    let back = reopen_restored(into, &key, &w);
    let holds = back.t().holds(&back.admin).unwrap();
    assert_eq!(
        holds.len(),
        1,
        "{:?} {}",
        report.check.warnings,
        second.snapshot
    );
}
