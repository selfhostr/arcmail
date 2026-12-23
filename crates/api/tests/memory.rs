//! La mémoire d'un ZIP de pièces jointes. Dans son propre processus : c'est lui qu'on mesure.

#![allow(clippy::unwrap_used)]

#[allow(dead_code)]
#[path = "api/common.rs"]
mod common;

use arcmail_core::{FolderPath, IncomingMessage, IngestOutcome, IngestSink, Origin};
use common::World;

const MIB: usize = 1 << 20;

/// Une pièce incompressible dans un message joint, lui-même joint, et ainsi de suite : chaque
/// niveau est une pièce qui contient toutes les suivantes.
fn nested(levels: usize, size: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut text = String::with_capacity(size + size / 32);
    while text.len() < size {
        for _ in 0..4 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            text += &format!("{state:016x}");
        }
        text += "\r\n";
    }
    let mut mail = format!(
        "Subject: fond\r\nContent-Type: application/x-bruit; name=bruit\r\n\
         Content-Disposition: attachment\r\n\r\n{text}"
    );
    for n in 0..levels {
        mail = format!(
            "Subject: niveau {n}\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=b{n}\r\n\r\n\
             --b{n}\r\nContent-Type: message/rfc822\r\n\r\n{mail}\r\n--b{n}--\r\n"
        );
    }
    mail.into_bytes()
}

/// Pic de mémoire depuis la dernière remise à zéro.
fn peak() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmHWM")).unwrap();
    let kib: usize = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kib * 1024
}

#[tokio::test(flavor = "multi_thread")]
async fn nested_messages_do_not_multiply_the_memory_of_a_zip() {
    let world = World::new().await;
    let raw = nested(14, 8 * MIB);
    let size = raw.len();
    let control = world.engine.control();
    let admin = control.authenticate(world.token("admin").unwrap()).unwrap();
    let handle = world.engine.tenant(&admin, world.tenant).unwrap();
    let incoming = IncomingMessage {
        raw,
        origin: Origin::Import {
            reference: "imbriqué".into(),
        },
        internal_date: None,
        flags: Vec::new(),
    };
    let folder = FolderPath(vec!["INBOX".into()]);
    let sink = handle.sink(&admin).unwrap();
    let stored = sink
        .ingest(world.archive, &folder, vec![incoming], Vec::new(), None)
        .await
        .unwrap();
    let IngestOutcome::Stored(id) = stored[0] else {
        panic!("message non archivé : {stored:?}");
    };
    let url = world.url(&format!("/messages/{id}/attachments.zip"));
    let request = axum::http::Request::get(&url)
        .header(
            "authorization",
            format!("Bearer {}", world.token("user").unwrap()),
        )
        .body(axum::body::Body::empty())
        .unwrap();
    // Remet le pic au niveau présent.
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let before = peak();
    let response = tower::ServiceExt::oneshot(world.router.clone(), request)
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let used = peak().saturating_sub(before);
    println!("message : {} Mio, pic : {} Mio", size / MIB, used / MIB);
    // Le corps n'est pas lu : ce qui reste en mémoire est au serveur.
    assert!(
        used < 6 * size,
        "{} Mio pour {} Mio",
        used / MIB,
        size / MIB
    );
    // En lots, et pourtant complet : chaque niveau, puis la pièce du fond.
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(body)).unwrap();
    assert_eq!(zip.len(), 15);
    let sizes: Vec<u64> = (0..zip.len())
        .map(|i| zip.by_index(i).unwrap().size())
        .collect();
    assert!(sizes.iter().all(|&s| s >= 8 << 20), "{sizes:?}");
}
