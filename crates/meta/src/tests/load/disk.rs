//! Ce que les autres attendent pendant une ingestion soutenue dans une grosse base.
//!
//! Sur la base laissée par le test de charge, ou mieux sur une copie (elle est modifiée) :
//!
//! ```text
//! env ARCMAIL_LOAD_DIR=/target/copie ARCMAIL_DISK_PHASES=0,65536,8192 \
//!     cargo test -p arcmail-meta --release load::disk:: -- --ignored --nocapture
//! ```
//!
//! `ARCMAIL_DISK_PHASES` : la limite du WAL en pages à chaque phase, 0 pour le témoin sans
//! ingestion. `ARCMAIL_DISK_SECS` : durée d'une phase. Le disque est saturé exprès : pas plus de
//! deux minutes d'ingestion à la suite sur une machine partagée.

use super::*;
use arcmail_control::{Control, MasterKeySource, NewUser};
use arcmail_core::MessageId;
use std::{io::Seek, sync::Mutex};

const PASSWORD: &str = "essai de charge, mot de passe";
const PAUSE: Duration = Duration::from_millis(200);

/// Ce que l'ingestion est en train de faire.
#[derive(Clone, Copy, PartialEq)]
enum Doing {
    Commit,
    Checkpoint,
    Other,
}

struct Span {
    doing: Doing,
    from: Instant,
    to: Instant,
}

#[derive(Default)]
struct Samples(Mutex<Vec<(Instant, Duration)>>);

impl Samples {
    fn time(&self, f: impl FnOnce()) {
        let start = Instant::now();
        f();
        crate::lock(&self.0).push((start, start.elapsed()));
    }

    /// Médiane, 99e centile, maximum, et ce que faisait l'ingestion pendant les attentes longues.
    fn line(&self, name: &str, spans: &[Span]) -> String {
        let all = crate::lock(&self.0);
        let mut sorted: Vec<Duration> = all.iter().map(|s| s.1).collect();
        sorted.sort();
        if sorted.is_empty() {
            return format!("  {name} : aucune mesure");
        }
        let at = |p: usize| sorted[(sorted.len() - 1) * p / 100];
        let slow: Vec<_> = all
            .iter()
            .filter(|s| s.1 > Duration::from_secs(1))
            .collect();
        // La part de chaque attente longue passée pendant chaque activité.
        let share = |doing: Doing| -> f64 {
            slow.iter()
                .flat_map(|(start, took)| {
                    let end = *start + *took;
                    spans.iter().filter(|s| s.doing == doing).map(move |s| {
                        end.min(s.to)
                            .saturating_duration_since((*start).max(s.from))
                            .as_secs_f64()
                    })
                })
                .sum()
        };
        format!(
            "  {name} : n {}, médiane {:.3?}, p99 {:.3?}, max {:.3?} ; {} au-delà de 1 s \
             (pendant : validation {:.0} s, report {:.0} s, reste {:.0} s)",
            sorted.len(),
            at(50),
            at(99),
            at(100),
            slow.len(),
            share(Doing::Commit),
            share(Doing::Checkpoint),
            share(Doing::Other),
        )
    }
}

fn meminfo(name: &str) -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
        .and_then(|l| l.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

/// Ce que le noyau dit du disque à un instant.
struct Disk {
    at: Instant,
    dirty_mb: u64,
    writeback_mb: u64,
    read_mb: u64,
    written_mb: u64,
}

/// Compteurs de tous les disques (`/proc/diskstats`, sans les partitions ni la mémoire).
fn disk_now() -> Disk {
    let stats = std::fs::read_to_string("/proc/diskstats").unwrap();
    let (mut read, mut wrote) = (0, 0);
    for line in stats.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let whole = f.len() > 9 && ["sda", "vda", "nvme0n1"].contains(&f[2]);
        if whole {
            read += f[5].parse::<u64>().unwrap_or(0) / 2000;
            wrote += f[9].parse::<u64>().unwrap_or(0) / 2000;
        }
    }
    Disk {
        at: Instant::now(),
        dirty_mb: meminfo("Dirty") / 1000,
        writeback_mb: meminfo("Writeback") / 1000,
        read_mb: read,
        written_mb: wrote,
    }
}

impl Samples {
    /// Les attentes de plus d'une seconde, une par ligne, avec ce que le disque faisait.
    fn slow(&self, name: &str, began: Instant, spans: &[Span], disk: &[Disk]) -> Vec<String> {
        let all = crate::lock(&self.0);
        let slow = all.iter().filter(|s| s.1 > Duration::from_secs(1));
        slow.map(|&(start, took)| {
            let end = start + took;
            let during: Vec<String> = spans
                .iter()
                .filter(|s| s.from < end && s.to > start && s.doing != Doing::Other)
                .map(|s| {
                    let what = match s.doing {
                        Doing::Commit => "validation",
                        _ => "report",
                    };
                    format!("{what} de {:.1?}", s.to - s.from)
                })
                .collect();
            let around = || disk.iter().filter(|d| d.at >= start && d.at <= end);
            let span = |f: fn(&Disk) -> u64| {
                let first = around().map(f).next().unwrap_or(0);
                around().map(f).next_back().unwrap_or(0).saturating_sub(first)
            };
            format!(
                "    {name} à {:.1?} : {took:.1?} ; {} ; lus {} Mo, écrits {} Mo, Dirty au plus {} Mo, \
                 Writeback au plus {} Mo",
                start - began,
                during.join(", "),
                span(|d| d.read_mb),
                span(|d| d.written_mb),
                around().map(|d| d.dirty_mb).max().unwrap_or(0),
                around().map(|d| d.writeback_mb).max().unwrap_or(0),
            )
        })
        .collect()
    }
}

fn control(dir: &Path) -> Control {
    let data = dir.join("control");
    let source = MasterKeySource::ManagedFile(data.join("master.key"));
    let control = Control::open(&data, source).unwrap();
    if let Some(token) = control.create_bootstrap_token().unwrap() {
        let admin = NewUser {
            login: "charge",
            password: PASSWORD,
        };
        control.create_first_admin(token.expose(), admin).unwrap();
    }
    control
}

/// Chronomètre `f` en boucle jusqu'à l'arrêt.
fn probe<'s>(
    scope: &'s std::thread::Scope<'s, '_>,
    stop: &'s AtomicBool,
    samples: &'s Samples,
    mut f: impl FnMut() + Send + 's,
) {
    scope.spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            samples.time(&mut f);
            std::thread::sleep(PAUSE);
        }
    });
}

#[test]
#[ignore = "charge : sature le disque, voir l'en-tête du fichier"]
fn waits_during_ingestion() {
    let dir = PathBuf::from(std::env::var_os("ARCMAIL_LOAD_DIR").expect("ARCMAIL_LOAD_DIR"));
    let phases: Vec<i32> = std::env::var("ARCMAIL_DISK_PHASES")
        .unwrap_or_else(|_| "0,65536".into())
        .split(',')
        .map(|p| p.parse().expect("ARCMAIL_DISK_PHASES"))
        .collect();
    let secs = env("ARCMAIL_DISK_SECS", 40);
    let load = Load {
        total: env("ARCMAIL_LOAD_MESSAGES", 30_000_000),
        dir: dir.clone(),
        max_bytes: 60_000_000_000,
        min_free: 40_000_000_000,
    };
    load.guard();
    let (mut db, archives) = load.open();
    // Les reports sont déclenchés ici, pour les chronométrer à part.
    db.wal_limit = i32::MAX;
    let control = control(&dir);
    let done: u64 = std::fs::read_to_string(dir.join("progress"))
        .unwrap()
        .parse()
        .unwrap();
    let messages = done * BATCH;
    let mut next = done;
    let mut picks = 0u64;
    for limit in phases {
        // Rien de la phase précédente ne reste à écrire.
        db.checkpoint(1);
        std::thread::sleep(Duration::from_secs(8));
        let [fsync, login, open, list] = [(); 4].map(|()| Samples::default());
        let stop = AtomicBool::new(false);
        let mut spans: Vec<Span> = Vec::new();
        let (before, mut counted) = (written(), 0u64);
        let mut disk: Vec<Disk> = Vec::new();
        let started = Instant::now();
        std::thread::scope(|s| {
            let mut file = std::fs::File::create(dir.join("sonde.bin")).unwrap();
            probe(s, &stop, &fsync, move || {
                file.rewind().unwrap();
                file.write_all(&[7; 4096]).unwrap();
                file.sync_all().unwrap();
            });
            let control = &control;
            probe(s, &stop, &login, move || {
                control.login("charge", PASSWORD, "127.0.0.1").unwrap();
            });
            let db = &db;
            let mut n = picks;
            probe(s, &stop, &open, move || {
                n += 1;
                let id = MessageId(i64::try_from(1 + mix(n) % messages).unwrap());
                db.message(id).unwrap();
            });
            let (load, archives) = (&load, &archives);
            let mut n = picks;
            probe(s, &stop, &list, move || {
                n += 1;
                let after = Cursor {
                    date: load.date_of(mix(!n) % messages),
                    instance: InstanceId(i64::MAX),
                };
                let scope = Scope::Archive(archives[1]);
                db.list_messages(&scope, Some(after), 50).unwrap();
            });
            picks += 100_000;
            let stop_ref = &stop;
            let sampler = s.spawn(move || {
                let mut seen = Vec::new();
                while !stop_ref.load(Ordering::Relaxed) {
                    seen.push(disk_now());
                    std::thread::sleep(PAUSE);
                }
                seen
            });
            while started.elapsed() < Duration::from_secs(secs) {
                if limit == 0 {
                    std::thread::sleep(PAUSE);
                    continue;
                }
                let mut mark = |doing, from: Instant| {
                    spans.push(Span {
                        doing,
                        from,
                        to: Instant::now(),
                    });
                };
                let from = Instant::now();
                let archive = archives[usize::try_from(archive_of(next)).unwrap()];
                let batch = load.batch(db, next, archive);
                mark(Doing::Other, from);
                let from = Instant::now();
                db.ingest_batch(&batch).unwrap();
                mark(Doing::Commit, from);
                let from = Instant::now();
                Load::drain(db);
                mark(Doing::Other, from);
                let from = Instant::now();
                if db.wal_pages.load(Ordering::Relaxed) >= limit {
                    db.checkpoint(limit);
                    mark(Doing::Checkpoint, from);
                }
                next += 1;
                counted += BATCH;
                std::fs::write(dir.join("progress"), next.to_string()).unwrap();
            }
            stop.store(true, Ordering::Relaxed);
            disk = sampler.join().unwrap();
        });
        let elapsed = started.elapsed().as_secs_f64();
        let durations = |doing: Doing| {
            let mut d: Vec<Duration> = spans
                .iter()
                .filter(|s| s.doing == doing)
                .map(|s| s.to - s.from)
                .collect();
            d.sort();
            let total: Duration = d.iter().sum();
            let at = |i: usize| d.get(i).copied().unwrap_or_default();
            format!(
                "{} fois, médiane {:.2?}, max {:.2?}, en tout {:.0?}",
                d.len(),
                at(d.len() / 2),
                at(d.len().saturating_sub(1)),
                total
            )
        };
        let [first, last] = [disk.first(), disk.last()].map(|d| d.unwrap());
        load.report(&format!(
            "WAL limité à {limit} pages, {elapsed:.0} s : {:.0} msg/s, {:.1} Ko écrits par message ; \
             disque : lus {} Mo, écrits {} Mo, Dirty au plus {} Mo, Writeback au plus {} Mo",
            counted as f64 / elapsed,
            (written() - before) as f64 / counted.max(1) as f64 / 1000.0,
            last.read_mb - first.read_mb,
            last.written_mb - first.written_mb,
            disk.iter().map(|d| d.dirty_mb).max().unwrap_or(0),
            disk.iter().map(|d| d.writeback_mb).max().unwrap_or(0),
        ));
        if limit != 0 {
            load.report(&format!("  validations : {}", durations(Doing::Commit)));
            load.report(&format!("  reports : {}", durations(Doing::Checkpoint)));
        }
        for (name, samples) in [
            ("fsync à côté", &fsync),
            ("connexion", &login),
            ("ouvrir un message", &open),
            ("liste de 50", &list),
        ] {
            load.report(&samples.line(name, &spans));
            for line in samples.slow(name, started, &spans, &disk) {
                load.report(&line);
            }
        }
    }
}
