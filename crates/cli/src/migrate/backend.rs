//! Le serveur visé : par l'API, ou le moteur en direct. Même lot, mêmes réponses.

use crate::{
    client::{Client, encode, query},
    error::{CliError, REFUSED, Result, UNREACHABLE},
    remote::Global,
    transfer::{self, Direct},
};
use arcmail_control::Access;
use arcmail_core::{ArchiveId, BlobHash, FolderId, MessageId};
use arcmail_engine::{
    AccountSettings, CancelFlag, Cursor, Engine, ImportOptions, ListScope, NewArchive,
    TenantHandle, TransferFormat,
};
use arcmail_transfer::{Bundle, MAILSTORE_MARKER, MANIFEST_NAME, manifest_of_folders};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Seek},
    path::PathBuf,
    thread,
    time::Duration,
};

/// Un message d'un lot : `alias/nom` dans le lot.
pub struct Staged {
    pub name: String,
    pub raw: Vec<u8>,
}

/// Un lot d'un seul dossier.
pub struct Batch<'a> {
    pub alias: &'a str,
    pub folder: &'a [String],
    pub messages: &'a [Staged],
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub stored: u64,
    pub present: u64,
    /// Chemin dans le lot et raison.
    pub failures: Vec<(String, String)>,
    pub cancelled: bool,
}

pub struct AccountRow {
    pub id: i64,
    pub name: String,
    pub address: String,
    pub server: bool,
}

pub struct ArchiveRow {
    pub id: i64,
    pub name: String,
    pub import_only: bool,
}

pub enum Backend {
    Remote {
        client: Client,
        /// `/tenants/{id}`.
        base: String,
        url: String,
    },
    Direct {
        engine: Box<Engine>,
        handle: TenantHandle,
        access: Access,
        runtime: tokio::runtime::Runtime,
        data: PathBuf,
        cancel: CancelFlag,
    },
}

/// Essais d'un lot quand le serveur est occupé ou injoignable un instant.
const ATTEMPTS: u32 = 5;

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn number(v: &Value) -> Result<i64> {
    v.as_i64()
        .ok_or_else(|| CliError::failure("réponse inattendue du serveur"))
}

fn array(v: &Value) -> Result<&Vec<Value>> {
    v.as_array()
        .ok_or_else(|| CliError::failure("réponse inattendue du serveur"))
}

impl Backend {
    pub fn open(global: &Global, direct: &Direct) -> Result<Self> {
        let Some(dir) = direct.data_dir() else {
            let (client, tenant) = global.tenant_client()?;
            let url = client.base().to_owned();
            let base = format!("/tenants/{}", encode(&tenant));
            return Ok(Self::Remote { client, base, url });
        };
        let (engine, handle, access) = transfer::open_direct(global, direct, dir)?;
        let runtime = tokio::runtime::Runtime::new()?;
        let cancel = CancelFlag::default();
        let mut interrupt = {
            let _context = runtime.enter();
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?
        };
        let stop = cancel.clone();
        // Tué net, le processus laisserait des mails en clair dans `tmp`.
        runtime.spawn(async move {
            if interrupt.recv().await.is_some() {
                stop.cancel();
            }
        });
        Ok(Self::Direct {
            engine: Box::new(engine),
            handle,
            access,
            runtime,
            data: dir.to_owned(),
            cancel,
        })
    }

    /// Désigne le serveur et le client : un suivi ne vaut que pour eux.
    pub fn target(&self) -> Result<String> {
        Ok(match self {
            Self::Remote { base, url, .. } => format!("{url}{base}"),
            Self::Direct { data, .. } => format!("direct:{}", fs::canonicalize(data)?.display()),
        })
    }

    /// Des années d'anciens mails repartiraient au passage suivant : l'option se coupe d'abord.
    pub fn refuse_expiry(&self) -> Result<()> {
        let years = match self {
            Self::Remote { client, base, .. } => {
                client.get(&format!("{base}/expiry"))?["years"].as_u64()
            }
            Self::Direct { handle, access, .. } => {
                handle.expiry_status(access)?.years.map(u64::from)
            }
        };
        let Some(years) = years else { return Ok(()) };
        let message = format!(
            "les mails de plus de {years} ans sont supprimés de l'archive : couper l'option le temps \
             de la migration (`expiry disable`)"
        );
        Err(CliError::new(REFUSED, "expiry_active", message))
    }

    pub fn accounts(&self) -> Result<Vec<AccountRow>> {
        match self {
            Self::Remote { client, base, .. } => array(&client.get(&format!("{base}/accounts"))?)?
                .iter()
                .map(|a| {
                    Ok(AccountRow {
                        id: number(&a["id"])?,
                        name: text(&a["name"]),
                        address: text(&a["address"]),
                        server: a["imap"].as_bool() == Some(true),
                    })
                })
                .collect(),
            Self::Direct { handle, access, .. } => Ok(handle
                .accounts(access)?
                .into_iter()
                .map(|a| AccountRow {
                    id: a.id.0,
                    name: a.settings.name,
                    address: a.settings.address,
                    server: a.settings.server.is_some(),
                })
                .collect()),
        }
    }

    pub fn create_account(&self, name: &str, address: &str) -> Result<i64> {
        match self {
            Self::Remote { client, base, .. } => {
                let body = json!({ "name": name, "address": address, "server": null });
                number(&client.post(&format!("{base}/accounts"), &body)?["id"])
            }
            Self::Direct { handle, access, .. } => {
                let settings = AccountSettings {
                    name: name.to_owned(),
                    address: address.to_owned(),
                    server: None,
                };
                Ok(handle.create_account(access, &settings, None)?.0)
            }
        }
    }

    pub fn archives(&self, account: i64) -> Result<Vec<ArchiveRow>> {
        match self {
            Self::Remote { client, base, .. } => {
                array(&client.get(&format!("{base}/archives?account={account}"))?)?
                    .iter()
                    .map(|a| {
                        Ok(ArchiveRow {
                            id: number(&a["id"])?,
                            name: text(&a["name"]),
                            import_only: a["import_only"].as_bool() == Some(true),
                        })
                    })
                    .collect()
            }
            Self::Direct { handle, access, .. } => Ok(handle
                .archives(access, Some(arcmail_core::AccountId(account)))?
                .into_iter()
                .map(|a| ArchiveRow {
                    id: a.id.0,
                    name: a.settings.name,
                    import_only: a.settings.import_only,
                })
                .collect()),
        }
    }

    pub fn create_archive(&self, account: i64, name: &str) -> Result<i64> {
        match self {
            Self::Remote { client, base, .. } => {
                let body = json!({ "name": name, "import_only": true });
                let path = format!("{base}/accounts/{account}/archives");
                number(&client.post(&path, &body)?["id"])
            }
            Self::Direct { handle, access, .. } => {
                let settings = NewArchive {
                    name: name.to_owned(),
                    import_only: true,
                    ..Default::default()
                };
                let account = arcmail_core::AccountId(account);
                Ok(handle.create_archive(access, account, &settings)?.0)
            }
        }
    }

    pub fn import(&self, archive: i64, batch: &Batch<'_>) -> Result<Outcome> {
        let manifest = manifest_of_folders([(batch.alias, batch.folder)]);
        match self {
            Self::Remote { client, base, .. } => {
                let lost = |e| CliError::failure(format!("préparation de l'envoi : {e}"));
                let mut bundle = Bundle::new(tempfile::tempfile()?);
                bundle.bytes(MANIFEST_NAME, &manifest).map_err(lost)?;
                bundle.bytes(MAILSTORE_MARKER, b"").map_err(lost)?;
                for message in batch.messages {
                    let name = format!("{}/{}", batch.alias, message.name);
                    bundle.bytes(&name, &message.raw).map_err(lost)?;
                }
                let mut file = bundle.finish().map_err(lost)?;
                let parameters = query(&[("format", Some("zip".into()))]);
                let path = format!("{base}/archives/{archive}/import{parameters}");
                let mut wait = Duration::from_secs(2);
                let mut attempt = 1;
                loop {
                    file.rewind()?;
                    match client.upload(&path, file.try_clone()?) {
                        Ok(report) => return Ok(outcome(&report)),
                        Err(e)
                            if attempt < ATTEMPTS
                                && (e.exit == UNREACHABLE || e.code == "busy") =>
                        {
                            eprintln!("{} : nouvel essai dans {} s", e.message, wait.as_secs());
                            thread::sleep(wait);
                            wait *= 2;
                            attempt += 1;
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            Self::Direct {
                handle,
                access,
                runtime,
                data,
                cancel,
                ..
            } => {
                let work = transfer::scratch(data)?;
                let root = work.path();
                fs::write(root.join(MANIFEST_NAME), &manifest)?;
                fs::write(root.join(MAILSTORE_MARKER), b"")?;
                fs::create_dir(root.join(batch.alias))?;
                for message in batch.messages {
                    fs::write(root.join(batch.alias).join(&message.name), &message.raw)?;
                }
                let report = runtime.block_on(handle.import(
                    access,
                    ArchiveId(archive),
                    root,
                    TransferFormat::Eml,
                    &ImportOptions::default(),
                    cancel,
                    &|_| {},
                ))?;
                Ok(Outcome {
                    stored: report.stored + report.deduplicated,
                    present: report.already_present,
                    failures: report
                        .failures
                        .into_iter()
                        .map(|p| (p.path, p.reason))
                        .collect(),
                    cancelled: report.cancelled,
                })
            }
        }
    }

    pub fn folders(&self, archive: i64) -> Result<Vec<(i64, Vec<String>)>> {
        match self {
            Self::Remote { client, base, .. } => {
                array(&client.get(&format!("{base}/archives/{archive}/folders"))?)?
                    .iter()
                    .map(|f| {
                        Ok((
                            number(&f["id"])?,
                            array(&f["path"])?.iter().map(text).collect(),
                        ))
                    })
                    .collect()
            }
            Self::Direct { handle, access, .. } => Ok(handle
                .folders(access, ArchiveId(archive))?
                .into_iter()
                .map(|f| (f.id.0, f.info.path.0))
                .collect()),
        }
    }

    /// Un identifiant de message par présence dans le dossier.
    pub fn messages(&self, archive: i64, folder: i64) -> Result<Vec<i64>> {
        let mut ids = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            match self {
                Self::Remote { client, base, .. } => {
                    let parameters = query(&[
                        ("folder", Some(folder.to_string())),
                        ("limit", Some("1000".into())),
                        ("cursor", cursor.take()),
                    ]);
                    let path = format!("{base}/archives/{archive}/messages{parameters}");
                    let page = client.get(&path)?;
                    for item in array(&page["items"])? {
                        ids.push(number(&item["id"])?);
                    }
                    cursor = page["next"].as_str().map(str::to_owned);
                }
                Self::Direct { handle, access, .. } => {
                    let scope = ListScope::Folder(ArchiveId(archive), FolderId(folder));
                    let after = cursor
                        .take()
                        .map(|c| c.parse::<Cursor>())
                        .transpose()
                        .map_err(|_| CliError::failure("curseur illisible"))?;
                    let page = handle.list(access, &scope, after, 1000)?;
                    ids.extend(page.items.iter().map(|m| m.message.0));
                    cursor = page.next.map(|c| c.to_string());
                }
            }
            if cursor.is_none() {
                return Ok(ids);
            }
        }
    }

    /// Empreinte d'un message archivé. `quick` : celle notée à l'archivage, sans rien relire.
    pub fn hash(&self, message: i64, quick: bool) -> Result<String> {
        match self {
            Self::Remote { client, base, .. } => {
                let path = format!("{base}/messages/{message}");
                if quick {
                    return Ok(text(&client.get(&path)?["raw_hash"]));
                }
                let mut reader = client.download(&format!("{path}/raw"), None)?.reader;
                let mut raw = Vec::new();
                reader.read_to_end(&mut raw)?;
                Ok(BlobHash::of(&raw).to_string())
            }
            Self::Direct { handle, access, .. } => {
                let id = MessageId(message);
                Ok(if quick {
                    handle.message(access, id)?.raw_hash.to_string()
                } else {
                    BlobHash::of(&handle.raw_message(access, id)?).to_string()
                })
            }
        }
    }

    /// Indexation et extraction de ce qui vient d'être archivé, en direct seulement : un serveur
    /// s'en charge de lui-même.
    pub fn settle(&self) -> Result<()> {
        if let Self::Direct { handle, access, .. } = self {
            eprintln!("indexation en cours");
            handle.run_pending(access)?;
        }
        Ok(())
    }

    pub fn close(self) {
        if let Self::Direct {
            engine, runtime, ..
        } = self
        {
            runtime.block_on(engine.shutdown());
        }
    }
}

fn outcome(report: &Value) -> Outcome {
    let count = |name: &str| report[name].as_u64().unwrap_or(0);
    Outcome {
        stored: count("stored") + count("deduplicated"),
        present: count("already_present"),
        failures: report["failures"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| (text(&f["path"]), text(&f["reason"])))
            .collect(),
        cancelled: report["cancelled"].as_bool() == Some(true),
    }
}
