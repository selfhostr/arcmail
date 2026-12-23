//! Arrêt brutal à chaque étape. Le scénario tourne dans un autre processus, tué par `abort` au
//! point voulu ; celui-ci rouvre, contrôle, puis mène le scénario à son terme.
//!
//! Un `abort` laisse au noyau les octets déjà écrits. Pour imiter une coupure de courant, la fin
//! des packs ouverts, que la base ne connaît pas encore, est en plus coupée une fois sur deux.

use crate::common::*;
use arcmail_core::{ArchiveId, BlobHash, TenantId};
use arcmail_engine::*;
use arcmail_meta::MetaDb;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
};

const DIR: &str = "ARCMAIL_CRASH_DIR";
const POINT: &str = "ARCMAIL_CRASH_POINT";
const BATCH: usize = 3;

fn tuned(clock: &Clock) -> EngineConfig {
    EngineConfig {
        pack_target_bytes: 40 << 10,
        purge_batch: 2,
        index_batch: 4,
        ..config(clock)
    }
}

/// Trois messages. À partir du troisième lot, les deux archives partagent leurs documents : le
/// premier pack de A meurt avec elle, le suivant survit.
fn batch(archive: &str, n: usize) -> Vec<Vec<u8>> {
    let base = n * 10 + if archive == "A" { 0 } else { 1000 };
    let own = if n < 2 { base } else { 0 };
    let doc = |i: usize| {
        file(
            "doc.bin",
            "application/octet-stream",
            noise((own * 100 + n * BATCH + i) as u64, 9000),
        )
    };
    let note = |i: usize| {
        let word = format!("mot{n}x{i} seul{own} ");
        file("note.txt", "text/plain", word.repeat(20))
    };
    (0..BATCH)
        .map(|i| mail(base + i, "corps", vec![doc(i), note(i)]))
        .collect()
}

/// Rejouable depuis n'importe où : ce qui est déjà fait ne change rien.
fn scenario(dir: &Path, faults: Faults) {
    let log = |line: String| {
        let path = dir.join("journal-du-test");
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        file.write_all(format!("{line}\n").as_bytes()).unwrap();
    };
    let config = EngineConfig {
        faults,
        ..tuned(&Clock::new())
    };
    let engine = open(dir, config).unwrap();
    let admin = login(&engine, "admin-client");
    let id = engine.control().list_tenants(&root()).unwrap()[0].id;
    let t = engine.tenant(&admin, id).unwrap();
    let sink = t.sink(&admin).unwrap();
    let find = |name: &str| {
        let all = t.archives(&admin, None).unwrap();
        all.into_iter()
            .find(|a| a.settings.name == name)
            .map(|a| a.id)
    };
    let (a, b) = (find("A"), find("B").unwrap());
    for n in 0..4 {
        for (name, archive) in [("A", a), ("B", Some(b))] {
            if let Some(archive) = archive {
                put(&sink, archive, "INBOX", n * BATCH, &batch(name, n)).unwrap();
                log(format!("{name}{n}"));
            }
        }
    }
    t.run_pending(&admin).unwrap();
    if let Some(a) = a {
        t.delete_archive(&admin, a).unwrap();
        log("supprimée".into());
    }
    for n in 4..6 {
        put(&sink, b, "INBOX", n * BATCH, &batch("B", n)).unwrap();
        log(format!("B{n}"));
    }
    t.run_pending(&admin).unwrap();
}

/// Le processus tué. Sans effet hors de ce rôle.
#[test]
#[ignore = "lancé par les autres tests de ce fichier"]
fn crash_child() {
    let Ok(dir) = std::env::var(DIR) else { return };
    let point = std::env::var(POINT).unwrap();
    let (point, nth) = point.split_once('#').unwrap();
    let left = Mutex::new(nth.parse::<u32>().unwrap());
    let point = point.to_owned();
    let faults = Faults::new(move |p| {
        if p == point {
            let mut left = left.lock().unwrap();
            *left -= 1;
            if *left == 0 {
                std::process::abort();
            }
        }
        Fault::None
    });
    scenario(Path::new(&dir), faults);
}

fn sum(lines: &[serde_json::Value], archive: ArchiveId) -> u64 {
    lines
        .iter()
        .filter(|l| l["type"] == "batch_archived" && l["data"]["archive"] == archive.0)
        .map(|l| l["data"]["count"].as_u64().unwrap())
        .sum()
}

/// Coupe la moitié de ce que la base ne sait pas durable.
fn lose_unflushed_bytes(dir: &Path, tenant: TenantId) {
    let meta = MetaDb::open(dir.join("meta.sqlite"), tenant).unwrap();
    for name in pack_files(dir) {
        let id = name.strip_suffix(".pack").unwrap().parse().unwrap();
        let known = match meta.pack(id) {
            Ok(pack) if !pack.sealed => pack.size,
            _ => continue,
        };
        let path = dir.join("packs").join(&name);
        let len = fs::metadata(&path).unwrap().len();
        if len > known {
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            file.set_len(known + (len - known) / 2).unwrap();
        }
    }
}

/// Rend faux si le point n'a pas été atteint autant de fois.
fn crash_at(point: &str, nth: u32) -> bool {
    let what = format!("{point}#{nth}");
    let clock = Clock::new();
    let dir = Arc::new(tempdir());
    let w = World::at(dir, clock.clone(), tuned(&clock));
    let b = w
        .t()
        .create_archive(&w.admin, w.account, &named("B"))
        .unwrap();
    let (root, files) = (w.dir.path().to_path_buf(), w.tenant_dir());
    let (mut died, tenant) = (false, w.tenant);
    let w = w.reopen_with(|c| {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["crash::crash_child", "--exact", "--ignored"])
            .env(DIR, &root)
            .env(POINT, &what)
            .output()
            .unwrap()
            .status;
        died = !status.success();
        if nth.is_multiple_of(2) {
            lose_unflushed_bytes(&files, tenant);
        }
        *c = tuned(&clock);
    });
    if !died {
        return false;
    }

    let log = fs::read_to_string(root.join("journal-du-test")).unwrap_or_default();
    let done: Vec<&str> = log.lines().collect();
    let contents = w.contents();
    for (name, archive, batches) in [("A", w.archive, 4), ("B", b, 6)] {
        let Some(messages) = contents.get(&archive) else {
            assert_eq!(name, "A", "{what} : B a disparu");
            continue;
        };
        assert!(name != "A" || !done.contains(&"supprimée"), "{what}");
        for n in 0..batches {
            let present = batch(name, n)
                .iter()
                .enumerate()
                .filter(|(i, raw)| {
                    let origin = format!("INBOX/{}", n * BATCH + i);
                    messages.contains(&(origin, BlobHash::of(raw)))
                })
                .count();
            // Un lot est entier ou absent, et entier s'il a été annoncé.
            assert!(present == 0 || present == BATCH, "{what} {name}{n}");
            let announced = done.contains(&format!("{name}{n}").as_str());
            assert!(present == BATCH || !announced, "{what} {name}{n} perdu");
        }
        assert!(messages.len() <= batches * BATCH);
    }
    w.check();

    // La suite du travail se fait normalement, et chaque lot est journalisé une seule fois.
    let w = w.reopen_with(|c| {
        scenario(&root, Faults::default());
        *c = tuned(&clock);
    });
    w.check();
    let contents = w.contents();
    assert_eq!(contents.len(), 1, "{what}");
    assert_eq!(contents[&b].len(), 6 * BATCH, "{what}");
    assert_eq!(w.find("mot3x1").len(), 1, "{what}");
    let lines = journal_lines(&files);
    assert_eq!(sum(&lines, b), 18, "{what}");
    assert_eq!(sum(&lines, w.archive), 12, "{what}");
    for kind in ["deletion_requested", "deletion_completed"] {
        let count = lines.iter().filter(|l| l["type"] == kind).count();
        assert_eq!(count, 1, "{what} {kind}");
    }
    true
}

fn crash_everywhere(points: &[&str]) {
    for point in points {
        assert!(crash_at(point, 1), "{point} jamais atteint");
        crash_at(point, 2);
        crash_at(point, 5);
    }
}

#[test]
fn while_writing_a_pack() {
    crash_everywhere(&[
        "pack.before_create",
        "pack.created",
        "pack.registered",
        "pack.append",
    ]);
}

#[test]
fn while_committing_a_batch() {
    crash_everywhere(&[
        "pack.before_flush",
        "pack.flushed",
        "ingest.before_commit",
        "ingest.committed",
    ]);
}

#[test]
fn while_sealing_and_journaling() {
    crash_everywhere(&["pack.before_seal", "pack.sealed", "journal.appended"]);
}

#[test]
fn while_indexing_and_extracting() {
    crash_everywhere(&[
        "index.before_commit",
        "index.committed",
        "extract.before",
        "extract.stored",
        "extract.recorded",
    ]);
}

#[test]
fn while_deleting() {
    crash_everywhere(&[
        "delete.before_mark",
        "delete.marked",
        "purge.before_step",
        "purge.stepped",
        "purge.before_erase",
        "purge.erased",
    ]);
}
