//! Mémoire bornée sur un gros mbox et sur des ZIP hostiles.
//! Le premier est long : `cargo test -p arcmail-transfer --test memory -- --ignored`.
#![allow(clippy::unwrap_used)]
mod common;

use arcmail_core::{
    ArchiveId, Checkpoint, FolderPath, FolderState, IncomingMessage, IngestOutcome, IngestSink,
    MessageId, SinkError,
};
use arcmail_transfer::{CancelFlag, ImportOptions, UnpackLimits, import_mbox, unpack};
use std::{
    fs::File,
    io::{BufWriter, Seek, SeekFrom, Write},
    path::Path,
};

struct Discard;

impl IngestSink for Discard {
    async fn folder_state(&self, _: ArchiveId, _: &FolderPath) -> Result<FolderState, SinkError> {
        Ok(FolderState::default())
    }
    async fn ingest(
        &self,
        _: ArchiveId,
        _: &FolderPath,
        batch: Vec<IncomingMessage>,
        _: Vec<(u32, String)>,
        _: Option<Checkpoint>,
    ) -> Result<Vec<IngestOutcome>, SinkError> {
        Ok(vec![IngestOutcome::Stored(MessageId(1)); batch.len()])
    }
}

fn peak_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmHWM")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
#[ignore = "génère 500 Mo"]
fn large_mbox_uses_bounded_memory() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    let body = "une ligne de corps de message assez ordinaire\n".repeat(1000);
    let count = 11_000u64;
    let mut out = std::io::BufWriter::new(file.as_file_mut());
    for i in 0..count {
        write!(
            out,
            "From a@b Thu Jan  1 00:00:00 1970\nSubject: {i}\n\n{body}\n"
        )
        .unwrap();
    }
    out.flush().unwrap();
    drop(out);
    let size = file.as_file().metadata().unwrap().len();
    assert!(size > 500_000_000);

    let before = peak_kib();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let report = runtime
        .block_on(import_mbox(
            file.path(),
            ArchiveId(1),
            &ImportOptions::default(),
            &Discard,
            &CancelFlag::default(),
            &|_| {},
        ))
        .unwrap();
    assert_eq!(report.stored, count);
    let used = (peak_kib() - before) / 1024;
    println!("fichier {} Mo, pic +{used} Mio", size / 1_000_000);
    // Un lot de 32 Mio, quelques messages en transit et le tampon de lecture.
    assert!(used < 128, "{used} Mio");
}

/// Fin d'annuaire ZIP64 : `extra` octets d'extension, puis le repère et la fin ordinaire, saturée.
fn zip64_end(out: &mut (impl Write + Seek), entries: u64, size: u64, extra: u64) {
    let at = out.stream_position().unwrap();
    out.write_all(b"PK\x06\x06").unwrap();
    out.write_all(&(44 + extra).to_le_bytes()).unwrap();
    out.write_all(&[45, 0, 45, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        .unwrap();
    for n in [entries, entries, size, 0] {
        out.write_all(&n.to_le_bytes()).unwrap();
    }
    // Un trou : l'attaquant envoie ces octets, l'essai non.
    out.seek(SeekFrom::Current(i64::try_from(extra).unwrap()))
        .unwrap();
    out.write_all(b"PK\x06\x07\0\0\0\0").unwrap();
    out.write_all(&at.to_le_bytes()).unwrap();
    out.write_all(&[1, 0, 0, 0]).unwrap();
    out.write_all(b"PK\x05\x06\0\0\0\0").unwrap();
    out.write_all(&[0xff; 12]).unwrap();
    out.write_all(&[0, 0]).unwrap();
}

/// Ouvrir un ZIP ne doit pas coûter une mémoire proportionnelle à l'envoi : le serveur entier
/// s'arrêterait, pour tous les clients.
#[test]
fn hostile_zips_use_bounded_memory() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, fill: &dyn Fn(&mut BufWriter<File>)| {
        let path = dir.path().join(name);
        let mut out = BufWriter::new(File::create(&path).unwrap());
        fill(&mut out);
        out.flush().unwrap();
        path
    };
    let entries = 400_000u32;
    let directory = write("annuaire.zip", &|out| {
        for i in 0..entries {
            let mut header = [0; 46];
            header[..4].copy_from_slice(b"PK\x01\x02");
            header[28] = 8;
            out.write_all(&header).unwrap();
            write!(out, "{i:08}").unwrap();
        }
        let size = out.stream_position().unwrap();
        zip64_end(out, entries.into(), size, 0);
    });
    let signatures = write("signatures.zip", &|out| {
        for _ in 0..16 << 20 {
            out.write_all(b"PK\x01\x02").unwrap();
        }
        out.write_all(b"PK\x05\x06\0\0\0\0\x01\0\x01\0").unwrap();
        out.write_all(&[0xf0, 0xff, 0xff, 0xff, 1, 0, 0, 0, 0, 0])
            .unwrap();
    });
    let extension = write("extension.zip", &|out| zip64_end(out, 0, 0, 1 << 30));
    let limits = UnpackLimits {
        max_total_bytes: 1 << 20,
        max_entries: 10_000,
        min_free_bytes: 0,
    };
    let go = |path: &Path| {
        let before = peak_kib();
        let out = unpack(path, &dir.path().join("t"), limits, &CancelFlag::default());
        let used = (peak_kib() - before) / 1024;
        println!("{} : pic +{used} Mio, {out:?}", path.display());
        used
    };
    // Du plus petit pic au plus grand : seul un nouveau maximum se voit.
    let used = [&directory, &signatures, &extension].map(|p| go(p));
    assert!(used.iter().all(|u| *u < 16), "{used:?} Mio");
}
