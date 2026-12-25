//! Suppression de messages dans la boîte : le seul endroit du code qui sait écrire sur un serveur
//! mail, avec sa propre connexion. Il ne décide rien : l'appelant dit quels UID supprimer, après avoir
//! tout vérifié. Règles et déroulement : `docs/nettoyage.md`.
//!
//! Commandes de lecture en plus de celles de la synchronisation : NAMESPACE et MYRIGHTS. Commandes qui
//! écrivent : SELECT, `UID STORE ±FLAGS.SILENT (\Deleted)` et
//! `UID EXPUNGE`. Jamais CLOSE ni un EXPUNGE sans UID : ils effaceraient ce que d'autres ont marqué.

use crate::{
    CancelToken, FolderInfo, ImapConfig, ImapError,
    date::parse_internal_date,
    download::uid_set,
    ownership::is_personal,
    session::Session,
    wire::{Arg, Completion, Limits, Status, WireError, parse},
};
use arcmail_core::{BlobHash, Timestamp};
use async_imap::imap_proto::{
    AttributeValue, MailboxDatum, MessageSection, Response, ResponseCode, SectionPath,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    time::Duration,
};

/// Droit d'envoyer une commande d'écriture. Son champ est privé : aucun autre module ne peut en
/// fabriquer un, le compilateur s'en charge.
pub(crate) struct WritePermit(());

const PERMIT: WritePermit = WritePermit(());
/// Messages décrits par commande de lecture.
const CHUNK: usize = 500;
/// Description de [`CHUNK`] messages : 8 Kio chacun.
const MAX_ANSWER: u64 = 4 * 1024 * 1024;
/// Octets de messages entiers demandés en une commande. Un plus gros est relu seul.
const READ_BACK: u64 = 8 * 1024 * 1024;
/// Débit en dessous duquel une relecture est abandonnée, en octets par seconde.
const SLOWEST: u64 = 32 * 1024;
/// Un en-tête Message-ID seul : au-delà, le serveur envoie autre chose.
const MAX_HEADER: u64 = 64 * 1024;
const DELETED: &str = "\\Deleted";
/// Drapeaux qui protègent un message, même posés pendant que nous travaillons.
const PROTECTING: [&str; 2] = ["\\Flagged", "\\Draft"];

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CleanupError {
    /// Connexion ou refus passager : à retenter plus tard.
    #[error(transparent)]
    Imap(ImapError),
    #[error(
        "le serveur ne sait pas supprimer des messages précis (UIDPLUS) : tout ce que d'autres ont \
         marqué partirait aussi"
    )]
    NoUidPlus,
    /// Le serveur refuse ce dossier ou cette commande.
    #[error("{0}")]
    Refused(String),
    /// UIDVALIDITY a changé : les UID ne désignent plus les mêmes messages.
    #[error("le serveur a renuméroté le dossier")]
    Renumbered,
    /// Le serveur fait ou dit autre chose que prévu : tout s'arrête.
    #[error("réponse inattendue du serveur : {0}")]
    Inconsistent(String),
    /// L'appelant a demandé l'arrêt.
    #[error("arrêté")]
    Stopped,
}

impl CleanupError {
    /// Continuer demanderait de deviner.
    pub fn is_inconsistent(&self) -> bool {
        matches!(self, Self::Renumbered | Self::Inconsistent(_))
    }
}

impl From<WireError> for CleanupError {
    fn from(e: WireError) -> Self {
        match e {
            WireError::Protocol(_) | WireError::TooLarge(_) => Self::Inconsistent(e.to_string()),
            _ => Self::Imap(e.into()),
        }
    }
}

type Result<T, E = CleanupError> = std::result::Result<T, E>;

/// Un message tel que le serveur le décrit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerMessage {
    pub uid: u32,
    pub size: u64,
    /// `None` si elle est absente ou illisible.
    pub internal_date: Option<Timestamp>,
    pub flags: Vec<String>,
    /// Demandé par [`CleanupSession::inspect`] seulement. `None` : aucun, ou plusieurs.
    pub message_id: Option<Vec<u8>>,
    /// Empreinte du message entier, relu sur le serveur par [`CleanupSession::read_back`]. `None` : pas
    /// demandée, ou le serveur ne le rend pas.
    pub content: Option<BlobHash>,
}

impl ServerMessage {
    pub fn has_flag(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f.eq_ignore_ascii_case(flag))
    }
}

/// Contenu d'un dossier, sans rien y changer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Survey {
    pub uid_validity: u32,
    /// Par UID croissant.
    pub messages: Vec<ServerMessage>,
    /// Messages que le serveur annonce mais ne décrit pas lisiblement.
    pub unreadable: u64,
}

/// Ce que sont devenus les messages d'un lot. Chaque UID est dans une seule liste.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Ils ne sont plus sur le serveur.
    pub gone: Vec<u32>,
    /// Ils y sont encore, sans notre drapeau.
    pub left: Vec<u32>,
    /// Personne ne le sait : à reprendre par [`CleanupSession::withdraw`] sur une autre connexion.
    pub doubt: Vec<u32>,
    pub trouble: Option<CleanupError>,
}

/// Valeur de l'unique en-tête Message-ID, sans ses retours à la ligne. `None` s'il manque, s'il est
/// vide ou s'il y en a plusieurs : rien ne dit alors lequel compte.
pub fn message_id(raw: &[u8]) -> Option<Vec<u8>> {
    const NAME: &[u8] = b"message-id";
    let mut found: Vec<Vec<u8>> = Vec::new();
    let mut inside = false;
    for line in raw.split(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break;
        }
        let folded = line.starts_with(b" ") || line.starts_with(b"\t");
        if folded {
            if let (true, Some(value)) = (inside, found.last_mut()) {
                value.extend_from_slice(line);
            }
            continue;
        }
        let name = line.iter().position(|b| *b == b':').unwrap_or(0);
        inside = line[..name].trim_ascii_end().eq_ignore_ascii_case(NAME);
        if inside {
            found.push(line[name + 1..].to_vec());
        }
    }
    let [value] = found.as_slice() else {
        return None;
    };
    let value: Vec<u8> = value
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    (!value.is_empty()).then_some(value)
}

/// Ce que des réponses non étiquetées ont dit, demandé ou non.
#[derive(Default)]
struct Heard {
    messages: BTreeMap<u32, Seen>,
    present: BTreeSet<u32>,
    read_only: bool,
    uid_validity: Option<u32>,
    permanent: Option<Vec<String>>,
    /// La première réponse contraire à ce qui est demandé.
    odd: Option<&'static str>,
    /// Lignes incompréhensibles.
    garbled: u64,
}

#[derive(Default)]
struct Seen {
    size: Option<u32>,
    date: Option<String>,
    flags: Option<Vec<String>>,
    header: Option<Vec<u8>>,
    content: Option<BlobHash>,
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn starts(frame: &[u8], word: &[u8]) -> bool {
    frame.len() >= word.len() && frame[..word.len()].eq_ignore_ascii_case(word)
}

impl Heard {
    fn sound(&self) -> Result<()> {
        let garbled = (self.garbled > 0).then_some("ligne incompréhensible");
        match self.odd.or(garbled) {
            Some(what) => Err(CleanupError::Inconsistent(what.into())),
            None => Ok(()),
        }
    }

    /// `asked` : UID demandés. D'autres messages peuvent changer de drapeaux au même moment, mais rien
    /// d'autre ne doit être décrit.
    fn hear(&mut self, frame: &[u8], asked: &HashSet<u32>) {
        let Some(response) = parse(frame) else {
            let status = [b"* OK".as_slice(), b"* NO", b"* BAD", b"* BYE"];
            // Un texte libre peut contenir n'importe quoi, une réponse non.
            if !status.iter().any(|s| starts(frame, s)) {
                self.garbled += 1;
            }
            return;
        };
        match response {
            Response::Fetch(_, attributes) => self.hear_message(attributes, asked),
            Response::MailboxData(MailboxDatum::Search(uids)) => self.present.extend(uids),
            Response::Data { outcome, .. } => match outcome.code {
                Some(ResponseCode::UidValidity(v)) => {
                    if self.uid_validity.replace(v).is_some_and(|old| old != v) {
                        self.odd.get_or_insert("deux numérotations à la fois");
                    }
                }
                Some(ResponseCode::ReadOnly) => self.read_only = true,
                Some(ResponseCode::PermanentFlags(flags)) => {
                    self.permanent = Some(flags.into_iter().map(|f| f.into_owned()).collect());
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn hear_message(&mut self, attributes: Vec<AttributeValue<'_>>, asked: &HashSet<u32>) {
        let mut uid = None;
        let mut seen = Seen::default();
        for attribute in attributes {
            match attribute {
                AttributeValue::Uid(v) => {
                    if uid.replace(v).is_some_and(|old| old != v) {
                        self.odd.get_or_insert("deux UID pour un message");
                    }
                }
                AttributeValue::Rfc822Size(v) => seen.size = Some(v),
                AttributeValue::InternalDate(d) => seen.date = Some(d.into_owned()),
                AttributeValue::Flags(f) => {
                    seen.flags = Some(f.into_iter().map(|f| f.into_owned()).collect());
                }
                AttributeValue::BodySection {
                    section: Some(SectionPath::Full(MessageSection::Header)),
                    data,
                    ..
                } => seen.header = Some(data.unwrap_or_default().into_owned()),
                // Rien d'autre qu'une empreinte n'est gardé en mémoire. IMAP interdit l'octet nul dans un
                // message : c'est la marque d'un fichier mal relu. Un serveur qui l'abîme à chaque lecture
                // rendrait deux fois le même contenu, sans que l'original soit archivé.
                AttributeValue::BodySection {
                    section: None,
                    index: None,
                    data: Some(data),
                } if !data.contains(&0) => seen.content = Some(BlobHash::of(&data)),
                _ => {}
            }
        }
        let described = seen.size.is_some()
            || seen.date.is_some()
            || seen.header.is_some()
            || seen.content.is_some();
        match uid {
            Some(uid) if asked.contains(&uid) => {
                if !self.messages.entry(uid).or_default().merge(seen) {
                    self.odd
                        .get_or_insert("deux descriptions d'un même message");
                }
            }
            // Un autre client a changé un drapeau.
            _ if !described => {}
            _ => {
                self.odd
                    .get_or_insert("description d'un message non demandé");
            }
        }
    }
}

impl Seen {
    /// Une même commande peut décrire deux fois un message, si un drapeau change entre-temps. Tous
    /// ses drapeaux comptent alors. Faux si le reste se contredit.
    fn merge(&mut self, new: Self) -> bool {
        fn keep<T: PartialEq>(old: &mut Option<T>, new: Option<T>) -> bool {
            match (&*old, new) {
                (_, None) => true,
                (None, new) => {
                    *old = new;
                    true
                }
                (Some(old), Some(new)) => *old == new,
            }
        }
        if let Some(flags) = new.flags {
            self.flags.get_or_insert_default().extend(flags);
        }
        keep(&mut self.size, new.size)
            && keep(&mut self.date, new.date)
            && keep(&mut self.header, new.header)
            && keep(&mut self.content, new.content)
    }

    fn message(&self, uid: u32) -> Option<ServerMessage> {
        Some(ServerMessage {
            uid,
            size: u64::from(self.size?),
            internal_date: self.date.as_deref().and_then(parse_internal_date),
            flags: self.flags.clone()?,
            message_id: self.header.as_deref().and_then(message_id),
            content: self.content,
        })
    }
}

fn require_ok(done: &Completion, what: &str) -> Result<()> {
    match done.status {
        Status::Ok => Ok(()),
        Status::No => Err(CleanupError::Refused(format!(
            "{what} refusé : {}",
            done.text
        ))),
        Status::Bad => {
            let text = format!("{what} incompris : {}", done.text);
            Err(CleanupError::Inconsistent(text))
        }
    }
}

/// Une connexion de nettoyage. Elle ne fait que lire tant que [`CleanupSession::select`] n'est pas
/// appelé.
pub struct CleanupSession {
    session: Session,
    /// Numérotation du dossier ouvert.
    uid_validity: Option<u32>,
    writable: bool,
    /// Le dossier ouvert est à la personne.
    personal: bool,
}

impl CleanupSession {
    /// Refuse un serveur sans UIDPLUS.
    pub async fn connect(config: &ImapConfig, cancel: &CancelToken) -> Result<Self> {
        let session = Session::connect(config, cancel)
            .await
            .map_err(CleanupError::Imap)?;
        if !session.capabilities.contains("UIDPLUS") {
            session.logout().await;
            return Err(CleanupError::NoUidPlus);
        }
        Ok(Self {
            session,
            uid_validity: None,
            writable: false,
            personal: false,
        })
    }

    /// Les dossiers du serveur, avec ceux qui sont à la personne. Une liste en partie illisible est
    /// refusée : un nom perdu cacherait peut-être deux dossiers de même chemin.
    pub async fn folders(&mut self) -> Result<Vec<FolderInfo>> {
        let listing = self.session.list().await.map_err(CleanupError::Imap)?;
        if listing.unreadable > 0 {
            let what = format!(
                "{} dossier(s) illisible(s) dans la liste",
                listing.unreadable
            );
            return Err(CleanupError::Inconsistent(what));
        }
        let mut folders = listing.folders;
        let spaces = self.session.namespaces().await?;
        for folder in &mut folders {
            folder.personal = is_personal(&spaces, &folder.wire_name, &folder.path);
        }
        self.doubt_rights(&mut folders).await?;
        Ok(folders)
    }

    /// Sur un serveur qui dit nos droits, on administre ses propres dossiers, rarement ceux des autres.
    /// La boîte de réception, toujours à la personne, dit si ce serveur s'y tient : sinon ses réponses
    /// n'apprennent rien. Ce droit n'est jamais une preuve, seule son absence compte.
    async fn doubt_rights(&mut self, folders: &mut [FolderInfo]) -> Result<()> {
        if !self.session.capabilities.contains("ACL") {
            return Ok(());
        }
        let administers =
            |rights: &Option<String>| rights.as_ref().is_some_and(|r| r.contains('a'));
        let inbox = self.session.rights(&["INBOX"]).await?;
        if !inbox.iter().all(administers) {
            return Ok(());
        }
        let mut asked: Vec<&mut FolderInfo> = folders
            .iter_mut()
            .filter(|f| f.personal && !f.wire_name.eq_ignore_ascii_case("INBOX"))
            .collect();
        let names: Vec<&str> = asked.iter().map(|f| f.wire_name.as_str()).collect();
        let rights = self.session.rights(&names).await?;
        for (folder, rights) in asked.iter_mut().zip(&rights) {
            folder.personal = administers(rights);
        }
        Ok(())
    }

    /// Ne se déconnecte jamais par CLOSE, qui effacerait tout ce qui est marqué.
    pub async fn logout(self) {
        self.session.logout().await;
    }

    async fn read(&mut self, command: &str, asked: &HashSet<u32>, heard: &mut Heard) -> Result<()> {
        self.read_up_to(MAX_HEADER, command, asked, heard).await
    }

    async fn read_up_to(
        &mut self,
        literal: u64,
        command: &str,
        asked: &HashSet<u32>,
        heard: &mut Heard,
    ) -> Result<()> {
        self.session.wire.limits = match command.starts_with("UID SEARCH") {
            true => Limits::search(),
            // Des drapeaux démesurés ne se tronquent pas ici : l'un d'eux protège peut-être le message.
            false => Limits {
                literal,
                answer: MAX_ANSWER.max(literal.saturating_mul(2)),
                ..Limits::default()
            },
        };
        let done = self
            .session
            .wire
            .command(&[Arg::Raw(command)], |frame| {
                heard.hear(frame, asked);
                Ok(())
            })
            .await?;
        require_ok(&done, "lecture")?;
        self.check_numbering(heard)
    }

    fn check_numbering(&self, heard: &Heard) -> Result<()> {
        match (self.uid_validity, heard.uid_validity) {
            (Some(ours), Some(said)) if ours != said => Err(CleanupError::Renumbered),
            _ => Ok(()),
        }
    }

    /// Tout le contenu d'un dossier, ouvert en lecture seule (EXAMINE).
    pub async fn survey(&mut self, folder: &FolderInfo) -> Result<Survey> {
        self.close();
        let selected = self.session.examine(&folder.wire_name).await?;
        let uid_validity = selected.map_err(CleanupError::Refused)?.uid_validity;
        self.uid_validity = Some(uid_validity);
        let uids = self.session.uid_search("1:*").await?;
        let uids = uids.map_err(CleanupError::Refused)?;
        let mut messages = Vec::with_capacity(uids.len());
        for chunk in uids.chunks(CHUNK) {
            let asked = chunk.iter().copied().collect();
            let set = uid_set(chunk);
            let command = format!("UID FETCH {set} (UID RFC822.SIZE INTERNALDATE FLAGS)");
            let mut heard = Heard::default();
            self.read(&command, &asked, &mut heard).await?;
            // Une ligne illisible laisse son message de côté, sans empêcher de voir les autres.
            if let Some(odd) = heard.odd {
                return Err(CleanupError::Inconsistent(odd.into()));
            }
            messages.extend(heard.messages.iter().filter_map(|(uid, s)| s.message(*uid)));
        }
        let unreadable = uids.len().saturating_sub(messages.len());
        Ok(Survey {
            uid_validity,
            messages,
            unreadable: count(unreadable),
        })
    }

    /// Combien de messages contient un dossier auquel on ne touchera pas.
    pub async fn count(&mut self, folder: &FolderInfo) -> Result<u64> {
        self.close();
        let selected = self.session.examine(&folder.wire_name).await?;
        Ok(selected.map_err(CleanupError::Refused)?.exists.into())
    }

    /// Ouvre un dossier en écriture (SELECT). `Renumbered` s'il n'a plus cette numérotation. Un dossier
    /// qui n'est pas à la personne s'ouvre aussi, mais seulement pour y retirer nos drapeaux.
    pub async fn select(&mut self, folder: &FolderInfo, uid_validity: u32) -> Result<()> {
        self.close();
        let mut heard = Heard::default();
        let none = HashSet::new();
        let args = [Arg::Raw("SELECT"), Arg::Str(&folder.wire_name)];
        let done = self
            .session
            .wire
            .write_command(&PERMIT, &args, |frame| {
                heard.hear(frame, &none);
                Ok(())
            })
            .await?;
        require_ok(&done, "ouverture en écriture")?;
        if heard.uid_validity != Some(uid_validity) {
            return Err(CleanupError::Renumbered);
        }
        let read_only = starts(done.text.as_bytes(), b"[READ-ONLY]") || heard.read_only;
        let permitted = heard
            .permanent
            .is_none_or(|flags| flags.iter().any(|f| f.eq_ignore_ascii_case(DELETED)));
        if read_only || !permitted {
            let what = "le serveur ne permet pas de supprimer dans ce dossier";
            return Err(CleanupError::Refused(what.into()));
        }
        self.uid_validity = Some(uid_validity);
        self.writable = true;
        self.personal = folder.personal;
        Ok(())
    }

    fn close(&mut self) {
        self.uid_validity = None;
        self.writable = false;
        self.personal = false;
    }

    /// Relit ces messages juste avant de les supprimer. Un UID absent du résultat n'est plus là.
    pub async fn inspect(&mut self, uids: &[u32]) -> Result<Vec<ServerMessage>> {
        let what = "RFC822.SIZE INTERNALDATE FLAGS BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)]";
        self.look(uids, what).await
    }

    /// Relit ces messages en entier et note leur empreinte : ce qui va disparaître vaut-il ce qui est
    /// archivé ? Un message que le serveur ne rend pas, ou plus, ou abîmé, reste sans empreinte.
    pub async fn read_back(&mut self, messages: &mut [ServerMessage]) -> Result<()> {
        let mut rest = messages;
        while let Some(first) = rest.first() {
            let mut bytes = first.size;
            let more = rest[1..].iter().take_while(|m| {
                bytes = bytes.saturating_add(m.size);
                bytes <= READ_BACK
            });
            let count = 1 + more.count();
            let (group, after) = rest.split_at_mut(count);
            rest = after;
            match self.fingerprint(group).await {
                Err(CleanupError::Refused(_)) if count > 1 => {
                    for one in group.chunks_mut(1) {
                        self.fingerprint_one(one).await?;
                    }
                }
                Err(CleanupError::Refused(_)) => {}
                other => other?,
            }
        }
        Ok(())
    }

    async fn fingerprint_one(&mut self, one: &mut [ServerMessage]) -> Result<()> {
        match self.fingerprint(one).await {
            Err(CleanupError::Refused(_)) => Ok(()),
            other => other,
        }
    }

    async fn fingerprint(&mut self, group: &mut [ServerMessage]) -> Result<()> {
        let uids: Vec<u32> = group.iter().map(|m| m.uid).collect();
        let bytes = group.iter().fold(0u64, |n, m| n.saturating_add(m.size));
        let largest = group.iter().map(|m| m.size).max().unwrap_or(0);
        // Un contenu plus long que prévu est un autre contenu, pas une panne : il a la place de le dire.
        let literal = largest.saturating_mul(2).saturating_add(READ_BACK);
        let command = format!("UID FETCH {} (UID BODY.PEEK[])", uid_set(&uids));
        let asked = uids.iter().copied().collect();
        let mut heard = Heard::default();
        let usual = self.session.wire.command_timeout;
        self.session.wire.command_timeout = usual.max(Duration::from_secs(bytes / SLOWEST));
        let read = self.read_up_to(literal, &command, &asked, &mut heard).await;
        self.session.wire.command_timeout = usual;
        read?;
        heard.sound()?;
        for message in group {
            message.content = heard.messages.get(&message.uid).and_then(|s| s.content);
        }
        Ok(())
    }

    /// Ce que le serveur dit de ces UID, et seulement si deux commandes sont d'accord sur ceux qui
    /// existent : sur l'absence d'un message se décide qu'il est supprimé.
    async fn look(&mut self, uids: &[u32], what: &str) -> Result<Vec<ServerMessage>> {
        if self.uid_validity.is_none() {
            return Err(CleanupError::Inconsistent("aucun dossier ouvert".into()));
        }
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let asked = uids.iter().copied().collect();
        let set = uid_set(uids);
        let mut heard = Heard::default();
        let fetch = format!("UID FETCH {set} (UID {what})");
        self.read(&fetch, &asked, &mut heard).await?;
        let search = format!("UID SEARCH UID {set}");
        self.read(&search, &asked, &mut heard).await?;
        let odd = |what: &str| Err(CleanupError::Inconsistent(what.into()));
        heard.sound()?;
        let mut out = Vec::with_capacity(heard.messages.len());
        for (uid, seen) in &heard.messages {
            match seen.message(*uid) {
                Some(message) => out.push(message),
                // Effacé pendant la réponse : quelques drapeaux ont pu passer avant.
                None if !heard.present.contains(uid) => {}
                None => return odd("description incomplète"),
            }
        }
        // Un message a pu disparaître entre les deux commandes, pas apparaître.
        out.retain(|m| heard.present.contains(&m.uid));
        if heard.present.iter().any(|uid| !asked.contains(uid)) {
            return odd("UID non demandé");
        }
        if heard.present.len() != out.len() {
            return odd("message présent mais non décrit");
        }
        Ok(out)
    }

    async fn store(&mut self, uids: &[u32], sign: char) -> Result<()> {
        let set = uid_set(uids);
        let command = format!("UID STORE {set} {sign}FLAGS.SILENT ({DELETED})");
        self.write(&command, "marquage").await
    }

    /// Une réponse étrange compte même si la commande a réussi.
    async fn write(&mut self, command: &str, what: &str) -> Result<()> {
        if !self.writable {
            let what = "aucun dossier ouvert en écriture";
            return Err(CleanupError::Inconsistent(what.into()));
        }
        // Rien n'est demandé : seuls des changements de drapeaux peuvent venir d'eux-mêmes.
        let asked = HashSet::new();
        let mut heard = Heard::default();
        let done = self
            .session
            .wire
            .write_command(&PERMIT, &[Arg::Raw(command)], |frame| {
                heard.hear(frame, &asked);
                Ok(())
            })
            .await?;
        require_ok(&done, what)?;
        self.check_numbering(&heard)?;
        heard.sound()
    }

    /// Ceux que cette recherche trouve dans le dossier ouvert.
    async fn find(&mut self, criterion: &str) -> Result<BTreeSet<u32>> {
        let mut heard = Heard::default();
        let command = format!("UID SEARCH {criterion}");
        self.read(&command, &HashSet::new(), &mut heard).await?;
        heard.sound()?;
        Ok(heard.present)
    }

    /// Un serveur qui efface plus large que demandé emporte ce que d'autres ont marqué. Le nombre
    /// d'effacements annoncés ne le dirait pas : ceux d'un autre client y sont mêlés.
    async fn check_spared(&mut self, others: &[u32]) -> Result<()> {
        let mut lost = 0;
        for chunk in others.chunks(CHUNK) {
            let present = self.find(&format!("UID {}", uid_set(chunk))).await?;
            lost += chunk.iter().filter(|uid| !present.contains(uid)).count();
        }
        if lost == 0 {
            return Ok(());
        }
        let what = format!("{lost} message(s) marqué(s) par d'autres effacé(s) en même temps");
        Err(CleanupError::Inconsistent(what))
    }

    /// Supprime ces messages du dossier ouvert, tels qu'ils viennent d'être lus par
    /// [`CleanupSession::inspect`] : marquer, relire, effacer ces seuls UID, relire. À la moindre
    /// différence, nos drapeaux sont retirés. `go_on` est demandé avant chaque étape qui compte.
    pub async fn delete(
        &mut self,
        batch: &[ServerMessage],
        go_on: &(dyn Fn() -> bool + Send + Sync),
    ) -> Outcome {
        let uids: Vec<u32> = batch.iter().map(|m| m.uid).collect();
        // L'appelant l'a déjà écarté : ceci tient même s'il se trompe.
        if self.writable && !self.personal && !uids.is_empty() {
            let what = "ce dossier n'est pas à la personne";
            return Outcome {
                left: uids,
                trouble: Some(CleanupError::Refused(what.into())),
                ..Outcome::default()
            };
        }
        if uids.is_empty() || !go_on() {
            return Outcome {
                trouble: (!uids.is_empty()).then_some(CleanupError::Stopped),
                left: uids,
                ..Outcome::default()
            };
        }
        if let Err(e) = self.store(&uids, '+').await {
            return self.undo(&uids, e).await;
        }
        let marked = match self.look(&uids, PLAIN).await {
            Ok(marked) => marked,
            Err(e) => return self.undo(&uids, e).await,
        };
        let mut out = Outcome::default();
        let mut targets = Vec::new();
        for before in batch {
            let Some(now) = marked.iter().find(|m| m.uid == before.uid) else {
                // Un autre client a effacé les messages marqués entre-temps, dont celui-ci.
                out.gone.push(before.uid);
                continue;
            };
            let same = now.size == before.size && now.internal_date == before.internal_date;
            if !same || !now.has_flag(DELETED) {
                let odd = if same {
                    "message non marqué malgré l'accord du serveur"
                } else {
                    "un autre message porte cet UID"
                };
                return self
                    .undo(&uids, CleanupError::Inconsistent(odd.into()))
                    .await;
            }
            let new = |f: &str| now.has_flag(f) && !before.has_flag(f);
            if PROTECTING.iter().any(|f| new(f)) {
                out.left.push(before.uid);
            } else {
                targets.push(before.uid);
            }
        }
        if !out.left.is_empty() {
            // Quelqu'un vient d'y tenir : rendus d'abord, et rien ne part tant que ce n'est pas sûr.
            let spared = self.withdraw(&out.left).await;
            if spared.trouble.is_some() || !spared.doubt.is_empty() {
                let e = spared.trouble.unwrap_or(CleanupError::Stopped);
                return self.undo(&uids, e).await;
            }
            out.gone.extend(spared.gone);
            out.left = spared.left;
        }
        if targets.is_empty() {
            return out;
        }
        let others: Vec<u32> = match self.find("DELETED").await {
            Ok(marked) => marked.into_iter().filter(|u| !uids.contains(u)).collect(),
            Err(e) => return out.and(self.undo(&targets, e).await),
        };
        if !go_on() {
            return out.and(self.undo(&targets, CleanupError::Stopped).await);
        }
        let set = uid_set(&targets);
        let erased = self
            .write(&format!("UID EXPUNGE {set}"), "effacement")
            .await;
        // Quoi que le serveur ait répondu, seul ce qui reste dans le dossier compte.
        let mut end = self.withdraw(&targets).await;
        let spared = if end.trouble.is_none() {
            self.check_spared(&others).await
        } else {
            Ok(())
        };
        if let Err(e) = erased.and(spared) {
            end.trouble = Some(e);
        } else if end.trouble.is_none() && !end.left.is_empty() {
            let what = format!(
                "{} message(s) non effacé(s) malgré l'accord du serveur",
                end.left.len()
            );
            end.trouble = Some(CleanupError::Inconsistent(what));
        }
        out.and(end)
    }

    /// Retire nos drapeaux après `e`, qui reste la raison de l'arrêt.
    async fn undo(&mut self, uids: &[u32], e: CleanupError) -> Outcome {
        let mut out = self.withdraw(uids).await;
        out.trouble = Some(e);
        out
    }

    /// Retire notre drapeau de ceux de ces messages qui sont encore là, et dit ce que chacun est
    /// devenu. Le dossier est déjà ouvert par [`CleanupSession::select`].
    pub async fn withdraw(&mut self, uids: &[u32]) -> Outcome {
        let doubt = |e| Outcome {
            doubt: uids.to_vec(),
            trouble: Some(e),
            ..Outcome::default()
        };
        let mut present = match self.look(uids, PLAIN).await {
            Ok(present) => present,
            Err(e) => return doubt(e),
        };
        let marked: Vec<u32> = present
            .iter()
            .filter(|m| m.has_flag(DELETED))
            .map(|m| m.uid)
            .collect();
        let mut trouble = None;
        if !marked.is_empty() {
            trouble = self.store(&marked, '-').await.err();
            present = match self.look(uids, PLAIN).await {
                Ok(present) => present,
                Err(e) => return doubt(trouble.unwrap_or(e)),
            };
        }
        let mut out = Outcome {
            trouble,
            ..Outcome::default()
        };
        for uid in uids {
            match present.iter().find(|m| m.uid == *uid) {
                None => out.gone.push(*uid),
                Some(m) if m.has_flag(DELETED) => out.doubt.push(*uid),
                Some(_) => out.left.push(*uid),
            }
        }
        if !out.doubt.is_empty() && out.trouble.is_none() {
            let what = "drapeau de suppression impossible à retirer";
            out.trouble = Some(CleanupError::Inconsistent(what.into()));
        }
        out
    }
}

/// De quoi reconnaître un message et ses drapeaux.
const PLAIN: &str = "RFC822.SIZE INTERNALDATE FLAGS";

impl Outcome {
    fn and(mut self, other: Self) -> Self {
        self.gone.extend(other.gone);
        self.left.extend(other.left);
        self.doubt.extend(other.doubt);
        self.trouble = self.trouble.or(other.trouble);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_single_message_id_counts() {
        let id = |raw: &str| message_id(raw.as_bytes()).map(|v| String::from_utf8(v).unwrap());
        let same = Some("<a@b>".to_owned());
        assert_eq!(id("Subject: x\r\nMessage-ID: <a@b>\r\n\r\ncorps"), same);
        assert_eq!(id("message-id:<a@b>\n\nMessage-ID: <autre>\n"), same);
        // Replié par un serveur ou par l'expéditeur, c'est le même.
        assert_eq!(id("Message-Id :\r\n  <a@b> \r\nSubject: y\r\n"), same);
        assert_eq!(id("Message-ID: <a@\r\n\tb>\r\n\r\n"), same);
        for none in [
            "",
            "Subject: x\r\n\r\nMessage-ID: <a@b>",
            "Message-ID: \r\n\r\n",
            "Message-ID: <a>\r\nMESSAGE-ID: <b>\r\n\r\n",
            "X-Message-ID: <a>\r\n\r\n",
            " Message-ID: <a>\r\n\r\n",
        ] {
            assert_eq!(id(none), None, "{none:?}");
        }
    }
}
