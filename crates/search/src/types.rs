use arcmail_core::{
    AccountId, Address, ArchiveId, FolderId, MessageId, MessageInfo, PartKind, Timestamp,
};

/// Une présence du message. Le triplet complet est nécessaire : les filtres de dossier et de compte
/// sont évalués à l'intérieur des archives autorisées.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Location {
    pub archive: ArchiveId,
    pub folder: FolderId,
    pub account: AccountId,
}

#[derive(Clone, Debug, Default)]
pub struct IndexAttachment {
    pub filename: Option<String>,
    pub content_type: String,
    /// Vide tant que l'extraction n'a pas eu lieu.
    pub text: String,
}

/// Document complet d'un message. Un `upsert` remplace entièrement le précédent.
#[derive(Clone, Debug)]
pub struct IndexDoc {
    pub message_id: MessageId,
    /// Date de référence du message (tri et filtre de période).
    pub date: Timestamp,
    pub size: u64,
    /// Toutes les présences. Aucune : le message est retiré de l'index.
    pub locations: Vec<Location>,
    pub subject: String,
    pub from: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub body: String,
    pub attachments: Vec<IndexAttachment>,
}

impl IndexDoc {
    /// Construit le document depuis les métadonnées lues par `arcmail-mime`. Le texte des pièces
    /// jointes reste vide, dans l'ordre des parties de type pièce jointe.
    pub fn from_info(
        message_id: MessageId,
        info: &MessageInfo,
        date: Timestamp,
        size: u64,
        locations: Vec<Location>,
    ) -> Self {
        Self {
            message_id,
            date,
            size,
            locations,
            subject: info.subject.clone(),
            from: info.from.clone(),
            to: info.to.clone(),
            cc: info.cc.clone(),
            bcc: info.bcc.clone(),
            body: info.body_text.clone(),
            attachments: info
                .parts
                .iter()
                .filter(|p| p.kind == PartKind::Attachment)
                .map(|p| IndexAttachment {
                    filename: p.filename.clone(),
                    content_type: p.content_type.clone(),
                    text: String::new(),
                })
                .collect(),
        }
    }
}

/// Famille d'une pièce jointe, déduite du type MIME puis de l'extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttachmentKind {
    Pdf,
    Document,
    Spreadsheet,
    Presentation,
    Image,
    Audio,
    Video,
    Archive,
    Email,
    Calendar,
    Other,
}

impl AttachmentKind {
    pub fn detect(content_type: &str, filename: Option<&str>) -> Self {
        let mime = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let ext = filename
            .and_then(|f| f.rsplit_once('.'))
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        // Le type MIME ment souvent (application/octet-stream) : l'extension sert de second avis.
        match (mime.as_str(), ext.as_str()) {
            ("application/pdf", _) | (_, "pdf") => Self::Pdf,
            (_, "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "pages") => Self::Document,
            (_, "xls" | "xlsx" | "xlsm" | "ods" | "csv" | "numbers") => Self::Spreadsheet,
            (_, "ppt" | "pptx" | "odp" | "key") => Self::Presentation,
            (_, "jpg" | "jpeg" | "png" | "gif" | "tif" | "tiff" | "bmp" | "webp" | "heic") => {
                Self::Image
            }
            (_, "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz") => Self::Archive,
            (_, "eml" | "msg" | "mbox") => Self::Email,
            (_, "ics" | "vcs") => Self::Calendar,
            (_, "mp3" | "wav" | "m4a" | "ogg" | "flac") => Self::Audio,
            (_, "mp4" | "mov" | "avi" | "mkv" | "webm") => Self::Video,
            ("message/rfc822", _) => Self::Email,
            ("text/calendar", _) => Self::Calendar,
            ("text/csv", _) => Self::Spreadsheet,
            (m, _) if m.starts_with("image/") => Self::Image,
            (m, _) if m.starts_with("audio/") => Self::Audio,
            (m, _) if m.starts_with("video/") => Self::Video,
            (m, _) if m.contains("spreadsheet") || m.contains("ms-excel") => Self::Spreadsheet,
            (m, _) if m.contains("presentation") || m.contains("ms-powerpoint") => {
                Self::Presentation
            }
            (m, _) if m.contains("wordprocessing") || m.contains("opendocument.text") => {
                Self::Document
            }
            ("application/msword" | "application/rtf" | "text/plain", _) => Self::Document,
            ("application/zip" | "application/gzip" | "application/x-7z-compressed", _) => {
                Self::Archive
            }
            _ => Self::Other,
        }
    }

    pub(crate) fn code(self) -> u64 {
        match self {
            Self::Pdf => 1,
            Self::Document => 2,
            Self::Spreadsheet => 3,
            Self::Presentation => 4,
            Self::Image => 5,
            Self::Audio => 6,
            Self::Video => 7,
            Self::Archive => 8,
            Self::Email => 9,
            Self::Calendar => 10,
            Self::Other => 11,
        }
    }
}
