#![allow(dead_code)]

pub mod server;
pub mod sink;

use arcmail_core::ArchiveId;
use arcmail_imap::{
    CancelToken, FolderFilter, ImapConfig, Secret, Security, SyncReport, sync_archive,
};
use std::time::Duration;

pub const ARCHIVE: ArchiveId = ArchiveId(1);

pub fn config(port: u16, password: &str) -> ImapConfig {
    let mut config = ImapConfig::new("127.0.0.1", "noe", Secret::new(password));
    config.port = port;
    config.security = Security::Plaintext;
    config.allowed_networks = vec!["127.0.0.0/8".parse().unwrap()];
    config.connections = 1;
    config.io_timeout = Duration::from_secs(5);
    config.retry_delay = Duration::from_millis(1);
    config.max_retry_delay = Duration::from_millis(5);
    config
}

pub async fn sync(config: &ImapConfig, sink: &sink::MemorySink) -> SyncReport {
    sync_archive(
        config,
        ARCHIVE,
        &FolderFilter::default(),
        sink,
        &CancelToken::new(),
        &|_| {},
    )
    .await
}
