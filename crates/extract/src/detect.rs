//! Format d'après le contenu, puis l'extension. Le type déclaré ne sert qu'à départager du texte.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Pdf,
    Zip,
    Ole,
    /// Excel 2 à 4, sans conteneur.
    Biff,
    Rtf,
    Tnef,
    Eml,
    Html,
    Calendar,
    Text,
    /// Rien à lire (image, son, exécutable…).
    Binary,
    Unsupported(&'static str),
    /// L'extension promet un document, le contenu n'en est pas un.
    Corrupt,
}

pub(crate) fn extension(filename: Option<&str>) -> String {
    filename
        .and_then(|f| f.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

pub(crate) fn detect(content: &[u8], content_type: &str, filename: Option<&str>) -> Format {
    let ext = extension(filename);
    let starts = |magic: &[u8]| content.starts_with(magic);

    if starts(b"PK\x03\x04") || starts(b"PK\x05\x06") {
        return Format::Zip;
    }
    if starts(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1") {
        return Format::Ole;
    }
    if crate::biff::MAGICS.iter().any(|m| starts(m)) {
        return Format::Biff;
    }
    if starts(b"{\\rtf") {
        return Format::Rtf;
    }
    if starts(&[0x78, 0x9F, 0x3E, 0x22]) {
        return Format::Tnef;
    }
    if starts(b"%PDF-") {
        return Format::Pdf;
    }
    let archive: [(&[u8], &str); 5] = [
        (b"\x1F\x8B", "gzip"),
        (b"7z\xBC\xAF\x27\x1C", "7z"),
        (b"Rar!\x1A\x07", "rar"),
        (b"BZh", "bzip2"),
        (b"\xFD7zXZ\x00", "xz"),
    ];
    if let Some((_, name)) = archive.iter().find(|(m, _)| starts(m)) {
        // « BZh » peut ouvrir un texte : exiger aussi du binaire.
        if !is_text(content) {
            return Format::Unsupported(name);
        }
    }
    let media: [&[u8]; 9] = [
        b"\x89PNG",
        b"\xFF\xD8\xFF",
        b"GIF8",
        b"II*\x00",
        b"MM\x00*",
        b"OggS",
        b"\x7FELF",
        b"RIFF",
        b"\x1A\x45\xDF\xA3",
    ];
    if media.iter().any(|m| starts(m)) && !is_text(content) {
        return Format::Binary;
    }
    // Des octets parasites précèdent parfois l'en-tête d'un PDF.
    let head = content.get(..1024).unwrap_or(content);
    if head.windows(5).any(|w| w == b"%PDF-") && (ext == "pdf" || !is_text(content)) {
        return Format::Pdf;
    }
    if is_text(content) {
        return text_kind(content, content_type, &ext);
    }
    const DOCUMENTS: [&str; 19] = [
        "pdf", "doc", "docx", "xls", "xlsx", "xlsb", "ppt", "pptx", "odt", "ods", "odp", "rtf",
        "zip", "msg", "txt", "csv", "xml", "json", "eml",
    ];
    if DOCUMENTS.contains(&ext.as_str()) {
        Format::Corrupt
    } else {
        Format::Binary
    }
}

/// BOM, ou presque aucun octet de contrôle. Quelques NUL égarés ne font pas d'un texte un binaire.
fn is_text(content: &[u8]) -> bool {
    if encoding_rs::Encoding::for_bom(content).is_some() {
        return true;
    }
    let sample = content.get(..8192).unwrap_or(content);
    let controls = sample
        .iter()
        .filter(|&&b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C | 0x1B))
        .count();
    controls * 50 <= sample.len()
}

fn text_kind(content: &[u8], content_type: &str, ext: &str) -> Format {
    let body = content.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(content);
    let head: String = String::from_utf8_lossy(body.get(..2048).unwrap_or(body))
        .trim_start()
        .to_ascii_lowercase();
    let declared = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    if head.starts_with("begin:vcalendar") || head.starts_with("begin:vcard") {
        return Format::Calendar;
    }
    if head.starts_with("<!doctype html") || head.starts_with("<html") || head.starts_with("<body")
    {
        return Format::Html;
    }
    let headers = mail_headers(&head);
    if headers >= 2 || (headers == 1 && (ext == "eml" || declared == "message/rfc822")) {
        return Format::Eml;
    }
    match ext {
        "html" | "htm" | "xhtml" => Format::Html,
        "ics" | "vcf" => Format::Calendar,
        "txt" | "csv" | "xml" | "json" | "log" | "md" => Format::Text,
        _ if declared == "text/html" && head.starts_with('<') => Format::Html,
        _ => Format::Text,
    }
}

/// Nombre d'en-têtes de message reconnus dans le premier bloc.
fn mail_headers(head: &str) -> usize {
    const NAMES: [&str; 9] = [
        "from:",
        "received:",
        "mime-version:",
        "message-id:",
        "return-path:",
        "delivered-to:",
        "date:",
        "subject:",
        "to:",
    ];
    let first_line_is_header = head
        .lines()
        .next()
        .and_then(|l| l.split_once(':'))
        .is_some_and(|(name, _)| !name.is_empty() && !name.contains(' '));
    if !first_line_is_header {
        return 0;
    }
    head.lines()
        .take_while(|l| !l.trim().is_empty())
        .filter(|l| NAMES.iter().any(|n| l.starts_with(n)))
        .count()
}
