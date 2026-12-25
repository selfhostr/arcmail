use crate::{
    Error, MetaDb, Result, clean, from_json,
    ingest::forget_checkpoints,
    outbox::{NewEvent, push_events},
    to_json,
};
use arcmail_core::{AccountId, ArchiveId, Checkpoint, FolderId, FolderPath, Timestamp};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    Tls,
    StartTls,
    None,
}

impl TlsMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Tls => "tls",
            Self::StartTls => "starttls",
            Self::None => "none",
        }
    }
    fn parse(s: &str) -> Result<Self> {
        match s {
            "tls" => Ok(Self::Tls),
            "starttls" => Ok(Self::StartTls),
            "none" => Ok(Self::None),
            _ => Err(Error::Corrupt("mode TLS inconnu")),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct NewAccount {
    pub name: String,
    pub address: String,
    pub host: String,
    pub port: u16,
    pub tls: TlsMode,
    pub username: String,
    /// Déjà chiffré par l'appelant.
    pub secret: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    pub id: AccountId,
    pub settings: NewAccount,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

// Le secret, même chiffré, ne doit pas finir dans un journal.
impl fmt::Debug for NewAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewAccount")
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account")
            .field("id", &self.id)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveState {
    Active,
    Paused,
    /// Supprimée pour l'utilisateur, purge en cours.
    Deleting,
    /// Purge terminée : seule la trace reste.
    Purged,
}

impl ArchiveState {
    fn parse(s: &str) -> Result<Self> {
        match s {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "deleting" => Ok(Self::Deleting),
            "purged" => Ok(Self::Purged),
            _ => Err(Error::Corrupt("état d'archive inconnu")),
        }
    }
    pub fn is_visible(self) -> bool {
        matches!(self, Self::Active | Self::Paused)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewArchive {
    pub name: String,
    pub include_folders: Vec<String>,
    pub exclude_folders: Vec<String>,
    /// Alimentée par des imports seulement : jamais synchronisée avec la boîte du compte. Se
    /// choisit à la création.
    #[serde(default)]
    pub import_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archive {
    pub id: ArchiveId,
    pub account: AccountId,
    pub settings: NewArchive,
    pub state: ArchiveState,
    pub created_at: Timestamp,
    pub deleted_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderInfo {
    pub path: FolderPath,
    /// Nom brut donné par le serveur.
    pub server_name: String,
    pub delimiter: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub id: FolderId,
    pub archive: ArchiveId,
    pub info: FolderInfo,
    pub checkpoint: Option<Checkpoint>,
    pub gone_at: Option<Timestamp>,
}

pub(crate) fn archive_state(conn: &Connection, id: ArchiveId) -> Result<ArchiveState> {
    let s: Option<String> = conn
        .prepare_cached("SELECT state FROM archives WHERE id = ?1")?
        .query_row([id.0], |r| r.get(0))
        .optional()?;
    ArchiveState::parse(&s.ok_or(Error::NotFound("archive"))?)
}

/// Erreur si le compte n'existe pas ou est supprimé.
pub(crate) fn require_account(conn: &Connection, id: AccountId) -> Result<()> {
    let exists: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM accounts WHERE id = ?1 AND deleted_at IS NULL)",
        )?
        .query_row([id.0], |r| r.get(0))?;
    if exists {
        Ok(())
    } else {
        Err(Error::NotFound("compte"))
    }
}

/// Efface la ligne et le secret d'un compte supprimé dont toutes les archives sont purgées.
pub(crate) fn erase_account_if_done(conn: &Connection, id: AccountId) -> Result<bool> {
    let due: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM accounts c WHERE c.id = ?1 AND c.deleted_at IS NOT NULL \
         AND NOT EXISTS (SELECT 1 FROM archives a WHERE a.account_id = c.id \
                         AND a.state <> 'purged') \
         AND NOT EXISTS (SELECT 1 FROM legal_holds h WHERE h.released_at IS NULL \
                         AND (h.account_id = c.id \
                              OR (h.archive_id IS NULL AND h.account_id IS NULL))))",
        [id.0],
        |r| r.get(0),
    )?;
    if due {
        // Les octets libérés sont mis à zéro, pour que le secret ne reste pas dans le fichier.
        conn.execute_batch("PRAGMA secure_delete = ON")?;
        let deleted = conn.execute("DELETE FROM accounts WHERE id = ?1", [id.0]);
        conn.execute_batch("PRAGMA secure_delete = OFF")?;
        deleted?;
    }
    Ok(due)
}

/// Erreur `ArchiveGone` si l'archive est supprimée.
pub(crate) fn require_visible(conn: &Connection, id: ArchiveId) -> Result<()> {
    if archive_state(conn, id)?.is_visible() {
        Ok(())
    } else {
        Err(Error::ArchiveGone)
    }
}

pub(crate) fn path_key(path: &FolderPath) -> Result<String> {
    let parts: Vec<_> = path.0.iter().map(|p| clean(p)).collect();
    to_json(&parts)
}

fn unique(e: rusqlite::Error, what: &'static str) -> Error {
    let duplicate = e
        .sqlite_error()
        .is_some_and(|f| f.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE);
    if duplicate {
        Error::Conflict(what)
    } else {
        e.into()
    }
}

const ACCOUNT_COLS: &str =
    "id, name, address, host, port, tls, username, secret, created_at, updated_at";
const ARCHIVE_COLS: &str = "id, account_id, name, include_folders, exclude_folders, state, created_at, deleted_at, \
     import_only";

fn account_row(r: &Row<'_>) -> Result<Account> {
    Ok(Account {
        id: AccountId(r.get(0)?),
        settings: NewAccount {
            name: r.get(1)?,
            address: r.get(2)?,
            host: r.get(3)?,
            port: r.get(4)?,
            tls: TlsMode::parse(&r.get::<_, String>(5)?)?,
            username: r.get(6)?,
            secret: r.get(7)?,
        },
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

fn archive_row(r: &Row<'_>) -> Result<Archive> {
    Ok(Archive {
        id: ArchiveId(r.get(0)?),
        account: AccountId(r.get(1)?),
        settings: NewArchive {
            name: r.get(2)?,
            include_folders: from_json(&r.get::<_, String>(3)?)?,
            exclude_folders: from_json(&r.get::<_, String>(4)?)?,
            import_only: r.get(8)?,
        },
        state: ArchiveState::parse(&r.get::<_, String>(5)?)?,
        created_at: r.get(6)?,
        deleted_at: r.get(7)?,
    })
}

pub(crate) fn visible_archives(conn: &Connection, account: AccountId) -> Result<Vec<Archive>> {
    let sql = format!(
        "SELECT {ARCHIVE_COLS} FROM archives WHERE account_id = ?1 \
         AND state IN ('active', 'paused') ORDER BY id"
    );
    collect(conn, &sql, [account.0], archive_row)
}

/// Applique `f` à chaque ligne.
pub(crate) fn collect<T>(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    f: impl Fn(&Row<'_>) -> Result<T>,
) -> Result<Vec<T>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(f(row)?);
    }
    Ok(out)
}

/// Identifiant du dossier, créé au besoin avec un nom serveur déduit du chemin.
pub(crate) fn ensure_folder(
    conn: &Connection,
    archive: ArchiveId,
    path: &FolderPath,
) -> Result<FolderId> {
    let key = path_key(path)?;
    conn.prepare_cached(
        "INSERT INTO folders (archive_id, path, server_name) VALUES (?1, ?2, ?3) \
         ON CONFLICT (archive_id, path) DO NOTHING",
    )?
    .execute(params![archive.0, key, clean(&path.0.join("/"))])?;
    let id = conn
        .prepare_cached("SELECT id FROM folders WHERE archive_id = ?1 AND path = ?2")?
        .query_row(params![archive.0, key], |r| r.get(0))?;
    Ok(FolderId(id))
}

impl MetaDb {
    pub fn create_account(
        &self,
        a: &NewAccount,
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<AccountId> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO accounts (name, address, host, port, tls, username, secret, \
                 created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                params![
                    clean(&a.name),
                    clean(&a.address),
                    clean(&a.host),
                    a.port,
                    a.tls.as_str(),
                    clean(&a.username),
                    a.secret,
                    now
                ],
            )
            .map_err(|e| unique(e, "nom de compte"))?;
            let id = tx.last_insert_rowid();
            push_events(tx, Some(id), events)?;
            Ok(AccountId(id))
        })
    }

    pub fn update_account(
        &self,
        id: AccountId,
        a: &NewAccount,
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<()> {
        self.write(|tx| {
            let mailbox = "SELECT host, port, username FROM accounts WHERE id = ?1";
            let before: Option<(String, u32, String)> = tx
                .query_row(mailbox, [id.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let n = tx
                .execute(
                    "UPDATE accounts SET name = ?2, address = ?3, host = ?4, port = ?5, \
                     tls = ?6, username = ?7, secret = ?8, updated_at = ?9 \
                     WHERE id = ?1 AND deleted_at IS NULL",
                    params![
                        id.0,
                        clean(&a.name),
                        clean(&a.address),
                        clean(&a.host),
                        a.port,
                        a.tls.as_str(),
                        clean(&a.username),
                        a.secret,
                        now
                    ],
                )
                .map_err(|e| unique(e, "nom de compte"))?;
            if n == 0 {
                return Err(Error::NotFound("compte"));
            }
            // Une autre boîte peut porter les mêmes numéros : là où on s'était arrêté ne vaut plus rien.
            let same = |(host, port, user): &(String, u32, String)| {
                *host == *clean(&a.host)
                    && *port == u32::from(a.port)
                    && *user == *clean(&a.username)
            };
            if before.is_some_and(|b| !same(&b)) {
                forget_checkpoints(tx, "a.account_id = ?1", id.0)?;
            }
            push_events(tx, Some(id.0), events)?;
            Ok(())
        })
    }

    pub fn account(&self, id: AccountId) -> Result<Account> {
        self.read(|c| {
            let sql =
                format!("SELECT {ACCOUNT_COLS} FROM accounts WHERE id = ?1 AND deleted_at IS NULL");
            collect(c, &sql, [id.0], account_row)?
                .pop()
                .ok_or(Error::NotFound("compte"))
        })
    }

    pub fn accounts(&self) -> Result<Vec<Account>> {
        self.read(|c| {
            let sql = format!(
                "SELECT {ACCOUNT_COLS} FROM accounts WHERE deleted_at IS NULL ORDER BY name"
            );
            collect(c, &sql, [], account_row)
        })
    }

    pub fn create_archive(
        &self,
        account: AccountId,
        a: &NewArchive,
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<ArchiveId> {
        self.write(|tx| {
            require_account(tx, account)?;
            tx.execute(
                "INSERT INTO archives (account_id, name, include_folders, exclude_folders, \
                 state, created_at, import_only) VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?6)",
                params![
                    account.0,
                    clean(&a.name),
                    to_json(&a.include_folders)?,
                    to_json(&a.exclude_folders)?,
                    now,
                    a.import_only
                ],
            )
            .map_err(|e| unique(e, "nom d'archive"))?;
            let id = tx.last_insert_rowid();
            push_events(tx, Some(id), events)?;
            Ok(ArchiveId(id))
        })
    }

    pub fn update_archive(&self, id: ArchiveId, a: &NewArchive, events: &[NewEvent]) -> Result<()> {
        self.write(|tx| {
            require_visible(tx, id)?;
            tx.execute(
                "UPDATE archives SET name = ?2, include_folders = ?3, exclude_folders = ?4 \
                 WHERE id = ?1",
                params![
                    id.0,
                    clean(&a.name),
                    to_json(&a.include_folders)?,
                    to_json(&a.exclude_folders)?
                ],
            )
            .map_err(|e| unique(e, "nom d'archive"))?;
            push_events(tx, Some(id.0), events)?;
            Ok(())
        })
    }

    pub fn set_archive_paused(
        &self,
        id: ArchiveId,
        paused: bool,
        events: &[NewEvent],
    ) -> Result<()> {
        self.write(|tx| {
            require_visible(tx, id)?;
            let state = if paused { "paused" } else { "active" };
            tx.execute(
                "UPDATE archives SET state = ?2 WHERE id = ?1",
                params![id.0, state],
            )?;
            push_events(tx, Some(id.0), events)?;
            Ok(())
        })
    }

    pub fn archive(&self, id: ArchiveId) -> Result<Archive> {
        self.read(|c| {
            let sql = format!("SELECT {ARCHIVE_COLS} FROM archives WHERE id = ?1");
            collect(c, &sql, [id.0], archive_row)?
                .pop()
                .ok_or(Error::NotFound("archive"))
        })
    }

    /// Archives visibles, de tout le client ou d'un compte.
    pub fn archives(&self, account: Option<AccountId>) -> Result<Vec<Archive>> {
        self.read(|c| {
            let sql = format!(
                "SELECT {ARCHIVE_COLS} FROM archives WHERE state IN ('active', 'paused') \
                 AND (?1 IS NULL OR account_id = ?1) ORDER BY account_id, name"
            );
            collect(c, &sql, [account.map(|a| a.0)], archive_row)
        })
    }

    /// Archives dont la purge n'est pas terminée.
    pub fn deleting_archives(&self) -> Result<Vec<Archive>> {
        self.read(|c| {
            let sql = format!(
                "SELECT {ARCHIVE_COLS} FROM archives WHERE state = 'deleting' \
                 ORDER BY deleted_at, id"
            );
            collect(c, &sql, [], archive_row)
        })
    }

    /// Enregistre un dossier vu sur le serveur ; s'il avait disparu, il redevient présent.
    pub fn upsert_folder(&self, archive: ArchiveId, info: &FolderInfo) -> Result<FolderId> {
        self.write(|tx| {
            require_visible(tx, archive)?;
            let id = ensure_folder(tx, archive, &info.path)?;
            tx.execute(
                "UPDATE folders SET server_name = ?2, delimiter = ?3, gone_at = NULL \
                 WHERE id = ?1",
                params![
                    id.0,
                    clean(&info.server_name),
                    info.delimiter.as_deref().map(clean)
                ],
            )?;
            Ok(id)
        })
    }

    /// Marque disparus les dossiers absents de la liste complète du serveur. Rien n'est effacé.
    pub fn mark_folders_gone(
        &self,
        archive: ArchiveId,
        present: &[FolderPath],
        now: Timestamp,
    ) -> Result<u64> {
        let keys = present
            .iter()
            .map(path_key)
            .collect::<Result<std::collections::HashSet<_>>>()?;
        self.write(|tx| {
            require_visible(tx, archive)?;
            let known = collect(
                tx,
                "SELECT id, path FROM folders WHERE archive_id = ?1 AND gone_at IS NULL",
                [archive.0],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )?;
            let mut n = 0;
            for (id, path) in known {
                if !keys.contains(&path) {
                    tx.prepare_cached("UPDATE folders SET gone_at = ?2 WHERE id = ?1")?
                        .execute(params![id, now])?;
                    n += 1;
                }
            }
            Ok(n)
        })
    }

    pub fn folders(&self, archive: ArchiveId) -> Result<Vec<Folder>> {
        self.read(|c| {
            require_visible(c, archive)?;
            collect(
                c,
                "SELECT id, path, server_name, delimiter, uid_validity, last_uid, gone_at \
                 FROM folders WHERE archive_id = ?1 ORDER BY path",
                [archive.0],
                |r| {
                    let validity: Option<u32> = r.get(4)?;
                    let last: Option<u32> = r.get(5)?;
                    Ok(Folder {
                        id: FolderId(r.get(0)?),
                        archive,
                        info: FolderInfo {
                            path: FolderPath(from_json(&r.get::<_, String>(1)?)?),
                            server_name: r.get(2)?,
                            delimiter: r.get(3)?,
                        },
                        // Oublié, il se relit depuis le début ; sans numérotation, le dossier vient
                        // d'un import.
                        checkpoint: validity.map(|uid_validity| Checkpoint {
                            uid_validity,
                            last_uid: last.unwrap_or(0),
                        }),
                        gone_at: r.get(6)?,
                    })
                },
            )
        })
    }
}
