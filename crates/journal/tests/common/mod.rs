#![allow(dead_code, clippy::unwrap_used)]

use arcmail_core::{ArchiveId, TenantId};
use arcmail_journal::{
    Actor, AnomalyKind, Event, Journal, KnownEvent, Now, TrustedClock, jiff::Timestamp,
};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

pub fn tenant() -> TenantId {
    "0192f000-0000-7000-8000-000000000001".parse().unwrap()
}

#[derive(Clone)]
pub struct TestClock(Arc<Mutex<Now>>);

impl TestClock {
    pub fn at(s: &str) -> Self {
        let now: Timestamp = s.parse().unwrap();
        Self(Arc::new(Mutex::new(now.into())))
    }
    pub fn set(&self, s: &str) {
        self.set_both(s, s);
    }
    /// L'heure de confiance, et celle du serveur.
    pub fn set_both(&self, trusted: &str, server: &str) {
        *self.0.lock().unwrap() = Now {
            trusted: trusted.parse().unwrap(),
            server: server.parse().unwrap(),
        };
    }
    pub fn open(&self, dir: &Path) -> arcmail_journal::Result<Journal> {
        Journal::open_with_clock(dir, tenant(), self.clock())
    }
    pub fn clock(&self) -> TrustedClock {
        let c = self.0.clone();
        Arc::new(move || *c.lock().unwrap())
    }
}

pub fn event(n: i64) -> Event {
    KnownEvent::DeletionRequested {
        archive: ArchiveId(n),
    }
    .into()
}

pub fn add(j: &Journal, n: i64) -> u64 {
    j.append(Actor::user(7), event(n)).unwrap()
}

pub fn kinds(j_dir: &Path) -> Vec<AnomalyKind> {
    arcmail_journal::verify(j_dir, tenant(), ..)
        .unwrap()
        .anomalies
        .iter()
        .map(|a| a.kind)
        .collect()
}

pub fn lines(path: &Path) -> Vec<Vec<u8>> {
    fs::read(path)
        .unwrap()
        .split_inclusive(|&b| b == b'\n')
        .map(<[u8]>::to_vec)
        .collect()
}

pub fn write_lines(path: &Path, lines: &[Vec<u8>]) {
    fs::write(path, lines.concat()).unwrap();
}

pub fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            fs::copy(e.path(), target).unwrap();
        }
    }
}
