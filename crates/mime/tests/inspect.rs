mod common;

use arcmail_core::{PartInfo, PartKind};
use arcmail_mime::{MAX_BODY_TEXT, extract_part, inspect};
use common::*;

fn names(parts: &[PartInfo]) -> Vec<&str> {
    parts.iter().filter_map(|p| p.filename.as_deref()).collect()
}

#[test]
fn decodes_headers() {
    let info = inspect(
        b"Subject: =?windows-1252?Q?Re=3A_caf=E9?=\r\n =?koi8-r?B?8NLJ18XU?=\r\nFrom: =?iso-8859-15?Q?Ren=E9_=A4?= <Rene@EXAMPLE.Com>\r\nTo: a@b.ch, \"B, C\" <c@d.ch>\r\nCc: g: e@f.ch;\r\nMessage-ID: <m3@x>\r\nIn-Reply-To: <m2@x>\r\nReferences: <m1@x> <m2@x>\r\nDate: Mon, 21 Dec 2026 10:00:00 +0100\r\n\r\nok",
    );
    assert_eq!(info.subject, "Re: caféПривет");
    assert_eq!(info.from[0].name.as_deref(), Some("René €"));
    assert_eq!(info.from[0].address, "Rene@example.com");
    assert_eq!(info.to.len(), 2);
    assert_eq!(info.to[1].name.as_deref(), Some("B, C"));
    assert_eq!(info.cc[0].address, "e@f.ch");
    assert_eq!(info.message_id.as_deref(), Some("m3@x"));
    assert_eq!(info.in_reply_to.as_deref(), Some("m2@x"));
    assert_eq!(info.references, ["m1@x", "m2@x"]);
    assert_eq!(info.thread_key, "m1@x");
    assert_eq!(info.date, Some(1_797_843_600));
    assert_eq!(info.body_text, "ok");
}

#[test]
fn thread_key_falls_back_to_the_subject() {
    let info = inspect(b"Subject: Re: Fwd:  Devis   2026\n\n");
    assert_eq!(info.thread_key, "devis 2026");
    assert_eq!(inspect(b"Message-ID: <a@b>\n\n").thread_key, "a@b");
}

#[test]
fn reads_raw_8_bit_and_declared_charsets() {
    assert_eq!(inspect(b"Subject: \xe9t\xe9 \x80\n\n").subject, "été €");
    assert_eq!(inspect("Subject: été\n\n".as_bytes()).subject, "été");
    assert_eq!(inspect(b"\n\n\xe9t\xe9").body_text.trim(), "été");
    for (charset, bytes, expected) in [
        ("shift_jis", &b"\x93\xfa\x96\x7b"[..], "日本"),
        ("gb18030", b"\xd6\xd0\xce\xc4", "中文"),
        ("koi8-r", b"\xf0\xd2\xc9", "При"),
        ("iso-8859-7", b"\xe1\xe2", "αβ"),
    ] {
        let mut raw = format!("Content-Type: text/plain; charset={charset}\n\n").into_bytes();
        raw.extend_from_slice(bytes);
        assert_eq!(inspect(&raw).body_text, expected, "{charset}");
    }
}

#[test]
fn strips_nul_everywhere() {
    let info = inspect(
        b"Subject: a\x00b =?utf-8?q?=00c?=\nFrom: \"x\x00\" <y\x00@z>\nMessage-ID: <i\x00d@z>\nContent-Type: multipart/mixed; boundary=b\n\n--b\n\ncor\x00ps\n--b\nContent-Type: application/x\x00y\nContent-Disposition: attachment; filename=\"n\x00m\"\nContent-ID: <c\x00>\n\nz\n--b--\n",
    );
    assert!(!format!("{info:?}").contains("\\0"));
    assert_eq!(info.subject, "ab c");
    assert_eq!(info.body_text, "corps");
    assert_eq!(names(&info.parts), ["nm"]);
}

#[test]
fn lists_every_attachment() {
    let typed = |t: &str, extra: &str| part(&format!("Content-Type: {t}{extra}"), b"data");
    let raw = multipart(
        "top",
        &[
            typed("text/plain", ""),
            typed("text/html", ""),
            typed(
                "image/png",
                "\r\nContent-ID: <logo@x>\r\nContent-Disposition: inline",
            ),
            typed("text/plain", "\r\nContent-Disposition: attachment"),
            typed("text/calendar; method=REQUEST", ""),
            typed("application/ms-tnef", "; name=winmail.dat"),
            typed("application/pkcs7-signature", "; name=smime.p7s"),
            typed("application/pkcs7-mime", ""),
            typed("application/pgp-signature", ""),
            typed("text/plain", "; name=journal.log"),
            typed("message/delivery-status", ""),
            typed(
                "application/pdf",
                "\r\nContent-ID: <p@x>\r\nContent-Disposition: attachment",
            ),
        ],
    );
    let info = inspect(&raw);
    assert_eq!(
        names(&info.parts),
        [
            "piece-jointe-1.png",
            "piece-jointe-2.txt",
            "piece-jointe-3.ics",
            "winmail.dat",
            "smime.p7s",
            "piece-jointe-6.p7m",
            "piece-jointe-7.asc",
            "journal.log",
            "piece-jointe-9.bin",
            "piece-jointe-10.pdf",
        ]
    );
    assert_eq!(info.parts[0].kind, PartKind::Inline);
    assert_eq!(info.parts[0].content_id.as_deref(), Some("logo@x"));
    assert!(
        info.parts[1..]
            .iter()
            .all(|p| p.kind == PartKind::Attachment)
    );
    assert!(info.has_attachments());
    check_all(&raw);
}

#[test]
fn opens_attached_messages_plain_or_encoded() {
    let data = noise(2000, 1);
    let mut joined = b"Subject: =?utf-8?q?Facture_n=C2=B0_1?=\r\n".to_vec();
    joined.extend(multipart(
        "in",
        &[
            part("Content-Type: text/plain", b"corps interne"),
            attachment("facture.pdf", &data),
        ],
    ));
    let plain = part("Content-Type: message/rfc822", &joined);
    let encoded = part(
        "Content-Type: message/rfc822\r\nContent-Transfer-Encoding: base64",
        &b64(&joined, 76, "\r\n"),
    );
    let raw = multipart("out", &[plain, encoded]);
    let info = inspect(&raw);
    assert_eq!(
        names(&info.parts),
        [
            "Facture n° 1.eml",
            "facture.pdf",
            "Facture n° 1.eml",
            "facture.pdf"
        ]
    );
    assert_eq!(info.parts[0].kind, PartKind::Message);
    assert_eq!(info.parts[2].kind, PartKind::Message);
    assert_eq!(info.body_text, "");
    for i in [0, 2] {
        assert_eq!(extract_part(&raw, i).unwrap().1, joined);
    }
    for i in [1, 3] {
        assert_eq!(extract_part(&raw, i).unwrap().1, data);
    }
    assert!(extract_part(&raw, 4).is_none());
    check_all(&raw);
}

#[test]
fn decodes_and_cleans_file_names() {
    for (header, expected) in [
        ("filename*=iso-8859-1''r%E9sum%E9.pdf", "résumé.pdf"),
        (
            "filename*0*=utf-8''%e2%82%ac;\r\n filename*1=\" fin.txt\"",
            "€ fin.txt",
        ),
        ("filename=\"=?shift_jis?B?k/qWew==?=.doc\"", "日本.doc"),
        ("filename=\"../../etc/passwd\"", "passwd"),
        ("filename=\"C:\\\\temp\\\\a..b\"", "a.b"),
        (
            "filename=\"=?utf-8?q?facture=E2=80=AEfdp.exe?=\"",
            "facturefdp.exe",
        ),
        ("filename=\"..\"", "piece-jointe-1.txt"),
        ("filename=\"=?utf-8?q?a=0D=0Ab?=\"", "ab"),
    ] {
        let raw = part(&format!("Content-Disposition: attachment; {header}"), b"x");
        assert_eq!(names(&inspect(&raw).parts), [expected], "{header}");
    }
    let long = format!(
        "Content-Disposition: attachment; filename=\"{}.pdf\"",
        "é".repeat(400)
    );
    let name = inspect(&part(&long, b"x")).parts[0]
        .filename
        .clone()
        .unwrap();
    assert!(name.len() <= 200 && name.ends_with(".pdf"));
}

#[test]
fn builds_body_text() {
    let html = "<html><head><title>t</title><style>p{x}</style></head><body><script>alert(1)</script><p>Bonjour &eacute;</p></body></html>";
    let raw = part("Content-Type: text/html", html.as_bytes());
    assert_eq!(inspect(&raw).body_text.trim(), "Bonjour é");
    let alternative = multipart(
        "a",
        &[
            part("Content-Type: text/plain", b"version texte"),
            part("Content-Type: text/html", b"<p>version html</p>"),
        ],
    );
    assert_eq!(inspect(&alternative).body_text, "version texte");
    assert!(inspect(&alternative).parts.is_empty());
    let huge = part(
        "Content-Type: text/plain",
        "é".repeat(MAX_BODY_TEXT).as_bytes(),
    );
    assert!(inspect(&huge).body_text.len() <= MAX_BODY_TEXT);
}

#[test]
fn broken_messages_stay_readable() {
    let missing = b"Content-Type: multipart/mixed; boundary=absent\n\ntexte sans frontiere";
    assert_eq!(inspect(missing).body_text, "texte sans frontiere");
    let headerless_part =
        b"Content-Type: multipart/mixed; boundary=b\n\n--b\ndirectement le texte\n--b--\n";
    assert_eq!(inspect(headerless_part).body_text, "directement le texte");
    let junk = b"Subject: s\nligne parasite\nContent-Type: application/zip\n\nPK";
    assert_eq!(inspect(junk).parts.len(), 1);
    let mbox = b"From a@b Mon Dec 21 2026\nSubject: s\n\n";
    assert_eq!(inspect(mbox).subject, "s");
}

/// Un seul mail aux destinataires sans nombre a fait tomber un serveur : la mémoire d'analyse, la base
/// et la lecture du dossier en dépendent.
#[test]
fn recipients_without_number_are_capped() {
    let field = format!("To: {}\r\n", "a,".repeat(400_000));
    let raw = format!(
        "From: x@example.com\r\n{}Subject: S\r\n\r\ncorps",
        field.repeat(20)
    );
    let started = std::time::Instant::now();
    let info = arcmail_mime::inspect(raw.as_bytes());
    assert_eq!(info.to.len(), 1000);
    assert_eq!(
        (info.subject.as_str(), info.body_text.as_str()),
        ("S", "corps")
    );
    assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());

    // Chaque adresse aussi : mille noms de 64 Kio en feraient autant.
    let long = format!(
        "Cc: \"{}\" <{}@example.com>\r\n\r\n",
        "n".repeat(60_000),
        "l".repeat(60_000)
    );
    let cc = arcmail_mime::inspect(long.as_bytes()).cc.remove(0);
    assert!(cc.name.unwrap().len() <= 1000 && cc.address.len() <= 1000);
}

/// Mille adresses au plafond, ou un identifiant sans fin, pèsent des Mo que chaque lecture du dossier relit.
#[test]
fn a_field_weighs_little_whatever_it_holds() {
    let long = |i: usize| {
        format!(
            "\"{}{i}\" <{}{i}@example.com>",
            "n".repeat(900),
            "l".repeat(900)
        )
    };
    let list: Vec<_> = (0..400).map(long).collect();
    let field = |name: &str| format!("{name}: {}\r\n", list.join(", "));
    let id = "i".repeat(60_000);
    let raw = format!(
        "{0}{0}{1}Subject: S\r\nMessage-ID: <{id}@x>\r\nReferences: <{id}@x> <b@x>\r\n\r\n",
        field("From"),
        field("To")
    );
    let info = inspect(raw.as_bytes());
    for list in [&info.from, &info.to] {
        let bytes = |a: &arcmail_core::Address| a.name.as_ref().unwrap().len() + a.address.len();
        let total: usize = list.iter().map(bytes).sum();
        assert!((60_000..=65_536).contains(&total), "{total}");
        assert!(list[0].address.ends_with("0@example.com"));
    }
    assert_eq!(info.message_id.unwrap().len(), 1000);
    assert_eq!(info.thread_key.len(), 1000);
    assert_eq!(info.references[1], "b@x");
}

#[test]
fn several_parts_come_in_one_reading() {
    let part = |i: usize| format!("--b\r\nContent-Type: application/x\r\n\r\npiece {i}\r\n");
    let raw = format!(
        "Content-Type: multipart/mixed; boundary=b\r\n\r\n{}--b--\r\n",
        (0..5).map(part).collect::<String>()
    );
    let found = arcmail_mime::extract_parts(raw.as_bytes(), |n| n != 1, 14);
    let same: Vec<_> = [0, 2]
        .iter()
        .map(|&n| extract_part(raw.as_bytes(), n).unwrap())
        .collect();
    assert_eq!(found, same);
}

/// Des millions de lignes d'en-tête : les premières comptent, le corps reste lisible.
#[test]
fn header_lines_without_number_are_capped() {
    let raw = format!("Subject: S\r\n{}\r\ncorps", "a:\n".repeat(3_000_000));
    let info = arcmail_mime::inspect(raw.as_bytes());
    assert_eq!(
        (info.subject.as_str(), info.body_text.as_str()),
        ("S", "corps")
    );
}
