//! Effacer des pages de la base ce que des suppressions d'avant `secure_delete` y ont laissé.
//!
//! La version 0.1.0 n'effaçait rien : objets, adresses et noms de pièces d'une archive supprimée restaient
//! lisibles dans la place libre du fichier. Un seul passage par base relit chaque page, par petites
//! transactions, et ne remet à zéro que la place libre. Un `VACUUM` ferait la même chose, mais arrêterait
//! toute écriture pendant des minutes sur une très grosse base.
//!
//! Une page n'est touchée que si deux calculs concordent : ce que ses cellules occupent, relu une par une, et
//! ce que son en-tête dit libre, à l'octet près. Au moindre doute, elle est laissée telle quelle et comptée.

use crate::{MetaDb, PAGE_SIZE, Result, lock};
use arcmail_core::Timestamp;
use rusqlite::{Connection, OptionalExtension, params, wal::CheckpointMode};
use std::{collections::HashSet, ops::Range, time::Duration};

const PAGE: usize = PAGE_SIZE as usize;
/// En-tête du fichier, au début de la première page.
const FILE_HEADER: usize = 100;
/// Au-delà, le premier octet d'une page de débordement peut passer pour celui d'une page d'index.
const MAX_PAGES: u32 = 0x0200_0000;
/// Page que SQLite réserve à ses verrous et n'emploie jamais.
const LOCK_PAGE: u32 = 0x4000_0000 / 4096 + 1;

/// Dans la table `meta` : fin du passage, et prochaine page tant qu'il est en cours.
const WIPED_AT: &str = "wiped_at";
const NEXT: &str = "wipe_next";

/// Un passage en cours. Perdu, il reprend où la base le dit.
#[derive(Debug, Default)]
pub struct WipePass {
    /// Pages remises à zéro en partie.
    pub rewritten: u64,
    /// Pages laissées parce que leur contenu ne s'explique pas entièrement.
    pub skipped: u64,
    /// La place libre du fichier est déjà nettoyée.
    free_done: bool,
    trunks: HashSet<u32>,
}

/// Ce qu'une transaction a fait.
#[derive(Default)]
struct Step {
    rewritten: u64,
    skipped: u64,
    trunks: Vec<u32>,
    free_done: bool,
    done: bool,
}

fn be16(page: &[u8], at: usize) -> Option<usize> {
    let bytes = page.get(at..at + 2)?;
    Some(usize::from(u16::from_be_bytes(bytes.try_into().ok()?)))
}

fn be32(page: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(page.get(at..at + 4)?.try_into().ok()?))
}

/// Entier à longueur variable, et sa longueur.
fn varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for (i, byte) in bytes.iter().take(9).enumerate() {
        if i == 8 {
            return Some((value << 8 | u64::from(*byte), 9));
        }
        value = value << 7 | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

/// Suite d'une ligne trop longue pour sa page.
#[derive(Debug, PartialEq, Eq)]
struct Chain {
    first: u32,
    /// Octets qui y sont.
    len: u64,
}

/// Place d'une cellule, et sa suite.
fn cell(page: &[u8], kind: u8, at: usize) -> Option<(usize, Option<Chain>)> {
    let head = if matches!(kind, 2 | 5) { 4 } else { 0 };
    let (first, n) = varint(page.get(at + head..)?)?;
    if kind == 5 {
        return Some((head + n, None));
    }
    let mut size = head + n;
    if kind == 13 {
        size += varint(page.get(at + size..)?)?.1;
    }
    // Formules du format de fichier SQLite, sans octets réservés en fin de page.
    let least = (PAGE - 12) * 32 / 255 - 23;
    let most = if kind == 13 {
        PAGE - 35
    } else {
        (PAGE - 12) * 64 / 255 - 23
    };
    let payload = usize::try_from(first).ok()?;
    if payload <= most {
        // Jamais moins que ce qu'un bloc libre demande.
        return Some(((size + payload).max(4), None));
    }
    let wanted = least + (payload - least) % (PAGE - 4);
    let local = if wanted <= most { wanted } else { least };
    size += local;
    let chain = Chain {
        first: be32(page, at + size)?,
        len: u64::try_from(payload - local).ok()?,
    };
    Some((size + 4, Some(chain)))
}

/// Place libre d'une page de table ou d'index, et les suites de ses lignes. `None` si quoi que ce soit
/// n'est pas exactement comme SQLite l'écrit. `base` : 100 pour la première page.
fn free_space(page: &[u8], base: usize) -> Option<(Vec<Range<usize>>, Vec<Chain>)> {
    let kind = *page.get(base)?;
    let header = match kind {
        2 | 5 => 12,
        10 | 13 => 8,
        _ => return None,
    };
    let count = be16(page, base + 3)?;
    let content = match be16(page, base + 5)? {
        0 => 65_536,
        at => at,
    };
    let fragments = usize::from(*page.get(base + 7)?);
    let end = base + header + 2 * count;
    if page.len() != PAGE || content > PAGE || end > content {
        return None;
    }
    // Ce qui est occupé, puis ce que la chaîne des blocs libres annonce. Le tout ne se recouvre pas.
    let mut taken: Vec<(Range<usize>, bool)> = Vec::with_capacity(count + 8);
    let mut chains = Vec::new();
    for i in 0..count {
        let at = be16(page, base + header + 2 * i)?;
        let (size, chain) = cell(page, kind, at)?;
        if at < content || at + size > PAGE {
            return None;
        }
        taken.push((at..at + size, false));
        chains.extend(chain);
    }
    let mut block = be16(page, base + 1)?;
    let mut last = content;
    while block != 0 {
        let size = be16(page, block + 2)?;
        if block < last || size < 4 || block + size > PAGE {
            return None;
        }
        taken.push((block..block + size, true));
        last = block + size;
        block = be16(page, block)?;
    }
    taken.sort_by_key(|(r, _)| r.start);
    let mut free = Vec::new();
    // Les miettes, trop petites pour un bloc libre : l'en-tête en garde le total.
    let (mut at, mut crumbs) = (content, 0);
    for (range, is_free) in &taken {
        crumbs += range.start.checked_sub(at)?;
        free.push(at..range.start);
        if *is_free {
            // Ses quatre premiers octets tiennent la chaîne.
            free.push(range.start + 4..range.end);
        }
        at = range.end;
    }
    crumbs += PAGE.checked_sub(at)?;
    if crumbs != fragments {
        return None;
    }
    free.push(at..PAGE);
    free.push(end..content);
    Some((free, chains))
}

/// Remet des octets à zéro. Vrai s'ils ne l'étaient pas.
fn blank(bytes: &mut [u8]) -> bool {
    let dirty = bytes.iter().any(|b| *b != 0);
    if dirty {
        bytes.fill(0);
    }
    dirty
}

/// Les pages, telles que la transaction en cours les voit.
struct Pages<'a>(&'a Connection);

impl Pages<'_> {
    fn read(&self, number: u32) -> Result<Vec<u8>> {
        let mut stmt = self
            .0
            .prepare_cached("SELECT data FROM sqlite_dbpage WHERE pgno = ?1")?;
        Ok(stmt.query_row([number], |r| r.get(0))?)
    }

    fn write(&self, number: u32, page: &[u8]) -> Result<()> {
        self.0
            .prepare_cached("UPDATE sqlite_dbpage SET data = ?2 WHERE pgno = ?1")?
            .execute(params![number, page])?;
        Ok(())
    }

    /// Pages libres du fichier : en entier, sauf ce qui en tient la liste. Seulement les listes que ce
    /// passage n'a pas encore vues : depuis `secure_delete`, ce qui se libère est déjà à zéro.
    fn wipe_free(&self, seen: &HashSet<u32>, budget: u32, step: &mut Step) -> Result<()> {
        let first = self.read(1)?;
        let mut trunk = be32(&first, 32).unwrap_or(0);
        let mut left = be32(&first, 36).unwrap_or(0);
        let mut read = 0;
        while trunk != 0 && left > 0 {
            left -= 1;
            let mut page = self.read(trunk)?;
            let next = be32(&page, 0).unwrap_or(0);
            let count = be32(&page, 4).unwrap_or(0);
            let held = usize::try_from(count).unwrap_or(usize::MAX);
            if held > PAGE / 4 - 2 {
                step.skipped += 1;
                break;
            }
            left = left.saturating_sub(count);
            if !seen.contains(&trunk) {
                if read >= budget {
                    return Ok(());
                }
                for i in 0..held {
                    let leaf = be32(&page, 8 + 4 * i).unwrap_or(0);
                    if leaf < 2 {
                        step.skipped += 1;
                        continue;
                    }
                    let mut bytes = self.read(leaf)?;
                    if blank(&mut bytes) {
                        self.write(leaf, &bytes)?;
                        step.rewritten += 1;
                    }
                }
                if blank(&mut page[8 + 4 * held..]) {
                    self.write(trunk, &page)?;
                    step.rewritten += 1;
                }
                read += count + 1;
                step.trunks.push(trunk);
            }
            trunk = next;
        }
        step.free_done = true;
        Ok(())
    }

    /// Place libre d'une page de table ou d'index, et la fin de la dernière page de chaque suite.
    fn wipe_page(&self, number: u32, count: u32, step: &mut Step) -> Result<()> {
        let mut page = self.read(number)?;
        let base = if number == 1 { FILE_HEADER } else { 0 };
        // Débordement, liste des pages libres ou page vide : rien à y lire d'elle-même.
        if !matches!(page.get(base), Some(2 | 5 | 10 | 13)) {
            return Ok(());
        }
        let Some((free, chains)) = free_space(&page, base) else {
            step.skipped += 1;
            return Ok(());
        };
        for chain in chains {
            if !self.wipe_tail(&chain, count, step)? {
                step.skipped += 1;
            }
        }
        let mut dirty = false;
        for range in free {
            dirty |= blank(&mut page[range]);
        }
        if dirty {
            self.write(number, &page)?;
            step.rewritten += 1;
        }
        Ok(())
    }

    /// Faux si la suite n'a pas exactement la longueur annoncée.
    fn wipe_tail(&self, chain: &Chain, count: u32, step: &mut Step) -> Result<bool> {
        let room = PAGE - 4;
        let mut left = usize::try_from(chain.len).unwrap_or(usize::MAX);
        let mut number = chain.first;
        loop {
            if number < 2 || number > count {
                return Ok(false);
            }
            let mut page = self.read(number)?;
            let next = be32(&page, 0).unwrap_or(0);
            if left > room {
                left -= room;
                number = next;
                continue;
            }
            if next != 0 || left == 0 {
                return Ok(false);
            }
            if blank(&mut page[4 + left..]) {
                self.write(number, &page)?;
                step.rewritten += 1;
            }
            return Ok(true);
        }
    }
}

fn get(conn: &Connection, key: &str) -> Result<Option<String>> {
    let found = conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0));
    Ok(found.optional()?)
}

fn set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )?
    .execute([key, value])?;
    Ok(())
}

fn unset(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM meta WHERE key = ?1", [key])?;
    Ok(())
}

/// Une base neuve n'a rien à effacer.
pub(crate) fn note_clean(conn: &Connection) -> Result<()> {
    set(conn, WIPED_AT, "0")
}

impl MetaDb {
    /// Cette base attend-elle encore son passage ?
    pub fn wipe_due(&self) -> Result<bool> {
        self.read(|c| Ok(get(c, WIPED_AT)?.is_none()))
    }

    /// Avance un passage d'environ `limit` pages, en une transaction. Rend vrai quand il est fini.
    ///
    /// À n'appeler que sur une base que [`Self::check_integrity`] trouve saine : une page oubliée de tous y
    /// ferait effacer la fin d'une autre.
    pub fn wipe_step(&self, pass: &mut WipePass, limit: u32, now: Timestamp) -> Result<bool> {
        let step = self.write_batch(|tx| {
            let mut step = Step::default();
            let pages = Pages(tx);
            let first = pages.read(1)?;
            let count: u32 = tx.query_row("PRAGMA page_count", [], |r| r.get(0))?;
            // Autre taille de page, octets réservés ou pages de pointeurs : pas une base que nous créons.
            let ours = first.len() == PAGE && first[20] == 0 && be32(&first, 52) == Some(0);
            if !ours || count >= MAX_PAGES {
                step.skipped += u64::from(count);
                step.done = true;
            } else if !pass.free_done {
                pages.wipe_free(&pass.trunks, limit, &mut step)?;
            } else {
                let next = get(tx, NEXT)?.and_then(|next| next.parse().ok());
                let next: u32 = next.unwrap_or(1);
                let end = next.saturating_add(limit).min(count.saturating_add(1));
                for number in (next..end).filter(|n| *n != LOCK_PAGE) {
                    if self.must_yield() {
                        return Ok(None);
                    }
                    pages.wipe_page(number, count, &mut step)?;
                }
                step.done = end > count;
                if !step.done {
                    set(tx, NEXT, &end.to_string())?;
                }
            }
            if step.done {
                unset(tx, NEXT)?;
                set(tx, WIPED_AT, &now.to_string())?;
            }
            Ok(Some(step))
        })?;
        pass.rewritten += step.rewritten;
        pass.skipped += step.skipped;
        pass.trunks.extend(step.trunks);
        pass.free_done |= step.free_done;
        if step.done {
            self.empty_wal();
        }
        Ok(step.done)
    }

    /// Le WAL garde d'anciennes images de pages jusqu'à ce que d'autres les recouvrent. Vidé seulement si
    /// personne ne s'en sert : sinon, il se recouvrira.
    fn empty_wal(&self) {
        self.checkpoint(0);
        let conn = lock(&self.checkpointer);
        // Sans attendre : cette étape-ci arrête les écritures.
        let emptied = conn
            .busy_timeout(Duration::ZERO)
            .and_then(|()| conn.wal_checkpoint_v2(None::<&str>, CheckpointMode::TRUNCATE));
        if let Err(e) = emptied {
            tracing::debug!(error = %e, "WAL gardé, encore employé");
        }
        if let Err(e) = conn.busy_timeout(crate::BUSY_TIMEOUT) {
            tracing::warn!(error = %e, "délai d'attente du report du WAL");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_are_read_like_sqlite_writes_them() {
        assert_eq!(varint(&[0x7f]), Some((127, 1)));
        assert_eq!(varint(&[0x81, 0x00]), Some((128, 2)));
        assert_eq!(varint(&[0xff; 9]), Some((u64::MAX, 9)));
        assert_eq!(varint(&[0x80]), None);
    }

    /// La dernière page d'une ligne longue garde ce qui s'y trouvait avant elle.
    #[test]
    fn the_end_of_a_long_row_is_wiped_too() {
        let conn = Connection::open_in_memory().unwrap();
        // D'autres longueurs remplissent exactement la dernière page.
        conn.execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (printf('%.8300c', 'v'))")
            .unwrap();
        let pages = Pages(&conn);
        let count: u32 = conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        let last = (2..=count).find(|n| {
            let page = pages.read(*n).unwrap();
            page[..4] == [0; 4] && page[4] == b'v'
        });
        let last = last.unwrap();
        let mut page = pages.read(last).unwrap();
        assert_eq!(page[PAGE - 1], 0);
        page[PAGE - 6..].fill(b'S');
        pages.write(last, &page).unwrap();
        let mut step = Step::default();
        for number in 1..=count {
            pages.wipe_page(number, count, &mut step).unwrap();
        }
        assert_eq!((step.rewritten, step.skipped), (1, 0));
        assert_eq!(pages.read(last).unwrap()[PAGE - 6..], [0; 6]);
        let kept: String = conn.query_row("SELECT a FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, "v".repeat(8300));
    }

    /// Une page qui ne s'explique pas entièrement est laissée telle quelle.
    #[test]
    fn a_page_with_any_doubt_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let conn = Connection::open(dir.path().join("x")).unwrap();
        conn.execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES ('un'), ('deux'), ('trois')")
            .unwrap();
        conn.execute("DELETE FROM t WHERE a = 'deux'", []).unwrap();
        let good = Pages(&conn).read(2).unwrap();
        assert!(free_space(&good, 0).is_some());
        // Nombre de cellules, début du contenu, miettes, bloc libre : chacun faussé d'un cran.
        for at in [2, 4, 6, 7] {
            let mut bad = good.clone();
            bad[at] = bad[at].wrapping_add(1);
            assert!(free_space(&bad, 0).is_none(), "octet {at}");
        }
        assert!(free_space(&good[..100], 0).is_none());
        assert!(free_space(&vec![0; PAGE], 0).is_none());
    }
}
