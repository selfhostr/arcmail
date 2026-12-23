//! Un fichier réel par format, et ce qu'on doit en tirer.
#![allow(clippy::unwrap_used)]

mod common;

use arcmail_extract::{Extraction, Limits, SkipReason, extract};
use common::*;

fn run(content: &[u8], name: &str) -> Extraction {
    extract(
        content,
        "application/octet-stream",
        Some(name),
        &Limits::default(),
    )
}

fn text_of(content: &[u8], name: &str) -> String {
    match run(content, name) {
        Extraction::Text {
            text,
            truncated,
            skipped,
        } => {
            assert!(!truncated, "{name} tronqué");
            assert!(skipped.is_empty(), "{name} : {skipped:?}");
            assert!(
                !text.contains('\0') && !text.contains("  "),
                "{name} : {text:?}"
            );
            text
        }
        other => panic!("{name} : {other:?}"),
    }
}

fn expect(content: &[u8], name: &str, wanted: &[&str]) -> String {
    let text = text_of(content, name);
    for w in wanted {
        assert!(text.contains(w), "{name} : « {w} » absent de {text:?}");
    }
    text
}

#[test]
fn pdf_text_and_pages() {
    let two = save(pdf_document(&["première page", "seconde façade"], false));
    expect(&two, "a.pdf", &["première page\nseconde façade"]);
}

#[test]
fn pdf_without_text_is_no_text() {
    assert_eq!(
        run(&save(pdf_document(&[""], false)), "scan.pdf"),
        Extraction::NoText
    );
}

#[test]
fn pdf_encrypted() {
    assert_eq!(
        run(&encrypted_pdf("mot de passe"), "a.pdf"),
        Extraction::Encrypted
    );
    // Protégé contre la modification seulement : lisible.
    expect(&encrypted_pdf(""), "a.pdf", &["Secret protégé"]);
}

#[test]
fn pdf_form_cycle_fails_without_stack_overflow() {
    let pdf = save(pdf_document(&["x"], true));
    assert!(matches!(run(&pdf, "a.pdf"), Extraction::Failed { .. }));
}

#[test]
fn word_processing() {
    let text = expect(
        &docx(),
        "a.docx",
        &[
            "Contrat de prévoyance",
            "cellule\nvoisine",
            "A & B été",
            "à vérifier",
            "note léguée",
        ],
    );
    assert!(text.find("En-tête société") < text.find("Contrat"));
    assert!(text.ends_with("Pied de page général"));
    expect(
        &doc(),
        "a.doc",
        &[
            "Rapport annuel été",
            "éléphant, garçon, noël.",
            "Dernière ligne.",
        ],
    );
    expect(
        &odt(),
        "a.odt",
        &["Procès-verbal\nSéance du comité", "en-tête répété"],
    );
    expect(
        &rtf(),
        "a.rtf",
        &["En-tête", "Résumé de l'€té", "gras suite", "pied à part"],
    );
    assert!(!text_of(&rtf(), "a.rtf").contains("Arial"));
    assert!(!text_of(&rtf(), "a.rtf").contains("Caché"));
}

#[test]
fn spreadsheets() {
    expect(
        &xlsx(),
        "a.xlsx",
        &[
            "Dépenses",
            "Libellé Août",
            "électricité 1250.5",
            "Zürich",
            "payé",
        ],
    );
    expect(
        &xls(),
        "a.xls",
        &["Désignation Montant", "Café crème 1250", "Électricité 87.5"],
    );
    expect(&xlsb(), "a.xlsb", &["Trésorerie", "solde créditeur"]);
    // La répétition de cent millions de colonnes n'est pas développée.
    expect(&ods(), "a.ods", &["Année", "reçu\npayé"]);
}

/// Un enregistrement BIFF.
fn record(kind: u16, data: &[u8]) -> Vec<u8> {
    let len = u16::try_from(data.len()).unwrap();
    [&kind.to_le_bytes()[..], &len.to_le_bytes(), data].concat()
}

/// Cellule de BIFF3 ou 4 : ligne, colonne, format, puis la valeur.
fn biff_cell(kind: u16, row: u16, value: &[u8]) -> Vec<u8> {
    record(kind, &[&row.to_le_bytes()[..], &[0; 4], value].concat())
}

#[test]
fn spreadsheets_of_excel_2_to_4() {
    let biff4 = [
        record(0x0409, &[0, 0, 0x10, 0, 0, 0]),
        record(0x0042, &1252u16.to_le_bytes()),
        biff_cell(0x0204, 0, b"\x08\x00Tr\xe9sor \x80"),
        biff_cell(0x0203, 1, &12.5f64.to_le_bytes()),
        // 4200 en centièmes.
        biff_cell(0x027E, 1, &((4200u32 << 2) | 3).to_le_bytes()),
        biff_cell(0x0406, 2, &7.25f64.to_le_bytes()),
        record(0x000A, &[]),
    ]
    .concat();
    assert_eq!(text_of(&biff4, "a.xls"), "Trésor €\n12.5 42\n7.25");
    let biff2 = [
        record(0x0009, &[2, 0, 0x10, 0]),
        record(0x0004, b"\x00\x00\x00\x00\x00\x00\x00\x05d\xe9pot"),
        record(0x0002, b"\x01\x00\x00\x00\x00\x00\x00\x39\x30"),
        record(0x000A, &[]),
    ]
    .concat();
    assert_eq!(text_of(&biff2, "a.xls"), "dépot\n12345");
    let locked = [&biff4[..10], &record(0x002F, &[0; 4])].concat();
    assert_eq!(run(&locked, "a.xls"), Extraction::Encrypted);
    assert!(matches!(
        run(&biff4[..14], "a.xls"),
        Extraction::Failed { .. }
    ));
}

/// Fichier enregistré pour PowerPoint 95 et 97 à la fois.
#[test]
fn presentation_in_two_formats() {
    let ancient = [0xAA; 40];
    let mut atom = Vec::new();
    let text: Vec<u8> = "Stratégie"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    atom.extend([0, 0, 0xA0, 0x0F]);
    atom.extend(u32::try_from(text.len()).unwrap().to_le_bytes());
    atom.extend(text);
    let file = ole_of(&[
        ("/PowerPoint Document", &ancient),
        ("/PP97_DUALSTORAGE/PowerPoint Document", &atom),
    ]);
    assert_eq!(text_of(&file, "a.ppt"), "Stratégie");
}

#[test]
fn presentations() {
    let text = expect(
        &pptx(),
        "a.pptx",
        &[
            "deuxième",
            "dixième",
            "note de l'orateur préparée",
            "remarque côté",
        ],
    );
    assert!(text.find("deuxième") < text.find("dixième"));
    expect(
        &ppt(),
        "a.ppt",
        &["Présentation de la stratégie", "qualité à Genève"],
    );
    expect(&odp(), "a.odp", &["Diapo présentée", "notes cachées"]);
}

#[test]
fn html_and_plain_text() {
    let html = b"<!DOCTYPE html><html><head><meta charset=\"iso-8859-1\"><style>p{}</style>\
        <script>var a = '</p>';</script></head><body><!-- cach\xe9 --><p title=\"a>b\">\xc9t\xe9&nbsp;&amp;&#x20AC;</p>\
        <table><tr><td>un</td><td>deux</td></tr></table>1 < 2</body></html>";
    assert_eq!(text_of(html, "a.html"), "Été &€\nun deux\n1 < 2");
    assert_eq!(text_of(b"d\xe9j\xe0 vu", "a.txt"), "déjà vu");
    assert_eq!(text_of("\u{feff}à\tb\u{0}".as_bytes(), "a.txt"), "à b");
    let utf16: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain("été".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    assert_eq!(text_of(&utf16, "a.csv"), "été");
    expect(
        b"<?xml version=\"1.0\"?><f ville=\"N\xc3\xaemes\"/>",
        "a.xml",
        &["Nîmes"],
    );
    expect(b"{\"pr\xc3\xa9nom\": \"Zo\xc3\xa9\"}", "a.json", &["Zoé"]);
}

#[test]
fn calendar_and_contacts() {
    let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:123\r\nSUMMARY:Réunion d'é\r\n quipe\\, salle B\r\n\
        ATTENDEE;CN=\"Zoé Favre\":mailto:zoe@exemple.ch\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let text = expect(
        ics.as_bytes(),
        "a.ics",
        &[
            "Réunion d'équipe, salle B",
            "Zoé Favre mailto:zoe@exemple.ch",
        ],
    );
    assert!(!text.contains("123") && !text.contains("VEVENT"));
    let vcf = "BEGIN:VCARD\nFN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:Andr=C3=\n=A9\nPHOTO;ENCODING=b:AAAA\nORG:Société;Vente\nEND:VCARD\n";
    assert_eq!(text_of(vcf.as_bytes(), "a.vcf"), "André\nSociété Vente");
}

#[test]
fn mail_attachments() {
    expect(
        &eml(),
        "a.eml",
        &[
            "Réunion",
            "René rene@exemple.ch",
            "Voilà le projet",
            "annexe.txt\ndétail annexé",
            "enchâssé",
            "corps imbriqué",
        ],
    );
    expect(
        &tnef(),
        "winmail.dat",
        &["Objet transféré", "relevé détaillé.txt\npièce intérieure"],
    );
    expect(
        &msg(),
        "a.msg",
        &[
            "Offre révisée",
            "Bonjour Zoé",
            "devis.txt\nmontant arrêté",
            "Message joint très ancien",
        ],
    );
}

#[test]
fn zip_lists_names_and_reads_content() {
    let inner = zip_of(&[("rapport é.docx", &docx())]);
    let outer = zip_of(&[
        ("dossier/archive.zip", &inner),
        ("photo.png", b"\x89PNG\r\n\x1a\n\0\0"),
    ]);
    expect(
        &outer,
        "a.zip",
        &[
            "dossier/archive.zip",
            "rapport é.docx",
            "prévoyance",
            "photo.png",
        ],
    );
}

#[test]
fn lying_extensions() {
    expect(&pdf(), "facture.txt", &["Facture réglée"]);
    expect(&docx(), "image.png", &["prévoyance"]);
    expect(&doc(), "note.pdf", &["Rapport annuel"]);
    expect("simple texte à lire".as_bytes(), "faux.docx", &["à lire"]);
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    assert_eq!(run(png, "contrat.pdf"), Extraction::NoText);
    let lie = extract(png, "text/plain", Some("a.txt"), &Limits::default());
    assert_eq!(lie, Extraction::NoText);
}

#[test]
fn binary_unsupported_and_corrupt() {
    assert_eq!(run(&[0, 1, 2, 3, 0, 9], "a.bin"), Extraction::NoText);
    assert!(matches!(
        run(&[0, 1, 2, 3, 0, 9], "a.docx"),
        Extraction::Failed { .. }
    ));
    assert_eq!(
        run(b"\x1F\x8B\x08\0\0\0\0\0", "a.gz"),
        Extraction::Unsupported {
            detected: "gzip".into()
        }
    );
    assert!(matches!(
        run(&ole_of(&[("/autre", b"x")]), "a.vsd"),
        Extraction::Unsupported { .. }
    ));
}

#[test]
fn encrypted_office() {
    let office = ole_of(&[("/EncryptionInfo", b"x"), ("/EncryptedPackage", b"yyyy")]);
    assert_eq!(run(&office, "a.docx"), Extraction::Encrypted);
    assert_eq!(run(&office, "a.xlsx"), Extraction::Encrypted);
    let mut word = vec![0u8; 32];
    word[..2].copy_from_slice(&0xA5ECu16.to_le_bytes());
    word[0x0B] = 1;
    assert_eq!(
        run(&ole_of(&[("/WordDocument", &word)]), "a.doc"),
        Extraction::Encrypted
    );
    let odf = zip_of(&[
        ("mimetype", b"application/vnd.oasis.opendocument.text"),
        ("content.xml", b"xx"),
        (
            "META-INF/manifest.xml",
            b"<m><manifest:encryption-data/></m>",
        ),
    ]);
    assert_eq!(run(&odf, "a.odt"), Extraction::Encrypted);
}

#[test]
fn encrypted_zip_entries_are_reported() {
    let zip = mark_encrypted(zip_of(&[("secret é.txt", b"contenu")]));
    let Extraction::Text { text, skipped, .. } = run(&zip, "a.zip") else {
        panic!("les noms restent lisibles");
    };
    assert_eq!(text, "secret é.txt");
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].path, "secret é.txt");
    assert_eq!(skipped[0].reason, SkipReason::Encrypted);
}

#[test]
fn nested_failures_are_reported_with_their_path() {
    let inner = zip_of(&[("cassé.pdf", b"%PDF-1.7 rien")]);
    let outer = zip_of(&[("in.zip", &inner), ("ok.txt", b"bien")]);
    let Extraction::Text { text, skipped, .. } = run(&outer, "a.zip") else {
        panic!("texte attendu");
    };
    assert!(text.contains("bien"));
    assert_eq!(skipped[0].path, "in.zip/cassé.pdf");
}
