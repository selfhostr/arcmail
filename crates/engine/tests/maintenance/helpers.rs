use crate::{
    builder::MessageBuilder,
    common::{World, file, import_only, mail, named, noise, put, root},
};
use arcmail_core::{AccountId, ArchiveId, PackId};
use arcmail_engine::*;
use arcmail_meta::{MetaDb, Pack};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tempfile::TempDir;

pub const DAY: i64 = 86_400;

/// Hors de la mémoire partagée, trop petite dans un conteneur pour la réserve d'une sauvegarde.
pub fn on_disk() -> TempDir {
    tempfile::tempdir().unwrap()
}

/// Petits packs : quelques messages suffisent à en sceller plusieurs.
pub fn small(c: &mut EngineConfig) {
    c.pack_target_bytes = 40 << 10;
    c.purge_batch = 3;
}

/// Un document incompressible, le même pour un même `n`.
pub fn with_doc(message: usize, doc: usize) -> Vec<u8> {
    let data = noise(doc as u64, 9000);
    let doc = file("doc.bin", "application/octet-stream", data);
    mail(message, "corps du message", vec![doc])
}

/// Un message d'une conversation, à une date donnée.
pub fn reply(thread: usize, n: usize) -> Vec<u8> {
    MessageBuilder {
        subject: format!("Dossier {thread}"),
        date: 1_600_000_000 + i64::try_from(n).unwrap() * 3600,
        message_id: format!("{thread}.{n}@example.org"),
        references: (n > 0)
            .then(|| format!("{thread}.0@example.org"))
            .into_iter()
            .collect(),
        text: format!("Réponse {n} du dossier {thread}, avec les mêmes formules.\n").repeat(3),
        ..Default::default()
    }
    .build()
}

/// L'archive A, supprimée, a écrit des documents dont la moitié sert encore à B. Rend B.
pub fn half_dead(w: &World) -> ArchiveId {
    let b = w
        .t()
        .create_archive(&w.admin, w.account, &named("B"))
        .unwrap();
    let first: Vec<_> = (0..12).map(|i| with_doc(i, i)).collect();
    put(&w.sink(), w.archive, "INBOX", 0, &first).unwrap();
    let second: Vec<_> = (0..12)
        .filter(|i| i % 2 == 0)
        .map(|i| with_doc(100 + i, i))
        .collect();
    put(&w.sink(), b, "INBOX", 0, &second).unwrap();
    w.drain();
    w.delete(w.archive);
    w.drain();
    b
}

/// Un autre compte du même client, avec ses archives vides.
pub fn account<const N: usize>(w: &World, name: &str) -> (AccountId, [ArchiveId; N]) {
    let t = w.t();
    let id = t
        .create_account(&w.admin, &import_only(name), None)
        .unwrap();
    let archives = std::array::from_fn(|n| {
        let settings = named(&format!("{name}-{n}"));
        t.create_archive(&w.admin, id, &settings).unwrap()
    });
    (id, archives)
}

pub fn settings(w: &World, change: impl FnOnce(&mut MaintenanceSettings)) {
    let mut settings = w.engine.maintenance_settings(&root()).unwrap();
    change(&mut settings);
    w.engine
        .set_maintenance_settings(&root(), settings)
        .unwrap();
}

pub fn task(w: &World, task: MaintenanceTask) -> TaskStatus {
    w.t().run_maintenance(&w.admin, task).unwrap()
}

pub fn done(status: &TaskStatus) -> &str {
    match &status.last_outcome {
        Some(TaskOutcome::Done(text)) => text,
        other => panic!("{other:?}"),
    }
}

pub fn packs(w: &World) -> Vec<Pack> {
    let meta = MetaDb::open(w.tenant_dir().join("meta.sqlite"), w.tenant).unwrap();
    meta.packs().unwrap()
}

/// Rien à lui reprocher à elle, même si une plus récente existe.
pub fn is_sound(check: &BackupCheck) -> bool {
    let alone = BackupCheck {
        newer: Vec::new(),
        ..check.clone()
    };
    alone.is_faithful()
}

pub fn pack_path(w: &World, id: PackId) -> PathBuf {
    w.tenant_dir().join("packs").join(format!("{id}.pack"))
}

pub fn flip(path: &Path, at: usize) {
    let mut bytes = fs::read(path).unwrap();
    bytes[at] ^= 0x40;
    fs::write(path, bytes).unwrap();
}

type Action = Box<dyn FnOnce() + Send>;

/// Exécute une action quand un point d'arrêt est atteint, une seule fois.
#[derive(Clone, Default)]
pub struct Trap(Arc<Mutex<Option<(&'static str, Action)>>>);

impl Trap {
    pub fn set(&self, point: &'static str, action: impl FnOnce() + Send + 'static) {
        *self.0.lock().unwrap() = Some((point, Box::new(action)));
    }

    pub fn is_set(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }

    pub fn faults(&self) -> Faults {
        let trap = Arc::clone(&self.0);
        Faults::new(move |point| {
            let action = trap.lock().unwrap().take_if(|(p, _)| *p == point);
            if let Some((_, action)) = action {
                action();
            }
            Fault::None
        })
    }
}

/// Arrêt simulé au `nth` passage d'un point. `hit` dit s'il a eu lieu.
#[derive(Clone, Default)]
pub struct Bomb(Arc<Mutex<Option<(&'static str, u32)>>>);

impl Bomb {
    pub fn arm(&self, point: &'static str, nth: u32) {
        *self.0.lock().unwrap() = Some((point, nth));
    }

    /// Désarme ; vrai si l'arrêt a eu lieu.
    pub fn hit(&self) -> bool {
        self.0.lock().unwrap().take().is_none()
    }

    pub fn faults(&self) -> Faults {
        let armed = Arc::clone(&self.0);
        Faults::new(move |point| {
            let mut armed = armed.lock().unwrap();
            match armed.as_mut() {
                Some((wanted, left)) if *wanted == point => {
                    *left -= 1;
                    if *left == 0 {
                        *armed = None;
                        return Fault::Crash;
                    }
                }
                _ => {}
            }
            Fault::None
        })
    }
}

/// Droits d'un fichier : `0` le rend illisible, comme un disque qui refuse de répondre.
pub fn mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// L'administrateur de l'instance : « l'heure est juste ».
pub fn confirm_clock(w: &World) {
    let shown = w.t().clock(&root()).unwrap().now;
    w.t().accept_clock(&root(), shown).unwrap();
}
