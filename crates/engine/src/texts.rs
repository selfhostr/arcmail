//! Texte extrait des pièces jointes, et file de ce qui reste à extraire.
//!
//! L'index ne garde aucun texte et chaque réindexation demande le document complet : sans cette
//! réserve, ajouter une présence relancerait l'extraction de toutes les pièces du message.
//! `texts.sqlite` est reconstructible. Les textes y sont compressés et chiffrés avec une sous-clé
//! du client ; la suppression du client les rend illisibles comme les packs.

use crate::{
    EngineError, Result,
    alerts::{AlertKind, lock},
    error::Context,
    index::searchable,
    packs::ReadError,
    tenant::{Chore, Tenant},
};
use arcmail_core::{BlobHash, MessageId, PartInfo};
use arcmail_extract::Extraction as Extracted;
use arcmail_meta::{Extraction, ExtractionState, MessageDetail, schema_difference};
use arcmail_search::{AttachmentKind, MAX_ATTACHMENTS};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use rand::{TryRng, rngs::SysRng};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

/// À augmenter quand l'extraction change au point de refaire l'existant.
const EXTRACTOR_VERSION: u32 = 1;
const SCHEMA: i64 = 1;
const TABLES: &str = "
    CREATE TABLE texts (id INTEGER PRIMARY KEY, hash BLOB NOT NULL UNIQUE, body BLOB NOT NULL);
    CREATE TABLE todo (id INTEGER PRIMARY KEY, hash BLOB NOT NULL UNIQUE,
      message INTEGER NOT NULL, ordinal INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE flags (name TEXT PRIMARY KEY);";
/// Une pièce qui tue le processus est abandonnée au troisième essai.
const MAX_ATTEMPTS: u32 = 3;
/// Pièces neuves par pas. Leurs textes et leur sortie de file tiennent chacun en une écriture
/// synchronisée, au lieu d'une par pièce.
const STEP_JOBS: usize = 32;
/// Passé ce temps, un pas ne commence plus de pièce : l'arrêt du moteur n'attend pas tout le lot.
const STEP_TIME: Duration = Duration::from_secs(5);
const NONCE_LEN: usize = 24;
/// Plus grand texte accepté à la relecture : bien au-delà de la limite d'extraction.
const MAX_TEXT: usize = 64 << 20;
const KEY_CONTEXT: &str = "arcmail.engine v1 2026-12-21 textes extraits";

/// Pourquoi une image, un son ou une vidéo n'a pas de texte. Relu par [`Tenant::wants_extraction`].
const MEDIA: &str = "image, son ou vidéo";

/// Pourquoi une pièce est restée sans texte quand son message en a trop. Relu comme [`MEDIA`].
const OVERTIME: &str = "temps d'extraction de ce message dépassé";
/// Petites pièces d'un message gardées en mémoire pour ne pas le relire à chacune.
const MAX_SMALL: usize = 64 << 20;
/// Entre deux pas, on ne garde que ce qui pèse peu.
const MAX_KEPT: usize = 8 << 20;

fn is_media(content_type: &str, name: Option<&str>) -> bool {
    use AttachmentKind::{Audio, Image, Video};
    matches!(
        AttachmentKind::detect(content_type, name),
        Image | Audio | Video
    )
}

/// Travail à faire quand la file concernée est vide. Durable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flag {
    /// Des textes ne sont peut-être plus cités par aucun message.
    CollectTexts,
    /// L'index contient encore les mots de messages supprimés.
    CompactIndex,
    /// Tous les messages existants ont été remis en file depuis la création de ce fichier.
    Ready,
}

impl Flag {
    fn name(self) -> &'static str {
        match self {
            Self::CollectTexts => "collect_texts",
            Self::CompactIndex => "compact_index",
            Self::Ready => "ready",
        }
    }
}

/// Une pièce à extraire, retrouvée par un message qui la contient.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Todo {
    pub message: MessageId,
    pub ordinal: u32,
    pub hash: BlobHash,
}

pub(crate) struct TextStore {
    db: Mutex<Connection>,
    cipher: XChaCha20Poly1305,
    fresh: bool,
    stepping: Mutex<()>,
    /// Essais comptés pour des pièces qui n'y sont pour rien, pas encore rendus : le disque qui
    /// les a fait échouer peut aussi refuser de les rendre tout de suite.
    owed: Mutex<Vec<BlobHash>>,
    /// Temps déjà passé sur les pièces de chaque message en attente. Perdu à l'arrêt : une pièce qui
    /// tue le processus a son propre compte.
    spent: Mutex<HashMap<MessageId, Duration>>,
    /// Le dernier message ouvert.
    opened: Mutex<Option<Arc<Opened>>>,
}

/// Un message lu une fois pour toutes ses pièces.
pub(crate) struct Opened {
    detail: MessageDetail,
    /// Les pièces qui n'ont pas leur propre contenu dans un pack, par rang : il fallait sinon
    /// reconstruire et redécouper le message entier pour chacune.
    small: HashMap<u32, (BlobHash, Vec<u8>)>,
}

impl Opened {
    #[cfg(test)]
    pub(crate) fn pieces(&self) -> usize {
        self.small.len()
    }

    fn bytes(&self) -> usize {
        let parts = &self.detail.info.parts;
        let small: usize = self.small.values().map(|(_, data)| data.len()).sum();
        small + parts.len() * size_of::<PartInfo>()
    }
}

/// `None` : le fichier n'a pas la structure attendue, il est à refaire.
fn connect(path: &Path) -> rusqlite::Result<Option<Connection>> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    // FULL : la file d'extraction est acquittée côté base dès qu'elle est écrite ici.
    conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;")?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let empty: bool = conn.query_row("SELECT COUNT(*) = 0 FROM sqlite_master", [], |r| r.get(0))?;
    if version == 0 && empty {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(TABLES)?;
        tx.pragma_update(None, "user_version", SCHEMA)?;
        tx.commit()?;
        return Ok(Some(conn));
    }
    // Le numéro ne suffit pas : la structure a pu changer sans lui.
    let same = version == SCHEMA && schema_difference(&conn, TABLES)?.is_none();
    Ok(same.then_some(conn))
}

fn remove(path: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match fs::remove_file(&name) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).ctx("effacement des textes extraits");
            }
            _ => {}
        }
    }
    Ok(())
}

impl TextStore {
    /// Ouvre ou crée. Un fichier abîmé ou d'une autre structure est remplacé : ce n'est qu'un
    /// cache, voir [`TextStore::is_fresh`].
    pub fn open(path: &Path, tenant_key: &[u8; 32]) -> Result<Self> {
        let found = match connect(path) {
            Err(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
                ) =>
            {
                tracing::warn!(error = %e, "textes extraits illisibles, fichier refait");
                None
            }
            Ok(None) => {
                tracing::warn!(
                    path = %path.display(),
                    "textes extraits d'une autre structure, fichier refait"
                );
                None
            }
            other => other?,
        };
        let conn = match found {
            Some(conn) => conn,
            None => {
                remove(path)?;
                connect(path)?.ok_or_else(|| {
                    EngineError::Internal("textes extraits impossibles à refaire".into())
                })?
            }
        };
        let key = Zeroizing::new(blake3::derive_key(KEY_CONTEXT, tenant_key));
        let cipher = XChaCha20Poly1305::new_from_slice(&key[..])
            .map_err(|_| EngineError::Internal("clé des textes".into()))?;
        let mut store = Self {
            db: Mutex::new(conn),
            cipher,
            fresh: false,
            stepping: Mutex::default(),
            owed: Mutex::default(),
            spent: Mutex::default(),
            opened: Mutex::default(),
        };
        store.fresh = !store.has_flag(Flag::Ready)?;
        Ok(store)
    }

    /// Vrai tant que [`TextStore::mark_ready`] n'a pas confirmé la remise en file de l'existant.
    pub fn is_fresh(&self) -> bool {
        self.fresh
    }

    pub fn mark_ready(&self) -> Result<()> {
        self.set_flags(&[Flag::Ready])
    }

    pub fn has_flag(&self, flag: Flag) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM flags WHERE name = ?1)";
        Ok(lock(&self.db).query_row(sql, [flag.name()], |r| r.get(0))?)
    }

    pub fn set_flags(&self, flags: &[Flag]) -> Result<()> {
        let db = lock(&self.db);
        for flag in flags {
            db.execute(
                "INSERT OR IGNORE INTO flags (name) VALUES (?1)",
                [flag.name()],
            )?;
        }
        Ok(())
    }

    pub fn clear_flag(&self, flag: Flag) -> Result<()> {
        lock(&self.db).execute("DELETE FROM flags WHERE name = ?1", [flag.name()])?;
        Ok(())
    }

    /// Texte compressé et chiffré, tel qu'il sera rangé.
    fn seal(&self, hash: &BlobHash, text: &str) -> Result<Vec<u8>> {
        let packed =
            zstd::bulk::compress(text.as_bytes(), 3).ctx("compression d'un texte extrait")?;
        let mut nonce = [0u8; NONCE_LEN];
        SysRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| EngineError::Internal("aléa du système indisponible".into()))?;
        let payload = Payload {
            msg: &packed,
            aad: hash.as_bytes(),
        };
        let sealed = self
            .cipher
            .encrypt(&XNonce::from(nonce), payload)
            .map_err(|_| EngineError::Internal("chiffrement d'un texte extrait".into()))?;
        Ok([&nonce[..], &sealed].concat())
    }

    /// Range des textes scellés, en une transaction. Durable au retour.
    fn put_all<'a>(&self, texts: impl Iterator<Item = (&'a BlobHash, &'a [u8])>) -> Result<()> {
        let db = lock(&self.db);
        let tx = db.unchecked_transaction()?;
        for (hash, body) in texts {
            tx.prepare_cached(
                "INSERT INTO texts (hash, body) VALUES (?1, ?2) \
                 ON CONFLICT (hash) DO UPDATE SET body = excluded.body",
            )?
            .execute(params![hash.0, body])?;
        }
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn put(&self, hash: &BlobHash, text: &str) -> Result<()> {
        let body = self.seal(hash, text)?;
        self.put_all([(hash, &body[..])].into_iter())
    }

    /// Texte d'une pièce. Illisible, il compte comme absent : il sera extrait à nouveau.
    pub fn get(&self, hash: &BlobHash) -> Result<Option<String>> {
        let sql = "SELECT body FROM texts WHERE hash = ?1";
        let body: Option<Vec<u8>> = lock(&self.db)
            .query_row(sql, [hash.0], |r| r.get(0))
            .optional()?;
        Ok(body.and_then(|b| self.decode(hash, &b)))
    }

    /// Ce texte est-il gardé ? Sans le lire.
    pub fn has(&self, hash: &BlobHash) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM texts WHERE hash = ?1)";
        Ok(lock(&self.db).query_row(sql, [hash.0], |r| r.get(0))?)
    }

    fn decode(&self, hash: &BlobHash, body: &[u8]) -> Option<String> {
        let (nonce, sealed) = body.split_at_checked(NONCE_LEN)?;
        let payload = Payload {
            msg: sealed,
            aad: hash.as_bytes(),
        };
        let nonce = XNonce::try_from(nonce).ok()?;
        let packed = self.cipher.decrypt(&nonce, payload).ok()?;
        let len = zstd::bulk::Decompressor::upper_bound(&packed)?;
        let text = zstd::bulk::decompress(&packed, len.min(MAX_TEXT)).ok()?;
        String::from_utf8(text).ok()
    }

    /// Met des pièces en file. Durable au retour.
    pub fn add_todos(&self, todos: &[Todo]) -> Result<()> {
        if todos.is_empty() {
            return Ok(());
        }
        let db = lock(&self.db);
        let tx = db.unchecked_transaction()?;
        for t in todos {
            // Le message le plus récent est le moins susceptible d'être purgé avant l'extraction.
            tx.prepare_cached(
                "INSERT INTO todo (hash, message, ordinal) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (hash) DO UPDATE SET \
                 attempts = CASE WHEN message = excluded.message THEN attempts ELSE 0 END, \
                 message = excluded.message, ordinal = excluded.ordinal",
            )?
            .execute(params![t.hash.0, t.message.0, t.ordinal])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Prochaines pièces, avec leur nombre d'essais. L'essai est compté avant de commencer : une
    /// pièce qui fait mourir le processus ne le tuera pas indéfiniment. Une pièce déjà essayée
    /// repart seule, pour ne pas entraîner ses voisines dans ses échecs.
    fn begin(&self, limit: usize) -> Result<Vec<(Todo, u32)>> {
        let db = lock(&self.db);
        let tx = db.unchecked_transaction()?;
        let mut owed = lock(&self.owed);
        for hash in owed.iter() {
            tx.prepare_cached(
                "UPDATE todo SET attempts = attempts - 1 WHERE hash = ?1 AND attempts > 0",
            )?
            .execute([hash.0])?;
        }
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let ids = self.choose(&tx, limit)?;
        let jobs = {
            let mut stmt = tx.prepare(&format!(
                "UPDATE todo SET attempts = attempts + 1 WHERE id IN ({}) \
                 RETURNING hash, message, ordinal, attempts",
                list(ids)
            ))?;
            let rows = stmt.query_map([], |r| {
                let todo = Todo {
                    hash: BlobHash(r.get(0)?),
                    message: MessageId(r.get(1)?),
                    ordinal: r.get(2)?,
                };
                Ok((todo, r.get(3)?))
            })?;
            let mut jobs = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            // Les pièces d'un message à la suite : il n'est ouvert qu'une fois.
            jobs.sort_unstable_by_key(|(t, _)| (t.message.0, t.ordinal));
            jobs
        };
        tx.commit()?;
        owed.clear();
        Ok(jobs)
    }

    /// Chacun son tour : un message qui a déjà pris un pas entier attend que les autres soient passés.
    /// Les pièces neuves d'abord, puis une par une celles qu'un arrêt a interrompues.
    fn choose(&self, db: &Connection, limit: i64) -> Result<Vec<i64>> {
        let ids = |sql: &str| -> Result<Vec<i64>> {
            let mut stmt = db.prepare(sql)?;
            let rows = stmt.query_map([limit], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        let mut spent = lock(&self.spent);
        let mut slow: Vec<(Duration, i64)> = spent
            .iter()
            .filter(|(_, time)| **time >= STEP_TIME)
            .map(|(id, time)| (*time, id.0))
            .collect();
        let others = list(slow.iter().map(|(_, id)| *id));
        let found = ids(&format!(
            "SELECT id FROM todo WHERE attempts = 0 AND message NOT IN ({others}) \
             ORDER BY id LIMIT ?1"
        ))?;
        if !found.is_empty() {
            return Ok(found);
        }
        slow.sort_unstable();
        for (_, message) in slow {
            let found = ids(&format!(
                "SELECT id FROM todo WHERE attempts = 0 AND message = {message} \
                 ORDER BY id LIMIT ?1"
            ))?;
            if !found.is_empty() {
                return Ok(found);
            }
            spent.remove(&MessageId(message));
        }
        ids("SELECT id FROM todo WHERE ?1 > 0 ORDER BY attempts, id LIMIT 1")
    }

    fn spend(&self, message: MessageId, time: Duration) {
        *lock(&self.spent).entry(message).or_default() += time;
    }

    fn spent(&self, message: MessageId) -> Duration {
        lock(&self.spent).get(&message).copied().unwrap_or_default()
    }

    /// Après un pas. `idle` : il n'y a plus rien à extraire.
    fn rest(&self, idle: bool) {
        if idle {
            lock(&self.spent).clear();
        }
        let mut opened = lock(&self.opened);
        if idle || opened.as_ref().is_some_and(|o| o.bytes() > MAX_KEPT) {
            *opened = None;
        }
    }

    /// Ces essais ne comptent pas : ils seront rendus avant les prochains.
    fn owe<'a>(&self, todos: impl IntoIterator<Item = &'a Todo>) {
        lock(&self.owed).extend(todos.into_iter().map(|t| t.hash));
    }

    /// Rend à la file des pièces prises mais pas commencées : cet essai ne compte pas.
    fn release(&self, todos: &[(Todo, u32)]) -> Result<()> {
        self.each(
            "UPDATE todo SET attempts = attempts - 1 WHERE hash = ?1",
            todos.iter().map(|(t, _)| &t.hash),
        )
    }

    fn finish<'a>(&self, hashes: impl IntoIterator<Item = &'a BlobHash>) -> Result<()> {
        self.each("DELETE FROM todo WHERE hash = ?1", hashes)
    }

    /// Une même instruction par pièce, en une transaction.
    fn each<'a>(&self, sql: &str, hashes: impl IntoIterator<Item = &'a BlobHash>) -> Result<()> {
        let db = lock(&self.db);
        let tx = db.unchecked_transaction()?;
        for hash in hashes {
            tx.prepare_cached(sql)?.execute([hash.0])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Comme [`TextStore::finish`], sauf si la pièce attend déjà avec un autre message.
    fn finish_for(&self, todo: &Todo) -> Result<()> {
        lock(&self.db).execute(
            "DELETE FROM todo WHERE hash = ?1 AND message = ?2",
            params![todo.hash.0, todo.message.0],
        )?;
        Ok(())
    }

    /// Rend le cache de pages, sauf si la base sert.
    pub fn release_memory(&self) {
        if let Ok(db) = self.db.try_lock() {
            // Sans effet sur les données : un refus n'a pas de conséquence.
            let _ = db.execute_batch("PRAGMA shrink_memory");
        }
    }

    pub fn backlog(&self) -> Result<u64> {
        Ok(
            lock(&self.db).query_row("SELECT COUNT(*) FROM todo", [], |r| {
                r.get::<_, u32>(0).map(u64::from)
            })?,
        )
    }

    fn after(&self, id: i64, limit: i64) -> Result<Vec<(i64, BlobHash)>> {
        let db = lock(&self.db);
        let mut stmt =
            db.prepare_cached("SELECT id, hash FROM texts WHERE id > ?1 ORDER BY id LIMIT ?2")?;
        let rows = stmt.query_map([id, limit], |r| Ok((r.get(0)?, BlobHash(r.get(1)?))))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn forget(&self, hash: &BlobHash) -> Result<()> {
        lock(&self.db).execute("DELETE FROM texts WHERE hash = ?1", [hash.0])?;
        Ok(())
    }
}

/// Des identifiants, pour une requête `IN`.
fn list(ids: impl IntoIterator<Item = i64>) -> String {
    let ids: Vec<_> = ids.into_iter().map(|id| id.to_string()).collect();
    ids.join(", ")
}

/// Ce qu'une pièce a donné, pas encore écrit.
enum Outcome {
    /// Le message a été purgé : la pièce passe à un autre.
    HandOver,
    Record {
        state: ExtractionState,
        reason: Option<String>,
        /// Texte scellé, à ranger avant d'inscrire l'état.
        body: Option<Vec<u8>>,
    },
}

enum Part {
    /// Nom, type annoncé, contenu.
    Content(Option<String>, String, Vec<u8>),
    /// Le message a été purgé depuis la mise en file.
    Gone,
    Unreadable(&'static str),
}

impl Tenant {
    /// Le texte de cette pièce, qui n'est pas en réserve, est-il à extraire ?
    ///
    /// Le résultat est rangé par empreinte, mais les mêmes octets arrivent sous plusieurs étiquettes : un
    /// PDF envoyé comme « image » ne doit pas priver de texte celui qui arrive ensuite sous son vrai nom.
    /// De même, une pièce abandonnée avec un message trop long est reprise dans le prochain (`fresh`).
    pub(crate) fn wants_extraction(&self, part: &PartInfo, fresh: bool) -> Result<bool> {
        let kept = self.meta.extraction(part.hash)?;
        let not_its_fault = |e: &Extraction| match e.reason.as_deref() {
            Some(MEDIA) => e.state == ExtractionState::Skipped,
            Some(OVERTIME) => fresh && e.state == ExtractionState::Failed,
            _ => false,
        };
        Ok(match kept.filter(|e| !not_its_fault(e)) {
            // Jamais demandé pour une image : elle prendrait la place du document dans la file.
            None => !is_media(&part.content_type, part.filename.as_deref()),
            // `Done` sans texte : la réserve a été perdue.
            Some(e) => e.extractor_version < EXTRACTOR_VERSION || e.state == ExtractionState::Done,
        })
    }

    /// Extrait un lot de pièces. Rend vrai s'il peut en rester.
    pub(crate) fn extract_step(&self) -> Result<bool> {
        let _one = lock(&self.texts.stepping);
        self.faults().hit("extract.before")?;
        let parallel = self.shared.config.extract_parallelism.max(1);
        let jobs = self.texts.begin(STEP_JOBS.max(parallel))?;
        if jobs.is_empty() {
            self.texts.rest(true);
            if self.texts.has_flag(Flag::CollectTexts)? {
                self.collect_texts()?;
            }
            self.alerts.clear(AlertKind::ExtractionUnavailable);
            return Ok(false);
        }
        let outcomes = self.extract_all(&jobs, parallel);
        self.texts.rest(false);
        let (done, left) = jobs.split_at(outcomes.len());
        // Une erreur de la machine (disque plein, base occupée) ne condamne aucune pièce : seule
        // celle qui échoue d'elle-même, ou qui tue le processus, voit son essai compté.
        if let Err(e) = self.texts.release(left) {
            self.texts.owe(jobs.iter().map(|(t, _)| t));
            return Err(e);
        }
        let mut ready = Vec::with_capacity(done.len());
        let mut failed = None;
        for ((todo, _), outcome) in done.iter().zip(outcomes) {
            match outcome {
                Ok(outcome) => ready.push((todo, outcome)),
                Err(e) => failed = Some(e),
            }
        }
        let todos: Vec<&Todo> = ready.iter().map(|(t, _)| *t).collect();
        if let Err(e) = self.store_outcomes(ready) {
            // Un arrêt ne rend rien : le processus n'est plus là pour le faire.
            if !matches!(e, EngineError::Crashed) {
                self.texts.owe(todos);
            }
            return Err(e);
        }
        self.wake(Chore::Index);
        match failed {
            Some(e) => Err(e),
            None => Ok(true),
        }
    }

    fn store_outcomes(&self, ready: Vec<(&Todo, Outcome)>) -> Result<()> {
        self.faults().hit("extract.extracted")?;
        // Les textes d'abord : un état `Done` en base promet que le texte est rangé.
        self.texts
            .put_all(ready.iter().filter_map(|(todo, o)| match o {
                Outcome::Record { body: Some(b), .. } => Some((&todo.hash, &b[..])),
                _ => None,
            }))?;
        self.faults().hit("extract.stored")?;
        // Tous les états en une transaction : une par pièce tenait les trois quarts du temps.
        let records: Vec<Extraction> = ready
            .iter()
            .map(|(todo, outcome)| {
                let (state, reason) = match outcome {
                    Outcome::Record { state, reason, .. } => (*state, reason.clone()),
                    // Le message choisi a été purgé, mais la pièce vit peut-être dans un autre.
                    // `Done` sans texte fait réindexer tous ceux qui la contiennent, ce qui la
                    // remet en file avec un message vivant.
                    Outcome::HandOver => (ExtractionState::Done, None),
                };
                Extraction {
                    hash: todo.hash,
                    state,
                    reason,
                    extractor_version: EXTRACTOR_VERSION,
                    at: self.now(),
                }
            })
            .collect();
        let cited = self.meta.set_extractions(&records)?;
        let mut finished = Vec::with_capacity(ready.len());
        for ((todo, outcome), cited) in ready.into_iter().zip(cited) {
            if matches!(outcome, Outcome::HandOver) {
                self.texts.finish_for(todo)?;
                continue;
            }
            if !cited {
                // Purgé pendant l'extraction : son texte part aussi.
                self.texts.forget(&todo.hash)?;
            }
            self.faults().hit("extract.recorded")?;
            finished.push(&todo.hash);
        }
        self.texts.finish(finished)
    }

    /// Extrait en parallèle un début du lot : tout, sauf si le temps du pas est passé.
    fn extract_all(&self, jobs: &[(Todo, u32)], parallel: usize) -> Vec<Result<Outcome>> {
        // Un seul client à la fois : le nombre de sous-processus reste borné pour toute la machine.
        let _machine = lock(&self.shared.extracting);
        let started = Instant::now();
        let next = AtomicUsize::new(0);
        let work = || {
            let mut mine = Vec::new();
            // Vérifié avant de prendre un rang : ceux qui sont pris forment un début sans trou.
            while mine.is_empty() || started.elapsed() < STEP_TIME {
                let at = next.fetch_add(1, Ordering::SeqCst);
                let Some((todo, attempts)) = jobs.get(at) else {
                    break;
                };
                let began = Instant::now();
                mine.push((at, self.extract_one(todo, *attempts)));
                self.texts.spend(todo.message, began.elapsed());
            }
            mine
        };
        let mut all: Vec<_> = std::thread::scope(|scope| {
            let running: Vec<_> = (0..parallel.min(jobs.len()))
                .map(|_| scope.spawn(work))
                .collect();
            running
                .into_iter()
                .flat_map(|r| {
                    r.join().unwrap_or_else(|_| {
                        let e = EngineError::Internal("extraction interrompue".into());
                        vec![(0, Err(e))]
                    })
                })
                .collect()
        });
        all.sort_by_key(|(at, _)| *at);
        all.into_iter().map(|(_, outcome)| outcome).collect()
    }

    fn extract_one(&self, todo: &Todo, attempts: u32) -> Result<Outcome> {
        use ExtractionState::{Done, Failed, Skipped};
        let mut body = None;
        let (state, reason) = if attempts > MAX_ATTEMPTS && self.texts.get(&todo.hash)?.is_some() {
            // Les arrêts sont tombés après le rangement du texte : il reste à le faire indexer.
            (Done, None)
        } else if attempts > MAX_ATTEMPTS {
            (
                Failed,
                Some("abandon après trois essais interrompus".into()),
            )
        } else if self.texts.spent(todo.message) >= self.shared.config.message_extract_time {
            (Failed, Some(OVERTIME.into()))
        } else {
            match self.part_content(todo)? {
                Part::Gone => return Ok(Outcome::HandOver),
                Part::Unreadable(reason) => (Failed, Some(reason.into())),
                Part::Content(name, content_type, content) => {
                    match is_media(&content_type, name.as_deref()) {
                        true => (Skipped, Some(MEDIA.into())),
                        false => {
                            let worker = &self.shared.extractor;
                            match worker.extract(&content, &content_type, name.as_deref()) {
                                Extracted::Text {
                                    text,
                                    truncated,
                                    skipped,
                                } => {
                                    body = Some(self.texts.seal(&todo.hash, &text)?);
                                    let partial = truncated || !skipped.is_empty();
                                    let reason = format!(
                                        "lu en partie : {} élément(s) ignoré(s)",
                                        skipped.len()
                                    );
                                    (Done, partial.then_some(reason))
                                }
                                Extracted::NoText => (Skipped, Some("aucun texte".into())),
                                Extracted::Encrypted => (Skipped, Some("chiffré".into())),
                                Extracted::Unsupported { detected } => (
                                    Skipped,
                                    Some(format!("format non pris en charge : {detected}")),
                                ),
                                Extracted::Failed { reason } => (Failed, Some(reason)),
                            }
                        }
                    }
                }
            }
        };
        Ok(Outcome::Record {
            state,
            reason,
            body,
        })
    }

    fn part_content(&self, todo: &Todo) -> Result<Part> {
        let Some(opened) = self.open_message(todo.message)? else {
            return Ok(Part::Gone);
        };
        let detail = &opened.detail;
        let part = detail
            .info
            .parts
            .iter()
            .find(|p| p.ordinal == todo.ordinal && p.hash == todo.hash);
        let Some(part) = part else {
            return Ok(Part::Unreadable("pièce introuvable dans le message"));
        };
        let small = opened.small.get(&part.ordinal);
        if let Some((_, data)) = small.filter(|(hash, _)| *hash == part.hash) {
            return Ok(Part::Content(
                part.filename.clone(),
                part.content_type.clone(),
                data.clone(),
            ));
        }
        match self.part_bytes(detail, part) {
            Ok(content) => Ok(Part::Content(
                part.filename.clone(),
                part.content_type.clone(),
                content,
            )),
            // Encore là, le message devrait avoir tous ses contenus : ne pas repasser sans fin.
            Err(ReadError::Gone) if self.meta.message(todo.message)?.is_some() => {
                Ok(Part::Unreadable("contenu inconnu de la base"))
            }
            Err(ReadError::Gone) => Ok(Part::Gone),
            Err(ReadError::Damaged(_)) => Ok(Part::Unreadable("contenu archivé illisible")),
            Err(ReadError::Engine(e)) => Err(e),
        }
    }

    /// Le message et ses petites pièces, lus une fois tant que ses pièces se suivent. Sous le verrou :
    /// deux fils qui attendent le même message ne le lisent pas deux fois.
    pub(crate) fn open_message(&self, id: MessageId) -> Result<Option<Arc<Opened>>> {
        let mut last = lock(&self.texts.opened);
        if let Some(opened) = last.as_ref().filter(|o| o.detail.id == id) {
            return Ok(Some(Arc::clone(opened)));
        }
        *last = None;
        let Some(weight) = self.meta.message_weight(id)? else {
            return Ok(None);
        };
        let _room = self.shared.preparing.take(weight.raw_size);
        let Some(detail) = self.meta.message(id)? else {
            return Ok(None);
        };
        // Les mêmes pièces que l'index demande.
        let parts = detail.info.parts.iter().filter(|p| searchable(p));
        let inside: Vec<u32> = parts
            .take(MAX_ATTACHMENTS)
            .filter(|p| !detail.blobs.contains(&p.hash))
            .map(|p| p.ordinal)
            .collect();
        let mut small = HashMap::new();
        if !inside.is_empty() {
            match self.restore(&detail) {
                Ok(raw) => {
                    let wanted = |n| inside.binary_search(&n).is_ok();
                    let found = arcmail_mime::extract_parts(&raw, wanted, MAX_SMALL);
                    small.extend(
                        found
                            .into_iter()
                            .map(|(info, data)| (info.ordinal, (info.hash, data))),
                    );
                }
                // Chaque pièce le dira pour elle-même.
                Err(EngineError::NotFound | EngineError::Damaged(_)) => {}
                Err(e) => return Err(e),
            }
        }
        let opened = Arc::new(Opened { detail, small });
        *last = Some(Arc::clone(&opened));
        Ok(Some(opened))
    }

    /// Efface les textes que plus aucun message ne cite. Sous le même verrou que l'extraction :
    /// un texte tout juste écrit n'a pas encore sa ligne en base.
    fn collect_texts(&self) -> Result<()> {
        let mut last = 0;
        loop {
            let page = self.texts.after(last, 500)?;
            let Some((id, _)) = page.last() else { break };
            last = *id;
            for (_, hash) in &page {
                if self.meta.extraction(*hash)?.is_none() {
                    self.texts.forget(hash)?;
                }
            }
        }
        self.texts.clear_flag(Flag::CollectTexts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn todo(n: u8) -> Todo {
        Todo {
            message: MessageId(i64::from(n)),
            ordinal: 0,
            hash: BlobHash([n; 32]),
        }
    }

    #[test]
    fn texts_are_encrypted_and_bound_to_their_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        let store = TextStore::open(&path, &[1; 32]).unwrap();
        assert!(store.is_fresh());
        store.mark_ready().unwrap();
        let hash = BlobHash([7; 32]);
        store.put(&hash, "facture confidentielle été").unwrap();
        assert_eq!(
            store.get(&hash).unwrap().unwrap(),
            "facture confidentielle été"
        );
        // Recopié sous une autre empreinte, le texte ne s'ouvre pas.
        lock(&store.db)
            .execute(
                "INSERT INTO texts (hash, body) SELECT ?1, body FROM texts",
                [[8u8; 32]],
            )
            .unwrap();
        assert_eq!(store.get(&BlobHash([8; 32])).unwrap(), None);
        store.put(&BlobHash([9; 32]), "").unwrap();
        assert_eq!(store.get(&BlobHash([9; 32])).unwrap().unwrap(), "");
        drop(store);
        for entry in fs::read_dir(dir.path()).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            assert!(!bytes.windows(7).any(|w| w == b"facture"));
        }
        let other = TextStore::open(&path, &[2; 32]).unwrap();
        assert!(!other.is_fresh());
        assert_eq!(other.get(&hash).unwrap(), None, "mauvaise clé");
    }

    #[test]
    fn attempts_are_counted_before_the_work_starts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        let store = TextStore::open(&path, &[1; 32]).unwrap();
        store.add_todos(&[todo(1), todo(2)]).unwrap();
        assert_eq!(store.begin(1).unwrap(), [(todo(1), 1)]);
        drop(store);
        let store = TextStore::open(&path, &[1; 32]).unwrap();
        // Celle qui n'a jamais été essayée passe devant.
        assert_eq!(store.begin(1).unwrap(), [(todo(2), 1)]);
        store.finish([&BlobHash([2; 32])]).unwrap();
        assert_eq!(store.begin(9).unwrap(), [(todo(1), 2)]);
        assert_eq!(store.backlog().unwrap(), 1);
    }

    /// Un message lourd ne passe pas devant les autres, et finit quand même.
    #[test]
    fn a_slow_message_waits_for_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let store = TextStore::open(&dir.path().join("t.sqlite"), &[1; 32]).unwrap();
        let piece = |n: u8, message: i64| Todo {
            message: MessageId(message),
            ordinal: u32::from(n),
            ..todo(n)
        };
        let heavy: Vec<_> = (0..50).map(|n| piece(n, 1)).collect();
        store.add_todos(&heavy).unwrap();
        let messages = |limit| -> Vec<i64> {
            let jobs = store.begin(limit).unwrap();
            store.finish(jobs.iter().map(|(t, _)| &t.hash)).unwrap();
            jobs.iter().map(|(t, _)| t.message.0).collect()
        };
        assert_eq!(messages(2), [1, 1]);
        store.spend(MessageId(1), STEP_TIME);
        store.add_todos(&[piece(60, 2), piece(61, 3)]).unwrap();
        assert_eq!(messages(8), [2, 3]);
        store.spend(MessageId(4), STEP_TIME * 2);
        store.add_todos(&[piece(70, 4)]).unwrap();
        assert_eq!(messages(100).len(), 48);
        assert_eq!(messages(8), [4]);
        store.rest(true);
        assert_eq!(store.spent(MessageId(4)), Duration::ZERO);
    }

    #[test]
    fn a_retried_piece_goes_alone_and_unstarted_ones_keep_their_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let store = TextStore::open(&dir.path().join("t.sqlite"), &[1; 32]).unwrap();
        store.add_todos(&[todo(1), todo(2), todo(3)]).unwrap();
        let first = store.begin(3).unwrap();
        store.release(&first[1..]).unwrap();
        // Les deux pièces rendues repartent ensemble, devant celle qui a été essayée.
        assert_eq!(store.begin(9).unwrap(), [(todo(2), 1), (todo(3), 1)]);
        assert_eq!(store.begin(9).unwrap(), [(todo(1), 2)]);
    }

    #[test]
    fn a_file_with_another_structure_is_replaced() {
        for change in [
            "ALTER TABLE todo ADD COLUMN extra TEXT",
            "DROP TABLE flags; CREATE TABLE flags (name TEXT); INSERT INTO flags VALUES ('ready')",
            "DROP TABLE texts",
            "CREATE VIEW extra AS SELECT 1",
            "PRAGMA user_version = 9",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.sqlite");
            let store = TextStore::open(&path, &[1; 32]).unwrap();
            store.mark_ready().unwrap();
            store.add_todos(&[todo(1)]).unwrap();
            lock(&store.db).execute_batch(change).unwrap();
            drop(store);
            let store = TextStore::open(&path, &[1; 32]).unwrap();
            assert!(store.is_fresh(), "{change}");
            assert_eq!(store.backlog().unwrap(), 0, "{change}");
            store.put(&BlobHash([1; 32]), "neuf").unwrap();
            store.mark_ready().unwrap();
            drop(store);
            // La structure refaite est acceptée ensuite.
            assert!(!TextStore::open(&path, &[1; 32]).unwrap().is_fresh());
        }
    }

    #[test]
    fn a_damaged_file_is_replaced_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        fs::write(&path, vec![0x5A; 8192]).unwrap();
        let store = TextStore::open(&path, &[1; 32]).unwrap();
        assert!(store.is_fresh());
        assert_eq!(store.backlog().unwrap(), 0);
    }
}
