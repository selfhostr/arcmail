use crate::{common::*, helpers::*};
use arcmail_core::BlobHash;
use arcmail_engine::*;
use arcmail_meta::{MetaDb, Pack, PackUpdate, Relocation};
use arcmail_store::{Compression, PackParams, PackReader, TenantKey};
use std::{collections::HashMap, fs};

#[test]
fn sealed_packs_become_strong_once() {
    let w = World::with(small);
    let messages: Vec<_> = (0..20).map(|i| with_doc(i, i)).collect();
    w.put(&messages);
    w.drain();
    let before = w.contents();
    assert!(packs(&w).iter().any(|p| p.sealed));

    let status = task(&w, MaintenanceTask::Recompress);
    assert!(!done(&status).starts_with("0 "), "{status:?}");
    let strong = |w: &World| {
        let all = packs(w);
        let sealed = all.iter().filter(|p| p.sealed);
        sealed.clone().count() > 0 && sealed.clone().all(|p| p.compression.starts_with("strong-"))
    };
    assert!(strong(&w));
    assert_eq!(w.contents(), before);
    w.check();
    assert!(done(&task(&w, MaintenanceTask::Recompress)).starts_with("0 "));

    // L'archivage continue en profil rapide, et une compaction garde le profil fort.
    w.delete(w.archive);
    w.drain();
    let w = w.reopen_with(small);
    w.check();
}

#[test]
fn a_conversation_is_kept_together() {
    let w = World::with(|c| c.pack_target_bytes = 30 << 10);
    // Entrelacées à l'archivage, réunies par la recompression.
    let messages: Vec<_> = (0..40)
        .flat_map(|n| (0..10).map(move |thread| reply(thread, n)))
        .collect();
    for (i, batch) in messages.chunks(50).enumerate() {
        put(&w.sink(), w.archive, "INBOX", i * 50, batch).unwrap();
    }
    w.drain();
    let before = w.contents();
    settings(&w, |s| s.recompression.block_size = 4 << 10);
    task(&w, MaintenanceTask::Recompress);
    let sealed: Vec<_> = packs(&w).into_iter().filter(|p| p.sealed).collect();
    assert!(
        sealed.iter().all(|p| p.compression == "strong-19"),
        "{sealed:?}"
    );

    // Dans chaque pack, une conversation tient d'un seul tenant.
    let key = w.engine.control().tenant_key(w.tenant).unwrap();
    let key = TenantKey::from_bytes(*key.expose());
    for pack in &sealed {
        let reader = PackReader::open(pack_path(&w, pack.id), &key).unwrap();
        let mut threads = Vec::new();
        for content in reader.iter().unwrap() {
            let data = content.unwrap().data;
            let text = String::from_utf8_lossy(&data).into_owned();
            let from = text.find("Message-ID: <").unwrap() + 13;
            threads.push(text.as_bytes()[from]);
        }
        let mut runs = threads.clone();
        runs.dedup();
        let mut distinct = runs.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(runs.len(), distinct.len(), "{threads:?}");
    }
    assert_eq!(w.contents(), before);
    let w = w.reopen();
    assert_eq!(w.contents(), before);
    w.check();
}

/// Réécrit un pack comme le faisait la recompression quand elle avait un dictionnaire.
fn rewrite_with_dictionary(w: &World, key: &TenantKey, pack: &Pack) {
    let reader = PackReader::open(pack_path(w, pack.id), key).unwrap();
    let params = PackParams {
        tenant: w.tenant,
        archive: pack.archive,
        compression: Compression::STRONG,
        dictionary: Some(b"corps du message, fragment d'un message disparu"),
    };
    let dir = w.tenant_dir().join("packs");
    let new = arcmail_store::rewrite(&dir, key, &[&reader], |_| true, |_| (), &params);
    let new = new.unwrap().unwrap();
    let meta = MetaDb::open(w.tenant_dir().join("meta.sqlite"), w.tenant).unwrap();
    let sizes: HashMap<_, _> = meta
        .pack_blobs(pack.id)
        .unwrap()
        .into_iter()
        .map(|b| (b.hash, b.stored_size))
        .collect();
    let moves: Vec<_> = new
        .moved
        .iter()
        .map(|m| Relocation {
            hash: m.hash,
            from: m.from,
            to: m.to,
            stored_size: sizes[&m.hash],
        })
        .collect();
    let update = PackUpdate {
        id: new.pack.info.pack,
        archive: pack.archive,
        size: new.pack.len,
        sealed: true,
        file_hash: Some(BlobHash(new.pack.file_hash)),
        compression: "strong-19-dict".into(),
    };
    meta.relocate(&[update], &moves, NOW, &[]).unwrap();
    meta.remove_pack(pack.id).unwrap();
    fs::remove_file(pack_path(w, pack.id)).unwrap();
}

#[test]
fn a_pack_with_a_dictionary_stays_readable_until_it_is_rewritten() {
    let w = World::with(small);
    w.put(&(0..20).map(|i| with_doc(i, i)).collect::<Vec<_>>());
    w.drain();
    let before = w.contents();
    let key = w.engine.control().tenant_key(w.tenant).unwrap();
    let key = TenantKey::from_bytes(*key.expose());
    let old: Vec<_> = packs(&w).into_iter().filter(|p| p.sealed).collect();
    assert!(!old.is_empty());
    for pack in &old {
        rewrite_with_dictionary(&w, &key, pack);
    }
    let with_dictionary = |w: &World| {
        let sealed = packs(w).into_iter().filter(|p| p.sealed);
        let reader = |p: Pack| PackReader::open(pack_path(w, p.id), &key).unwrap();
        sealed
            .filter(|p| reader(p.clone()).info().has_dictionary)
            .count()
    };
    // Ce que laisse une version plus ancienne : le dictionnaire du client, et son réglage.
    let leftover = w.tenant_dir().join("maintenance/dictionary");
    fs::write(&leftover, "fragments").unwrap();
    settings(&w, |s| s.window_hours = 7);
    let path = w.dir.path().join("maintenance.json");
    let stored = fs::read_to_string(&path).unwrap();
    let older = stored.replacen("\"level\"", "\"dictionary_bytes\": 114688, \"level\"", 1);
    assert_ne!(older, stored);
    fs::write(&path, older).unwrap();

    let w = w.reopen_with(small);
    assert_eq!(with_dictionary(&w), old.len());
    assert_eq!(w.contents(), before);
    w.check();
    assert!(!leftover.exists());
    let read = w.engine.maintenance_settings(&root()).unwrap();
    assert_eq!(read.window_hours, 7);

    let status = task(&w, MaintenanceTask::Recompress);
    assert!(
        done(&status).starts_with(&format!("{} ", old.len())),
        "{status:?}"
    );
    assert_eq!(with_dictionary(&w), 0);
    assert_eq!(w.contents(), before);
    w.check();
    assert!(done(&task(&w, MaintenanceTask::Recompress)).starts_with("0 "));
}

#[test]
fn turned_off_it_leaves_packs_alone() {
    let w = World::with(small);
    w.put(&(0..20).map(|i| with_doc(i, i)).collect::<Vec<_>>());
    settings(&w, |s| s.recompression.enabled = false);
    let status = w.t().maintenance_status(&w.admin).unwrap();
    let status = status
        .iter()
        .find(|s| s.task == MaintenanceTask::Recompress)
        .unwrap();
    assert_eq!(status.next_at, None);
    task(&w, MaintenanceTask::Compact);
    let label = |p: &arcmail_meta::Pack| p.compression.clone();
    assert!(packs(&w).iter().map(label).all(|l| l.starts_with("zstd-")));
}
