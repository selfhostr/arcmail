//! Construction des fichiers de test. Chaque fichier porte des accents.
#![allow(dead_code, clippy::unwrap_used)]

use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;

pub fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// Lève le drapeau « chiffré » des entrées, sans avoir à chiffrer.
pub fn mark_encrypted(mut zip: Vec<u8>) -> Vec<u8> {
    for i in 0..zip.len().saturating_sub(10) {
        if zip[i..].starts_with(b"PK\x03\x04") {
            zip[i + 6] |= 1;
        } else if zip[i..].starts_with(b"PK\x01\x02") {
            zip[i + 8] |= 1;
        }
    }
    zip
}

pub fn ole_of(streams: &[(&str, &[u8])]) -> Vec<u8> {
    let mut ole = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for (path, data) in streams {
        if let Some((parent, _)) = path.rsplit_once('/')
            && !parent.is_empty()
        {
            ole.create_storage_all(parent).unwrap();
        }
        ole.create_stream(path).unwrap().write_all(data).unwrap();
    }
    ole.flush().unwrap();
    ole.into_inner().into_inner()
}

pub fn docx() -> Vec<u8> {
    zip_of(&[
        ("word/footer1.xml", b"<w:ftr><w:p><w:r><w:t>Pied de page g\xc3\xa9n\xc3\xa9ral</w:t></w:r></w:p></w:ftr>"),
        (
            "word/document.xml",
            "<w:document><w:body><w:p><w:r><w:t>Contrat de pr</w:t></w:r><w:r><w:t>évoyance</w:t></w:r></w:p>\
             <w:tbl><w:tr><w:tc><w:p><w:r><w:t>cellule</w:t></w:r></w:p></w:tc>\
             <w:tc><w:p><w:r><w:t>voisine</w:t></w:r></w:p></w:tc></w:tr></w:tbl>\
             <w:p><w:r><w:t>A &amp; B &#233;t&#xE9;</w:t></w:r></w:p></w:body></w:document>"
                .as_bytes(),
        ),
        ("word/header1.xml", "<w:hdr><w:p><w:r><w:t>En-tête société</w:t></w:r></w:p></w:hdr>".as_bytes()),
        ("word/comments.xml", "<w:comments><w:comment><w:p><w:r><w:t>à vérifier</w:t></w:r></w:p></w:comment></w:comments>".as_bytes()),
        ("word/footnotes.xml", "<w:footnotes><w:footnote><w:p><w:r><w:t>note léguée</w:t></w:r></w:p></w:footnote></w:footnotes>".as_bytes()),
    ])
}

pub fn pptx() -> Vec<u8> {
    zip_of(&[
        ("ppt/presentation.xml", b"<p:presentation/>"),
        ("ppt/slides/slide10.xml", "<p:sld><a:p><a:r><a:t>dixième</a:t></a:r></a:p></p:sld>".as_bytes()),
        ("ppt/slides/slide2.xml", "<p:sld><a:p><a:r><a:t>deuxième</a:t></a:r></a:p></p:sld>".as_bytes()),
        ("ppt/notesSlides/notesSlide1.xml", "<p:notes><a:p><a:r><a:t>note de l'orateur préparée</a:t></a:r></a:p></p:notes>".as_bytes()),
        ("ppt/comments/comment1.xml", "<p:cmLst><p:cm><p:text><a:p><a:r><a:t>remarque côté</a:t></a:r></a:p></p:text></p:cm></p:cmLst>".as_bytes()),
    ])
}

pub fn xlsx() -> Vec<u8> {
    zip_of(&[
        ("xl/workbook.xml", "<workbook><sheets><sheet name=\"Dépenses\" sheetId=\"1\"/></sheets></workbook>".as_bytes()),
        ("xl/sharedStrings.xml", "<sst><si><t>Libellé</t></si><si><r><t>élec</t></r><r><t>tricité</t></r></si></sst>".as_bytes()),
        (
            "xl/worksheets/sheet1.xml",
            "<worksheet><sheetData><row><c t=\"s\"><v>0</v></c><c t=\"inlineStr\"><is><t>Août</t></is></c></row>\
             <row><c t=\"s\"><v>1</v></c><c><f>SUM(A1)</f><v>1250.5</v></c></row></sheetData>\
             <headerFooter><oddHeader>Confidentiel à Zürich</oddHeader></headerFooter></worksheet>"
                .as_bytes(),
        ),
        ("xl/comments1.xml", "<comments><comment><text><r><t>payé</t></r></text></comment></comments>".as_bytes()),
    ])
}

fn odf(kind: &str, body: &str) -> Vec<u8> {
    let content = format!(
        "<office:document-content><office:body>{body}</office:body></office:document-content>"
    );
    zip_of(&[
        ("mimetype", format!("application/vnd.oasis.opendocument.{kind}").as_bytes()),
        ("content.xml", content.as_bytes()),
        ("styles.xml", "<office:document-styles><style:header><text:p>en-tête répété</text:p></style:header></office:document-styles>".as_bytes()),
    ])
}

pub fn odt() -> Vec<u8> {
    odf(
        "text",
        "<text:h>Procès-verbal</text:h><text:p>Séance<text:s/>du <text:span>comité</text:span></text:p>",
    )
}

pub fn ods() -> Vec<u8> {
    odf(
        "spreadsheet",
        "<table:table table:name=\"Année\"><table:table-row><table:table-cell><text:p>reçu</text:p></table:table-cell>\
         <table:table-cell table:number-columns-repeated=\"100000000\"><text:p>payé</text:p></table:table-cell></table:table-row></table:table>",
    )
}

pub fn odp() -> Vec<u8> {
    odf(
        "presentation",
        "<draw:page><text:p>Diapo présentée</text:p><presentation:notes><text:p>notes cachées</text:p></presentation:notes></draw:page>",
    )
}

/// Une page par texte. `form_cycle` ajoute un formulaire qui s'appelle lui-même.
pub fn pdf_document(pages: &[&str], form_cycle: bool) -> pdf_extract::Document {
    use pdf_extract::content::{Content, Operation};
    use pdf_extract::{Document, Object, Stream, StringFormat, dictionary};

    let mut doc = Document::with_version("1.5");
    let tree = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let form = doc.new_object_id();
    let mut resources = dictionary! { "Font" => dictionary! { "F1" => font } };
    if form_cycle {
        resources.set("XObject", dictionary! { "Fm" => form });
        let inner = dictionary! { "XObject" => dictionary! { "Fm" => form } };
        doc.objects.insert(
            form,
            Object::Stream(Stream::new(
                dictionary! { "Type" => "XObject", "Subtype" => "Form", "Resources" => inner },
                b"/Fm Do".to_vec(),
            )),
        );
    }
    let mut kids = Vec::new();
    for text in pages {
        let bytes: Vec<u8> = text.chars().map(|c| u8::try_from(c).unwrap()).collect();
        let mut operations = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new("Td", vec![50.into(), 700.into()]),
            Operation::new("Tj", vec![Object::String(bytes, StringFormat::Literal)]),
            Operation::new("ET", vec![]),
        ];
        if form_cycle {
            operations.push(Operation::new("Do", vec!["Fm".into()]));
        }
        let content = Content { operations }.encode().unwrap();
        let content = doc.add_object(Stream::new(dictionary! {}, content));
        let page = doc
            .add_object(dictionary! { "Type" => "Page", "Parent" => tree, "Contents" => content });
        kids.push(page.into());
    }
    let count = i64::try_from(kids.len()).unwrap();
    doc.objects.insert(
        tree,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => kids, "Count" => count, "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    doc.trailer.set("Root", catalog);
    let id = Object::String(b"arcmail-test-id!".to_vec(), StringFormat::Literal);
    doc.trailer.set("ID", vec![id.clone(), id]);
    doc
}

pub fn save(mut doc: pdf_extract::Document) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

pub fn pdf() -> Vec<u8> {
    save(pdf_document(&["Facture réglée à Genève"], false))
}

pub fn encrypted_pdf(user_password: &str) -> Vec<u8> {
    use pdf_extract::{EncryptionState, EncryptionVersion, Permissions};
    let mut doc = pdf_document(&["Secret protégé"], false);
    let state = EncryptionState::try_from(EncryptionVersion::V2 {
        document: &doc,
        owner_password: "propriétaire",
        user_password,
        key_length: 128,
        permissions: Permissions::all(),
    })
    .unwrap();
    doc.encrypt(&state).unwrap();
    save(doc)
}

pub fn rtf() -> Vec<u8> {
    br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0 Arial;}}{\*\generator Cach\'e9;}{\header En-t\'eate\par}
\uc1 R\'e9sum\u233?\~de l'\u8364?t\'e9\par{\b gr}as\cell suite\par{\footnote pied \'e0 part}}"
        .to_vec()
}

pub fn eml() -> Vec<u8> {
    let inner = "From: =?utf-8?q?Ren=C3=A9?= <rene@exemple.ch>\r\nSubject: =?utf-8?q?R=C3=A9union?=\r\n\
        MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
        --b\r\nContent-Type: text/html; charset=iso-8859-1\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n\
        <p>Voil=E0 le <b>proj</b>et</p>\r\n\
        --b\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Disposition: attachment; filename=\"annexe.txt\"\r\n\r\n\
        détail annexé\r\n\
        --b\r\nContent-Type: message/rfc822\r\n\r\nSubject: =?utf-8?q?ench=C3=A2ss=C3=A9?=\r\nFrom: a@b.ch\r\n\r\ncorps imbriqué\r\n\
        --b--\r\n";
    inner.as_bytes().to_vec()
}

fn tnef_attribute(out: &mut Vec<u8>, level: u8, id: u32, data: &[u8]) {
    out.push(level);
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&[0, 0]);
}

pub fn tnef() -> Vec<u8> {
    let mut out = vec![0x78, 0x9F, 0x3E, 0x22, 1, 0];
    tnef_attribute(&mut out, 1, 0x0001_8004, b"Objet transf\xe9r\xe9\0");
    tnef_attribute(&mut out, 2, 0x0006_9002, &[0; 14]);
    tnef_attribute(&mut out, 2, 0x0001_8010, b"COURT~1.TXT\0");
    tnef_attribute(&mut out, 2, 0x0006_800F, "pièce intérieure".as_bytes());
    // Une propriété MAPI : PR_ATTACH_LONG_FILENAME en UTF-16.
    let name: Vec<u8> = "relevé détaillé.txt\0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut props = vec![1, 0, 0, 0, 0x1F, 0, 0x07, 0x37, 1, 0, 0, 0];
    props.extend_from_slice(&u32::try_from(name.len()).unwrap().to_le_bytes());
    props.extend_from_slice(&name);
    props.resize(props.len().next_multiple_of(4), 0);
    tnef_attribute(&mut out, 2, 0x0006_9005, &props);
    out
}

fn wide(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

pub fn msg() -> Vec<u8> {
    let subject = wide("Offre révisée");
    let body = wide("Bonjour Zoé");
    let name = wide("devis.txt");
    let inner = wide("Message joint très ancien");
    ole_of(&[
        ("/__properties_version1.0", &[0; 32]),
        ("/__substg1.0_0037001F", &subject),
        ("/__substg1.0_1000001F", &body),
        ("/__attach_version1.0_#00000000/__substg1.0_3707001F", &name),
        (
            "/__attach_version1.0_#00000000/__substg1.0_37010102",
            "montant arrêté".as_bytes(),
        ),
        (
            "/__attach_version1.0_#00000001/__substg1.0_3701000D/__substg1.0_0037001F",
            &inner,
        ),
    ])
}

/// Aucun outil libre n'écrit le XLSB : les enregistrements sont composés ici, d'après [MS-XLSB].
pub fn xlsb() -> Vec<u8> {
    fn record(out: &mut Vec<u8>, kind: u16, data: &[u8]) {
        if kind < 0x80 {
            out.push(u8::try_from(kind).unwrap());
        } else {
            out.push(u8::try_from(kind & 0x7F).unwrap() | 0x80);
            out.push(u8::try_from(kind >> 7).unwrap());
        }
        out.push(u8::try_from(data.len()).unwrap());
        assert!(data.len() < 128);
        out.extend_from_slice(data);
    }
    fn string(s: &str) -> Vec<u8> {
        let mut out = u32::try_from(s.encode_utf16().count())
            .unwrap()
            .to_le_bytes()
            .to_vec();
        out.extend(wide(s));
        out
    }
    let mut bundle = vec![0; 4];
    bundle.extend(1u32.to_le_bytes());
    bundle.extend(string("rId1"));
    bundle.extend(string("Trésorerie"));
    let mut book = Vec::new();
    record(&mut book, 0x009C, &bundle);
    record(&mut book, 0x0090, &[]);
    record(&mut book, 0x0084, &[]);

    let mut cell = vec![0; 8];
    cell.extend(string("solde créditeur"));
    let mut sheet = Vec::new();
    record(&mut sheet, 0x0094, &[0; 16]);
    record(&mut sheet, 0x0091, &[]);
    record(&mut sheet, 0x0000, &[0; 17]);
    record(&mut sheet, 0x0006, &cell);
    record(&mut sheet, 0x0092, &[]);

    zip_of(&[
        ("xl/_rels/workbook.bin.rels", b"<Relationships><Relationship Id=\"rId1\" Target=\"worksheets/sheet1.bin\"/></Relationships>"),
        ("xl/workbook.bin", &book),
        ("xl/worksheets/sheet1.bin", &sheet),
    ])
}

pub fn doc() -> Vec<u8> {
    include_bytes!("../fixtures/note.doc").to_vec()
}

pub fn xls() -> Vec<u8> {
    include_bytes!("../fixtures/tableau.xls").to_vec()
}

pub fn ppt() -> Vec<u8> {
    ole_of(&[
        (
            "/PowerPoint Document",
            include_bytes!("../fixtures/diapo.PowerPointDocument.bin"),
        ),
        (
            "/Current User",
            include_bytes!("../fixtures/diapo.CurrentUser.bin"),
        ),
    ])
}

/// Un échantillon de chaque format, avec son nom.
pub fn samples() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("a.pdf", pdf()),
        ("a.docx", docx()),
        ("a.xlsx", xlsx()),
        ("a.pptx", pptx()),
        ("a.doc", doc()),
        ("a.xls", xls()),
        ("a.ppt", ppt()),
        ("a.xlsb", xlsb()),
        ("a.odt", odt()),
        ("a.ods", ods()),
        ("a.odp", odp()),
        ("a.rtf", rtf()),
        (
            "a.html",
            b"<html><p>\xc3\xa9t\xc3\xa9 &eacute;</p></html>".to_vec(),
        ),
        (
            "a.ics",
            b"BEGIN:VCALENDAR\r\nSUMMARY:R\xc3\xa9union\r\nEND:VCALENDAR\r\n".to_vec(),
        ),
        ("a.eml", eml()),
        ("winmail.dat", tnef()),
        ("a.msg", msg()),
        ("a.zip", zip_of(&[("é.txt", b"\xc3\xa9t\xc3\xa9")])),
    ]
}
