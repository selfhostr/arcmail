use crate::text::TOKENIZER_NAME;
use arcmail_core::{AccountId, ArchiveId, FolderId};
use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, Schema, TextFieldIndexing, TextOptions,
};

#[derive(Clone, Copy)]
pub(crate) struct Fields {
    pub id: Field,
    pub date: Field,
    pub size: Field,
    pub archive: Field,
    pub folder: Field,
    pub account: Field,
    /// Couples (archive, dossier) et (archive, compte) : un filtre ne doit jamais s'appuyer sur la
    /// présence d'une archive interdite.
    pub archive_folder: Field,
    pub archive_account: Field,
    pub has_attachment: Field,
    pub attachment_kind: Field,
    pub subject: Field,
    pub body: Field,
    pub attachment_name: Field,
    pub attachment_text: Field,
    pub from: Field,
    pub recipients: Field,
    /// Adresses entières, pour un filtre exact.
    pub from_address: Field,
    pub recipient_address: Field,
}

pub(crate) fn build() -> (Schema, Fields) {
    let mut b = Schema::builder();
    let text = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(TOKENIZER_NAME)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let fields = Fields {
        id: b.add_i64_field("id", INDEXED | FAST),
        date: b.add_i64_field("date", INDEXED | FAST),
        size: b.add_u64_field("size", INDEXED | FAST),
        archive: b.add_i64_field("archive", INDEXED | FAST),
        folder: b.add_i64_field("folder", FAST),
        account: b.add_i64_field("account", FAST),
        archive_folder: b.add_bytes_field("archive_folder", INDEXED),
        archive_account: b.add_bytes_field("archive_account", INDEXED),
        has_attachment: b.add_u64_field("has_attachment", INDEXED | FAST),
        attachment_kind: b.add_u64_field("attachment_kind", INDEXED | FAST),
        subject: b.add_text_field("subject", text.clone()),
        body: b.add_text_field("body", text.clone()),
        attachment_name: b.add_text_field("attachment_name", text.clone()),
        attachment_text: b.add_text_field("attachment_text", text.clone()),
        from: b.add_text_field("from", text.clone()),
        recipients: b.add_text_field("recipients", text),
        from_address: b.add_bytes_field("from_address", INDEXED),
        recipient_address: b.add_bytes_field("recipient_address", INDEXED),
    };
    (b.build(), fields)
}

fn pair(archive: ArchiveId, other: i64) -> [u8; 16] {
    let mut out = [0; 16];
    out[..8].copy_from_slice(&archive.0.to_be_bytes());
    out[8..].copy_from_slice(&other.to_be_bytes());
    out
}

pub(crate) fn folder_key(archive: ArchiveId, folder: FolderId) -> [u8; 16] {
    pair(archive, folder.0)
}

pub(crate) fn account_key(archive: ArchiveId, account: AccountId) -> [u8; 16] {
    pair(archive, account.0)
}
