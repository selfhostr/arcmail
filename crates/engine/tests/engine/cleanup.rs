//! Nettoyage de la boîte, contre le serveur factice de la crate imap. Chaque règle a un message
//! qu'elle est seule à protéger : la retirer du code le ferait supprimer.

use crate::common::{run as block_on, *};
use crate::sync::{
    connect,
    server::{self, Act, Bad, Folder, Server, State},
};
use arcmail_control::{Role, SettingsPatch};
use arcmail_core::{AccountId, ArchiveId, BlobHash};
use arcmail_engine::*;
use std::{collections::BTreeSet, fs, path::PathBuf, time::Duration};
use tempfile::TempDir;

const DAY: i64 = 86_400;
const CAPABILITIES: &str = "IMAP4rev1 AUTH=PLAIN UIDPLUS";
const ADDRESS: &str = "alice@example.org";

fn date(at: i64) -> String {
    let at = jiff::Timestamp::from_second(at).unwrap();
    at.strftime("%d-%b-%Y %H:%M:%S +0000").to_string()
}

/// Reçu il y a `days` jours, à l'ouverture du monde.
fn ago(days: i64) -> String {
    date(NOW - days * DAY)
}

fn body(n: usize) -> Vec<u8> {
    mail(n, &format!("texte {n}"), vec![])
}

fn months(keep_days: u32) -> CleanupRules {
    CleanupRules {
        keep_days,
        keep_flagged: true,
        exclude_folders: Vec::new(),
    }
}

/// Une boîte archivée, un dossier de sauvegarde réglé, rien de nettoyé.
struct Lab {
    w: World,
    server: Server,
    account: AccountId,
    archive: ArchiveId,
    backups: TempDir,
}

fn tune(config: &mut EngineConfig) {
    config.cleanup = CleanupTuning {
        io_timeout: Duration::from_secs(2),
        retry_delay: Duration::from_millis(5),
        grace: Duration::from_millis(300),
        ..CleanupTuning::default()
    };
}

impl Lab {
    async fn new(setup: impl FnOnce(&mut State)) -> Self {
        Self::with(setup, |_| {}).await
    }

    async fn with(setup: impl FnOnce(&mut State), change: impl FnOnce(&mut EngineConfig)) -> Self {
        let server = Server::start(|s| {
            s.capabilities = Some(CAPABILITIES.into());
            setup(s);
        })
        .await;
        let w = World::with(|c| {
            tune(c);
            change(c);
        });
        let (account, archive) = connect(&w, &server, "alice", server::PASSWORD);
        // Une sauvegarde veut plus de place que le petit /dev/shm des essais.
        let backups = tempfile::tempdir().unwrap();
        let lab = Self {
            w,
            server,
            account,
            archive,
            backups,
        };
        lab.set_destination(true);
        lab
    }

    fn t(&self) -> TenantHandle {
        self.w.t()
    }

    fn set_destination(&self, on: bool) {
        let mut settings = self.w.engine.maintenance_settings(&root()).unwrap();
        settings.backup.destination = on.then(|| self.backups.path().to_owned());
        self.w
            .engine
            .set_maintenance_settings(&root(), settings)
            .unwrap();
    }

    async fn sync(&self) {
        let ticket = self.t().sync_now(&self.w.admin, self.archive).unwrap();
        assert_eq!(ticket.wait().await.unwrap().failure, None);
    }

    fn backup(&self) -> String {
        let report = self.w.engine.backup(&root(), self.backups.path()).unwrap();
        assert_eq!(report.warnings, [""; 0]);
        report.snapshot
    }

    /// Archivé, sauvegardé, et assez de temps passé.
    async fn settle(&self) {
        self.sync().await;
        self.backup();
        self.w.live(DAY);
    }

    fn status(&self) -> CleanupStatus {
        self.t()
            .cleanup_status(&self.w.admin, self.account)
            .unwrap()
    }

    async fn preview(&self, rules: &CleanupRules) -> CleanupPreview {
        let ticket = self.t().preview_cleanup(&self.w.admin, self.account, rules);
        ticket.unwrap().wait().await;
        self.status().preview.unwrap()
    }

    async fn enable(&self, rules: &CleanupRules) -> CleanupPreview {
        let preview = self.preview(rules).await;
        assert_eq!(preview.state, PreviewState::Ready, "{preview:?}");
        self.t()
            .enable_cleanup(&self.w.admin, self.account, preview.id, ADDRESS)
            .unwrap();
        preview
    }

    async fn pass(&self) -> CleanupRunView {
        let ticket = self.t().run_cleanup(&self.w.admin, self.account).unwrap();
        ticket.wait().await;
        self.status().last_run.unwrap()
    }

    fn uids(&self, folder: &str) -> Vec<u32> {
        self.server.with(|s| s.uids(folder))
    }

    fn flagged_deleted(&self) -> Vec<u32> {
        self.server.with(|s| {
            let messages = s.folder("INBOX").messages.iter();
            let marked = messages.filter(|(_, m)| m.flags.contains("\\Deleted"));
            marked.map(|(uid, _)| *uid).collect()
        })
    }

    fn hook(&self, verb: &'static str, act: impl FnMut(&mut Vec<Folder>) -> Act + Send + 'static) {
        let mut act = Some(act);
        self.server.with(|s| {
            s.hook = Some(Box::new(move |folders, command| {
                match act.take_if(|_| command.starts_with(verb)) {
                    Some(mut act) => act(folders),
                    None => Act::Go,
                }
            }));
        });
    }

    fn switch(&self, on: bool) {
        switch(&self.w.engine, on);
    }

    /// Lignes du journal d'un type donné.
    fn journal(&self, kind: &str) -> Vec<serde_json::Value> {
        self.w.drain();
        let mut lines = journal_lines(&self.w.tenant_dir());
        lines.retain(|l| l["type"] == kind);
        lines
    }

    fn reopen(self, change: impl FnOnce(&mut EngineConfig)) -> Self {
        let w = self.w.reopen_with(|c| {
            tune(c);
            change(c);
        });
        Self { w, ..self }
    }

    /// Aucune commande qui effacerait autre chose que ce qu'elle nomme.
    fn only_targeted(&self) {
        for command in self.server.commands() {
            assert!(!command.starts_with("CLOSE"), "{command}");
            assert!(!command.starts_with("EXPUNGE"), "{command}");
        }
    }

    fn writes(&self) -> usize {
        let commands = self.server.commands();
        let writes = |c: &&String| {
            ["SELECT", "UID STORE", "UID EXPUNGE"]
                .iter()
                .any(|w| c.starts_with(w))
        };
        commands.iter().filter(writes).count()
    }
}

fn switch(engine: &Engine, on: bool) {
    let patch = SettingsPatch {
        mailbox_cleanup: Some(on),
        ..Default::default()
    };
    engine.control().update_settings(&root(), &patch).unwrap();
}

fn kept(run: &CleanupRunView) -> Vec<(&str, u64)> {
    run.kept.iter().map(|(k, n)| (k.as_str(), *n)).collect()
}

/// `n` vieux messages que rien ne protège.
fn plain(n: usize) -> impl FnOnce(&mut State) {
    move |s| {
        for i in 1..=n {
            s.put("INBOX", body(i), &ago(400 - i as i64), "\\Seen");
        }
    }
}

#[test]
fn each_rule_alone_protects_its_message() {
    block_on(async {
        let mut lab = Lab::new(|s| {
            s.folder("INBOX");
            s.put("INBOX", body(1), &ago(200), "\\Seen");
            s.put("INBOX", body(2), &ago(88), "");
            s.put("INBOX", body(3), &ago(200), "\\Flagged");
            s.put("INBOX", body(4), &ago(200), "\\Seen \\Deleted");
            s.put("INBOX", body(5), &ago(200), "\\Draft");
            let text = String::from_utf8(body(6)).unwrap();
            s.put(
                "INBOX",
                text.replace("Message-ID:", "X-Message-ID:"),
                &ago(200),
                "",
            );
            s.put("INBOX", body(7), "NIL", "");
            s.put("INBOX", body(8), &ago(200), "");
            s.bad.insert(8, Bad::Refuse);
            for n in 9..=11 {
                s.put("INBOX", body(n), &ago(200), "");
            }
            s.put("Brouillons", body(20), &ago(200), "");
            s.put("Exclu", body(21), &ago(200), "");
            s.put("Perso", body(22), &ago(200), "");
            s.put("Envoy&AOk-s", body(23), &ago(300), "\\Seen");
        })
        .await;
        let mut settings = named("I");
        settings.exclude_folders = vec!["Exclu".into()];
        lab.t()
            .update_archive(&lab.w.admin, lab.archive, &settings)
            .unwrap();
        let ticket = lab.t().sync_now(&lab.w.admin, lab.archive).unwrap();
        ticket.wait().await.unwrap();
        lab.backup();
        lab.w.live(DAY);
        lab.server.with(|s| {
            s.bad.clear();
            // Ce que le serveur dit n'est plus ce qui est archivé.
            let message = |s: &mut State, uid: u32| s.folder("INBOX").messages[&uid].clone();
            let mut longer = message(s, 9);
            longer.body.push(b'!');
            let mut renamed = message(s, 10);
            let text = String::from_utf8(renamed.body).unwrap();
            renamed.body = text.replace("<10@", "<99@").into();
            let mut redated = message(s, 11);
            redated.date = ago(201);
            let inbox = &mut s.folder("INBOX").messages;
            inbox.insert(9, longer);
            inbox.insert(10, renamed);
            inbox.insert(11, redated);
            // Arrivé depuis la dernière synchronisation, avec une vieille date.
            s.put("INBOX", body(12), &ago(200), "");
        });
        let rules = CleanupRules {
            exclude_folders: vec!["Perso".into()],
            ..months(90)
        };
        let preview = lab.enable(&rules).await;
        // L'aperçu ne relit pas les messages : le Message-ID ne se vérifie qu'au dernier moment.
        assert_eq!((preview.count, preview.folders.len()), (4, 5));
        assert_eq!(preview.folders[0].path.0, ["Envoyés"]);
        let bytes: u64 = preview.folders.iter().map(|f| f.bytes).sum();
        assert_eq!(preview.bytes, bytes);
        assert_eq!(lab.writes(), 0, "un aperçu n'écrit rien");

        let run = lab.pass().await;
        assert_eq!(
            (run.failure.clone(), run.removed, run.remaining),
            (None, 2, 0)
        );
        assert_eq!(lab.uids("INBOX"), (2..=12).collect::<Vec<_>>());
        assert_eq!(lab.uids("Envoy&AOk-s"), [0; 0]);
        for folder in ["Brouillons", "Exclu", "Perso"] {
            assert_eq!(lab.uids(folder).len(), 1, "{folder}");
        }
        let expected = [
            ("date", 1),
            ("deleted", 1),
            ("draft", 2),
            ("excluded", 2),
            ("failed", 1),
            ("flagged", 1),
            ("message_id", 2),
            ("not_archived", 1),
            ("recent", 1),
            ("size", 1),
            ("unreadable", 1),
        ];
        assert_eq!(kept(&run), expected);
        // Personne d'autre n'a perdu son drapeau, et nous n'en avons laissé aucun.
        assert_eq!(lab.flagged_deleted(), [4]);
        lab.only_targeted();

        // Le drapeau se règle, avec un nouvel aperçu.
        let rules = CleanupRules {
            keep_flagged: false,
            ..rules
        };
        lab.enable(&rules).await;
        assert_eq!(lab.pass().await.removed, 1);
        assert!(!lab.uids("INBOX").contains(&3));

        // Et le reste s'use avec le temps : le trop récent finit par partir.
        lab.w.live(2 * DAY);
        assert_eq!(lab.pass().await.removed, 1);
        assert!(!lab.uids("INBOX").contains(&2));
        lab = lab.reopen(|_| {});
        lab.w.drain();
    });
}

/// `LIST` rend aussi les dossiers publics de l'entreprise et ceux que d'autres partagent.
#[test]
fn shared_folders_are_archived_but_never_emptied() {
    block_on(async {
        let shared = ["Public/Factures", "Shared/Direction"];
        let lab = Lab::new(|s| {
            s.capabilities = Some(format!("{CAPABILITIES} NAMESPACE"));
            s.namespaces = Some(r#"(("" "/")) (("Shared/" "/")) (("Public/" "/"))"#.into());
            plain(3)(s);
            for (at, name) in shared.iter().enumerate() {
                for n in 0..3 {
                    s.put(name, body(10 + 10 * at + n), &ago(400), "\\Seen");
                }
            }
        })
        .await;
        lab.settle().await;
        // Archivés comme le reste.
        assert_eq!(lab.w.contents()[&lab.archive].len(), 9);
        let preview = lab.enable(&months(90)).await;
        assert_eq!(preview.count, 3);
        let set_aside: Vec<_> = preview
            .folders
            .iter()
            .filter(|f| f.kept.get(&KeptReason::Shared) == Some(&3) && f.count == 0)
            .map(|f| f.path.0.join("/"))
            .collect();
        assert_eq!(set_aside, shared);

        let run = lab.pass().await;
        assert_eq!((run.failure.clone(), run.removed), (None, 3));
        assert_eq!(kept(&run), [("shared", 6)]);
        assert_eq!(lab.uids("INBOX"), [0; 0]);
        for name in shared {
            assert_eq!(lab.uids(name).len(), 3, "{name}");
            let opened = format!("SELECT \"{name}\"");
            assert!(!lab.server.commands().contains(&opened), "{name}");
        }
    });
}

/// Deux boîtes d'un même client sur un serveur muet n'arrêtent pas le nettoyage des autres clients.
#[test]
fn one_tenant_never_takes_every_cleanup_place() {
    block_on(async {
        let patient = |c: &mut EngineConfig| c.cleanup.io_timeout = Duration::from_secs(60);
        let lab = Lab::with(plain(2), patient).await;
        let (_, archive) = connect(&lab.w, &lab.server, "bob", server::PASSWORD);
        let bob = lab.t().archive(&lab.w.admin, archive).unwrap().account;

        let (tenant, admin, _, _) = populate(&lab.w.engine, "second");
        let other = lab.w.engine.tenant(&admin, tenant).unwrap();
        let theirs = Server::start(|s| {
            s.capabilities = Some(CAPABILITIES.into());
            plain(2)(s);
        })
        .await;
        let settings = crate::sync::settings(&theirs, "alice");
        let secret = Secret::new(server::PASSWORD.to_owned());
        let account = other.create_account(&admin, &settings, Some(&secret));
        let account = account.unwrap();
        let second = other.create_archive(&admin, account, &named("I")).unwrap();

        lab.sync().await;
        for (t, access, archive) in [(&lab.t(), &lab.w.admin, archive), (&other, &admin, second)] {
            let ticket = t.sync_now(access, archive).unwrap();
            assert_eq!(ticket.wait().await.unwrap().failure, None);
        }
        lab.backup();
        lab.w.live(DAY);
        other.clock(&root()).unwrap();
        lab.enable(&months(90)).await;
        for (t, access, account, address) in [
            (&lab.t(), &lab.w.admin, bob, "bob@example.org"),
            (&other, &admin, account, ADDRESS),
        ] {
            let ticket = t.preview_cleanup(access, account, &months(90)).unwrap();
            ticket.wait().await;
            let preview = t.cleanup_status(access, account).unwrap().preview.unwrap();
            t.enable_cleanup(access, account, preview.id, address)
                .unwrap();
        }

        lab.server.with(|s| s.mute = Some(("LIST".into(), 100)));
        let _stuck: Vec<_> = [lab.account, bob]
            .map(|a| lab.t().run_cleanup(&lab.w.admin, a).unwrap())
            .into();
        let ticket = other.run_cleanup(&admin, account).unwrap();
        tokio::time::timeout(Duration::from_secs(20), ticket.wait())
            .await
            .expect("le second client attend le premier");
        let run = other
            .cleanup_status(&admin, account)
            .unwrap()
            .last_run
            .unwrap();
        assert_eq!((run.failure, run.removed), (None, 2));
        lab.w.engine.shutdown().await;
    });
}

/// Un passage qui n'en finit pas rend sa place : rien n'est supprimé à moitié, le reste attend.
#[test]
fn an_endless_pass_gives_its_place_back() {
    block_on(async {
        let lab = Lab::new(plain(3)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        let lab = lab.reopen(|c| c.cleanup.max_duration = Duration::ZERO);
        let run = lab.pass().await;
        assert_eq!(run.failure.unwrap().kind, CleanupFailureKind::Connection);
        assert_eq!((run.removed, lab.uids("INBOX").len()), (0, 3));
        assert_eq!(lab.flagged_deleted(), [0; 0]);
        let lab = lab.reopen(|_| {});
        assert_eq!(lab.pass().await.removed, 3);
    });
}

/// Une première lecture abîmée, mais de la bonne taille, ne se voit ni dans l'archive ni dans la
/// sauvegarde : seul le serveur a encore l'original.
#[test]
fn an_original_unlike_its_archived_copy_stays() {
    block_on(async {
        let lab = Lab::new(|s| {
            plain(4)(s);
            // Les en-têtes restent dans la moitié intacte : tout le reste concorde, seul le contenu trahit.
            for uid in [2, 4] {
                let message = s.folder("INBOX").messages.get_mut(&uid).unwrap();
                message.body.extend(vec![b'x'; 2000]);
            }
            s.bad.insert(4, Bad::Zeroed);
        })
        .await;
        lab.settle().await;
        let original = lab.server.with(|s| {
            // La première lecture de celui-ci s'était trompée sans octet nul, donc sans se trahir.
            let message = s.folder("INBOX").messages.get_mut(&2).unwrap();
            message.body.truncate(message.body.len() - 1000);
            message.body.extend(vec![b'y'; 1000]);
            // Celui-ci était bon : c'est maintenant que le serveur ne sait plus le rendre.
            s.bad.insert(3, Bad::Refuse);
            // Celui-là est abîmé à chaque lecture : les deux copies concordent, et l'original manque.
            s.bad.insert(4, Bad::Zeroed);
            s.folder("INBOX").messages[&2].body.clone()
        });
        assert_eq!(lab.enable(&months(90)).await.count, 3);
        let run = lab.pass().await;
        assert_eq!((run.failure.clone(), run.removed), (None, 1));
        // Le 4 est archivé avec ses octets nuls : compté comme un échec, il ne sera jamais supprimé ainsi.
        assert_eq!(kept(&run), [("content", 2), ("failed", 1)]);
        assert_eq!(lab.uids("INBOX"), [2, 3, 4]);
        assert_eq!(lab.flagged_deleted(), [0; 0]);
        let still = lab.server.with(|s| s.folder("INBOX").messages[&2].clone());
        assert_eq!((&still.body, still.flags.as_str()), (&original, "\\Seen"));

        // Pas retéléchargés à chaque passage.
        let reads = |lab: &Lab| lab.server.with(|s| s.body_fetches);
        let before = reads(&lab);
        lab.pass().await;
        assert_eq!(reads(&lab), before);

        // Le serveur rend autre chose que l'archive : quelqu'un l'apprend, et la synchronisation suivante
        // garde aussi cette version-là, puis celle du 4, enfin saine.
        let doubtful = |lab: &Lab| {
            let alerts = lab.t().alerts(&lab.w.admin).unwrap();
            let ours = alerts.iter().find(|a| a.kind == AlertKind::SizeMismatch);
            ours.map(|a| a.count)
        };
        assert_eq!(doubtful(&lab), Some(2));
        lab.server.with(|s| s.bad.clear());
        lab.w.live(DAY);
        lab.sync().await;
        let archived = lab.w.contents().remove(&lab.archive).unwrap();
        let whole = lab.server.with(|s| s.folder("INBOX").messages.clone());
        assert_eq!(archived.len(), 6);
        for uid in [2, 3, 4] {
            assert!(
                archived
                    .iter()
                    .any(|(_, hash)| *hash == BlobHash::of(&whole[&uid].body)),
                "{uid}"
            );
        }
        // Deux versions sous un numéro : ils restent. Le 3 n'en a qu'une.
        lab.backup();
        lab.w.live(DAY);
        let run = lab.pass().await;
        assert_eq!((run.removed, kept(&run)), (1, vec![("ambiguous", 2)]));
        assert_eq!(lab.uids("INBOX"), [2, 4]);
    });
}

/// Le serveur est revenu à une sauvegarde : un UID connu porte un autre message. Il ne part ni avant d'être
/// archivé, ni après, puisque son numéro en désigne deux.
#[test]
fn a_reused_uid_is_never_deleted() {
    block_on(async {
        let lab = Lab::new(plain(4)).await;
        lab.settle().await;
        lab.server.with(|s| {
            let folder = s.folder("INBOX");
            folder.messages.retain(|uid, _| *uid <= 2);
            folder.next = 3;
            // Même date, même taille et même Message-ID que l'ancien 3 : seul le contenu diffère.
            let twin = String::from_utf8(body(3))
                .unwrap()
                .replace("texte", "autre");
            s.put("INBOX", twin, &ago(397), "\\Seen");
            s.put("INBOX", body(9), &ago(200), "\\Seen");
        });
        lab.enable(&months(90)).await;
        let run = lab.pass().await;
        assert_eq!(run.removed, 2);
        assert_eq!(lab.uids("INBOX"), [3, 4]);

        // Archivés à la synchronisation suivante, à côté de ceux d'avant.
        lab.w.clock.advance(1);
        let ticket = lab.t().sync_now(&lab.w.admin, lab.archive).unwrap();
        let done = ticket.wait().await.unwrap();
        assert_eq!(done.failure.unwrap().kind, SyncFailureKind::Rewound);
        lab.backup();
        lab.w.live(DAY);
        let run = lab.pass().await;
        assert_eq!((run.removed, lab.uids("INBOX")), (0, vec![3, 4]));
        // Le jumeau, que rien ne distinguait, est reconnu au contenu par le nettoyage lui-même.
        lab.sync().await;
        assert_eq!(lab.w.contents()[&lab.archive].len(), 6);
    });
}

#[test]
fn neither_fresh_nor_unsaved_messages_go() {
    block_on(async {
        let lab = Lab::new(plain(2)).await;
        lab.sync().await;
        lab.backup();
        // Sauvegardé, mais archivé depuis moins de 24 heures, même avec « ne rien garder ».
        let preview = lab.enable(&months(0)).await;
        assert_eq!(preview.count, 2);
        assert_eq!(preview.waiting[&KeptReason::Fresh], 2);
        lab.w.live(DAY - 1);
        let run = lab.pass().await;
        assert_eq!((run.removed, kept(&run)), (0, vec![("fresh", 2)]));

        // Archivé depuis plus de 24 heures, mais après la dernière sauvegarde.
        lab.server
            .with(|s| s.put("INBOX", body(3), &ago(200), "\\Seen"));
        lab.sync().await;
        lab.w.live(DAY);
        let run = lab.pass().await;
        assert_eq!((run.removed, kept(&run)), (2, vec![("not_backed_up", 1)]));
        assert_eq!(lab.uids("INBOX"), [3]);
        lab.backup();
        assert_eq!(lab.pass().await.removed, 1);
        assert_eq!(lab.uids("INBOX"), [0; 0]);
    });
}

/// Abîme le milieu de chaque pack de ce dossier.
fn damage(dir: PathBuf) {
    let mut hit = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let mut bytes = fs::read(&path).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xff;
        fs::write(&path, bytes).unwrap();
        hit += 1;
    }
    assert!(hit > 0);
}

#[test]
fn a_message_that_does_not_read_back_stays() {
    block_on(async {
        // Dans l'archive.
        let lab = Lab::new(plain(1)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        damage(lab.w.tenant_dir().join("packs"));
        let run = lab.pass().await;
        assert_eq!((run.removed, kept(&run)), (0, vec![("damaged", 1)]));
        assert!(lab.w.alert_kinds().contains(&AlertKind::MessageDamaged));

        // Dans la sauvegarde.
        let lab = Lab::new(plain(1)).await;
        lab.sync().await;
        let name = lab.backup();
        lab.w.live(DAY);
        lab.enable(&months(90)).await;
        let snapshot = lab.backups.path().join("snapshots").join(name);
        let tenant = snapshot.join("tenants").join(lab.w.tenant.to_string());
        damage(tenant.join("packs"));
        let run = lab.pass().await;
        assert_eq!((run.removed, kept(&run)), (0, vec![("not_backed_up", 1)]));
        assert_eq!(run.failure.unwrap().kind, CleanupFailureKind::Backup);

        // Et si elle a disparu, ou si son manifeste a changé.
        let manifest = snapshot.join("manifest.json");
        let bytes = fs::read(&manifest).unwrap();
        fs::write(&manifest, [bytes, b" ".to_vec()].concat()).unwrap();
        let run = lab.pass().await;
        assert_eq!(
            (run.removed, run.failure.unwrap().kind),
            (0, CleanupFailureKind::Backup)
        );
        fs::remove_dir_all(&snapshot).unwrap();
        let run = lab.pass().await;
        assert_eq!(
            (run.removed, run.failure.unwrap().kind),
            (0, CleanupFailureKind::Backup)
        );
        assert_eq!((lab.uids("INBOX"), lab.writes()), (vec![1], 1));
    });
}

/// Une sauvegarde qu'une restauration refuserait ne prouve rien, même si chaque message s'y relit encore.
#[test]
fn a_backup_that_would_not_restore_proves_nothing() {
    block_on(async {
        for (file, reread_bytes) in [
            ("meta.sqlite", u64::MAX),
            ("control.sqlite", u64::MAX),
            ("", 0),
        ] {
            let lab = Lab::with(plain(2), |c| {
                c.cleanup.reread_bytes = reread_bytes;
                c.cleanup.max_per_pass = 1;
            })
            .await;
            lab.sync().await;
            let snapshot = lab.backups.path().join("snapshots").join(lab.backup());
            lab.w.live(DAY);
            lab.enable(&months(90)).await;
            let base = snapshot.join("tenants").join(lab.w.tenant.to_string());
            let path = match file {
                "control.sqlite" => snapshot.join(file),
                _ => base.join("meta.sqlite"),
            };
            if file.is_empty() {
                // Une grosse base se lit une fois ; tant que rien n'y bouge, le premier résultat vaut.
                assert_eq!(lab.pass().await.removed, 1);
            }
            // Le dernier octet d'une page que la relecture d'un message ne regarde pas.
            let mut bytes = fs::read(&path).unwrap();
            let at = bytes.len() - 1;
            bytes[at] ^= 0xff;
            fs::write(&path, bytes).unwrap();
            let left = lab.uids("INBOX");
            let run = lab.pass().await;
            assert_eq!(run.removed, 0, "{file}");
            assert_eq!(run.failure.unwrap().kind, CleanupFailureKind::Backup);
            fs::remove_file(&path).unwrap();
            let run = lab.pass().await;
            assert_eq!((run.removed, lab.uids("INBOX")), (0, left), "{file}");
            // La suivante est bonne, même si elle signale l'autre.
            lab.w.clock.advance(60);
            let next = lab.w.engine.backup(&root(), lab.backups.path()).unwrap();
            assert!(next.warnings.len() <= 1, "{:?}", next.warnings);
            assert_eq!(lab.pass().await.removed, 1, "{file}");
        }
    });
}

#[test]
fn it_never_starts_by_itself() {
    block_on(async {
        let lab = Lab::new(plain(3)).await;
        lab.settle().await;
        let status = lab.status();
        assert_eq!((status.rules, status.last_run), (None, None));
        assert_eq!(status.confirmation, ADDRESS);
        assert!(lab.t().run_cleanup(&lab.w.admin, lab.account).is_err());
        assert_eq!(lab.writes(), 0);
        assert_eq!(lab.uids("INBOX").len(), 3);
    });
}

#[test]
fn enabling_asks_for_an_admin_a_preview_a_backup_and_the_address() {
    block_on(async {
        let lab = Lab::new(plain(3)).await;
        let (t, admin, account) = (lab.t(), &lab.w.admin, lab.account);
        lab.settle().await;
        for role in [Role::User, Role::Auditor] {
            let name = format!("{role:?}").to_lowercase();
            let own = if role == Role::User {
                vec![account]
            } else {
                Vec::new()
            };
            let other = user(&lab.w.engine, lab.w.tenant, &name, role, &own);
            let forbidden = |r: Result<()>| assert!(matches!(r, Err(EngineError::Forbidden)));
            forbidden(t.cleanup_status(&other, account).map(drop));
            forbidden(t.preview_cleanup(&other, account, &months(90)).map(drop));
            forbidden(t.enable_cleanup(&other, account, uuid::Uuid::new_v4(), ADDRESS));
            forbidden(t.disable_cleanup(&other, account).map(drop));
            forbidden(t.run_cleanup(&other, account).map(drop));
        }
        let refused = |r: Result<()>, what: &str| match r {
            Err(EngineError::Invalid(why)) => assert!(why.contains(what), "{why}"),
            other => panic!("{other:?}"),
        };
        let enable = |id, address: &str| t.enable_cleanup(admin, account, id, address);
        refused(enable(uuid::Uuid::new_v4(), ADDRESS), "aperçu");
        let preview = lab.preview(&months(90)).await;
        assert_eq!(preview.count, 3);
        refused(enable(preview.id, "bob@example.org"), "adresse");
        refused(enable(preview.id, ""), "adresse");

        // Sans sauvegarde réglée, l'aperçu reste possible, pas l'activation.
        lab.set_destination(false);
        assert_eq!(lab.status().blockers, [CleanupBlocker::NoBackup]);
        assert_eq!(lab.preview(&months(90)).await.waiting.len(), 1);
        let id = lab.status().preview.unwrap().id;
        refused(enable(id, ADDRESS), "sauvegarde");
        lab.set_destination(true);

        // Un aperçu d'hier ne dit plus ce qui partirait.
        lab.w.live(3601);
        refused(enable(id, ADDRESS), "aperçu");
        let preview = lab.preview(&months(90)).await;
        lab.switch(false);
        refused(enable(preview.id, ADDRESS), "instance");
        lab.switch(true);
        enable(preview.id, " Alice@Example.org ").unwrap();
        assert_eq!(lab.status().rules, Some(months(90)));
        // Un aperçu ne sert qu'une fois.
        refused(enable(preview.id, ADDRESS), "aperçu");
        assert_eq!(lab.writes(), 0);

        assert!(t.disable_cleanup(admin, account).unwrap());
        assert!(!t.disable_cleanup(admin, account).unwrap());
        let too_long = months(40_000);
        assert!(t.preview_cleanup(admin, account, &too_long).is_err());

        let enabled = lab.journal("cleanup_enabled").remove(0);
        assert_eq!(enabled["data"]["keep_days"], 90);
        assert_eq!(enabled["data"]["messages"], 3);
        assert_eq!(lab.journal("cleanup_disabled").len(), 1);
    });
}

#[test]
fn a_server_without_uidplus_is_refused() {
    block_on(async {
        let lab = Lab::new(|s| {
            plain(2)(s);
            s.capabilities = Some("IMAP4rev1 AUTH=PLAIN".into());
        })
        .await;
        lab.settle().await;
        let preview = lab.preview(&months(90)).await;
        assert_eq!(preview.state, PreviewState::Failed);
        assert_eq!(preview.failure.unwrap().kind, CleanupFailureKind::NoUidPlus);
        let refused = lab
            .t()
            .enable_cleanup(&lab.w.admin, lab.account, preview.id, ADDRESS);
        assert!(refused.is_err());

        // Il disparaît après l'activation : le passage échoue sans rien ouvrir.
        lab.server
            .with(|s| s.capabilities = Some(CAPABILITIES.into()));
        lab.enable(&months(90)).await;
        lab.server
            .with(|s| s.capabilities = Some("IMAP4rev1 AUTH=PLAIN".into()));
        let run = lab.pass().await;
        assert_eq!(run.failure.unwrap().kind, CleanupFailureKind::NoUidPlus);
        assert_eq!((lab.writes(), lab.uids("INBOX").len()), (0, 2));
        assert!(lab.w.alert_kinds().contains(&AlertKind::CleanupFailed));
    });
}

#[test]
fn traces_are_left_in_the_archive_and_the_journal() {
    block_on(async {
        let lab = Lab::new(|s| {
            plain(3)(s);
            s.put("INBOX", body(4), &ago(1), "");
        })
        .await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        let before = lab.w.contents();
        let run = lab.pass().await;
        assert_eq!((run.removed, run.failure), (3, None));

        let lines = lab.journal("cleanup_removed");
        let data = &lines[0]["data"];
        assert_eq!(
            (lines.len(), data["account"].as_i64()),
            (1, Some(lab.account.0))
        );
        assert_eq!(
            (&data["uid_validity"], &data["recovered"]),
            (&7.into(), &false.into())
        );
        let messages = data["messages"].as_array().unwrap();
        for (n, m) in messages.iter().enumerate() {
            assert_eq!(m["uid"], n + 1);
            assert_eq!(m["hash"], BlobHash::of(&body(n + 1)).to_string());
        }
        assert_eq!(messages.len(), 3);
        assert_eq!(data["folders"].as_array().unwrap().len(), 1);
        let text = lines[0].to_string();
        assert!(
            !text.contains("INBOX") && !text.contains("example.org"),
            "{text}"
        );

        // L'archive garde tout, et dit ce qui n'est plus que chez elle.
        assert_eq!(lab.w.contents(), before);
        let removed = |n: usize| {
            let id = lab.w.find(&format!("\"texte {n}\""))[0];
            let view = lab.t().message(&lab.w.admin, id).unwrap();
            view.instances[0].removed_from_server
        };
        assert!(removed(1).is_some() && removed(3).is_some());
        assert_eq!(removed(4), None);

        // La synchronisation suivante ne s'en étonne pas, et n'archive que le nouveau.
        lab.server.with(|s| s.put("INBOX", body(5), &ago(0), ""));
        let ticket = lab.t().sync_now(&lab.w.admin, lab.archive).unwrap();
        let outcome = ticket.wait().await.unwrap();
        assert_eq!((outcome.failure, outcome.counters.stored), (None, 1));
        assert_eq!(outcome.counters.failed, 0);
        lab.w.drain();
        let folders = lab.t().folders(&lab.w.admin, lab.archive).unwrap();
        assert!(folders.iter().all(|f| f.gone_at.is_none()));
        assert!(removed(1).is_some());
        assert_eq!(lab.w.alert_kinds(), []);
        lab.only_targeted();
    });
}

#[test]
fn many_more_messages_than_shown_wait_for_a_new_answer() {
    block_on(async {
        let lab = Lab::new(plain(1)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        // Quelqu'un verse de vieux mails dans la boîte.
        lab.server.with(|s| {
            for n in 0..101 {
                s.put("INBOX", body(1000 + n), &ago(300), "");
            }
        });
        lab.settle().await;
        let run = lab.pass().await;
        assert_eq!((run.removed, run.remaining), (0, 102));
        assert_eq!(run.failure.unwrap().kind, CleanupFailureKind::Unexpected);
        assert_eq!((lab.uids("INBOX").len(), lab.writes()), (102, 0));
        let held = lab.status().held.unwrap();
        assert_eq!(held.kind, CleanupFailureKind::Unexpected);
        assert!(lab.w.alert_kinds().contains(&AlertKind::CleanupHeld));
        assert!(lab.t().run_cleanup(&lab.w.admin, lab.account).is_err());
        assert_eq!(lab.journal("cleanup_held").len(), 1);

        assert_eq!(lab.enable(&months(90)).await.count, 102);
        assert_eq!(lab.pass().await.removed, 102);
        assert_eq!(lab.journal("cleanup_confirmed").len(), 1);
        assert_eq!(lab.w.alert_kinds(), []);
    });
}

#[test]
fn the_first_inconsistency_stops_and_holds() {
    block_on(async {
        // Renuméroté entre le tri et la suppression.
        let lab = Lab::new(plain(3)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        lab.hook("SELECT", |folders| {
            folders[0].validity = 8;
            Act::Go
        });
        let run = lab.pass().await;
        assert_eq!((run.removed, lab.uids("INBOX").len()), (0, 3));
        assert_eq!(run.failure.unwrap().kind, CleanupFailureKind::Inconsistent);
        assert_eq!(
            lab.status().held.unwrap().kind,
            CleanupFailureKind::Inconsistent
        );
        // Même confirmé de nouveau : ces UID ne sont plus ceux de l'archive.
        lab.server.with(|s| s.hook = None);
        assert_eq!(lab.enable(&months(90)).await.count, 0);
        assert_eq!(lab.pass().await.removed, 0);
        assert_eq!(lab.uids("INBOX").len(), 3);

        // Le serveur efface aussi ce qu'un autre avait marqué : dit, puis retenu.
        let lab = Lab::new(|s| {
            plain(3)(s);
            s.put("INBOX", body(4), &ago(300), "\\Deleted");
        })
        .await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        lab.hook("UID EXPUNGE", |folders| {
            folders[0].messages.remove(&4).unwrap();
            Act::With("* 4 EXPUNGE\r\n".into())
        });
        let run = lab.pass().await;
        assert_eq!(
            (run.removed, run.failure.unwrap().kind),
            (3, CleanupFailureKind::Inconsistent)
        );
        assert!(lab.status().held.is_some());
    });
}

/// Entre le tri et la suppression, quelqu'un d'autre se sert de la boîte.
#[test]
fn what_changes_during_the_pass_is_seen() {
    block_on(async {
        let lab = Lab::new(plain(5)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        lab.hook("SELECT", |folders| {
            let messages = &mut folders[0].messages;
            messages.get_mut(&1).unwrap().flags = "\\Flagged".into();
            messages.get_mut(&2).unwrap().flags = "\\Deleted".into();
            messages.get_mut(&3).unwrap().body.push(b'!');
            messages.remove(&4);
            Act::Go
        });
        let run = lab.pass().await;
        let expected = [("deleted", 1), ("flagged", 1), ("gone", 1), ("size", 1)];
        assert_eq!((run.removed, kept(&run)), (1, expected.to_vec()));
        assert_eq!(lab.uids("INBOX"), [1, 2, 3]);
        assert_eq!(lab.flagged_deleted(), [2]);
    });
}

#[test]
fn a_refusal_from_the_server_leaves_no_flag_behind() {
    block_on(async {
        let lab = Lab::new(|s| {
            plain(3)(s);
            s.put("Autre", body(9), &ago(10), "");
            s.put("Autre", body(10), &ago(200), "");
        })
        .await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        lab.hook("UID EXPUNGE", |_| {
            Act::Instead("NO [NOPERM] interdit".into())
        });
        let run = lab.pass().await;
        // Ce dossier attend, l'autre est nettoyé.
        assert_eq!((run.removed, run.remaining), (1, 3));
        assert_eq!(run.failure.unwrap().kind, CleanupFailureKind::Refused);
        assert_eq!(
            (lab.uids("INBOX").len(), lab.flagged_deleted()),
            (3, vec![])
        );
        assert_eq!(lab.uids("Autre"), [1]);
        assert_eq!(lab.status().held, None);
        // Retenté tel quel au passage suivant.
        assert_eq!(lab.pass().await.removed, 3);
    });
}

/// Chacun de ces gestes, fait alors que les messages sont déjà marqués, arrête tout.
#[test]
fn cutting_it_off_stops_a_running_batch() {
    type Cut = fn(&Lab) -> Box<dyn Fn() + Send>;
    let cuts: [(&str, Cut); 3] = [
        ("instance", |lab| {
            let engine = lab.w.engine.clone();
            Box::new(move || switch(&engine, false))
        }),
        ("compte", |lab| {
            let (t, admin, account) = (lab.t(), lab.w.admin.clone(), lab.account);
            Box::new(move || _ = t.disable_cleanup(&admin, account).unwrap())
        }),
        ("archive en pause", |lab| {
            let (t, admin, archive) = (lab.t(), lab.w.admin.clone(), lab.archive);
            Box::new(move || t.set_archive_paused(&admin, archive, true).unwrap())
        }),
    ];
    block_on(async {
        for (name, cut) in cuts {
            for verb in ["UID SEARCH", "SELECT", "UID STORE"] {
                let lab = Lab::new(plain(3)).await;
                lab.settle().await;
                lab.enable(&months(90)).await;
                let cut = cut(&lab);
                lab.hook(verb, move |_| {
                    cut();
                    Act::Go
                });
                let run = lab.pass().await;
                assert_eq!(
                    (run.removed, lab.uids("INBOX").len()),
                    (0, 3),
                    "{name} {verb}"
                );
                assert_eq!(lab.flagged_deleted(), [0; 0], "{name} {verb}");
                let commands = lab.server.commands();
                assert!(
                    !commands.iter().any(|c| c.contains("EXPUNGE")),
                    "{name} {verb}"
                );
                assert!(!lab.w.alert_kinds().contains(&AlertKind::CleanupFailed));
            }
        }
    });
}

#[test]
fn a_paused_archive_or_a_switched_off_instance_cleans_nothing() {
    block_on(async {
        let lab = Lab::new(plain(2)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        let run = || lab.t().run_cleanup(&lab.w.admin, lab.account);
        lab.switch(false);
        assert_eq!(lab.status().blockers, [CleanupBlocker::Disabled]);
        assert!(run().is_err());
        lab.switch(true);
        let pause = |p| lab.t().set_archive_paused(&lab.w.admin, lab.archive, p);
        pause(true).unwrap();
        assert_eq!(lab.status().blockers, [CleanupBlocker::NoArchive]);
        assert!(run().is_err());

        // Une seconde archive active ne suffit pas : celle en pause suit aussi ce dossier.
        lab.t()
            .create_archive(&lab.w.admin, lab.account, &named("II"))
            .unwrap();
        let done = lab.pass().await;
        assert_eq!((done.removed, kept(&done)), (0, vec![("paused", 2)]));
        pause(false).unwrap();
        // Et la seconde n'a encore rien archivé.
        let done = lab.pass().await;
        assert_eq!((done.removed, kept(&done)), (0, vec![("not_archived", 2)]));
        assert_eq!(lab.writes(), 0);
    });
}

#[test]
fn never_two_passes_on_one_account() {
    block_on(async {
        let lab = Lab::new(plain(3)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        let run = || lab.t().run_cleanup(&lab.w.admin, lab.account);
        let first = run().unwrap();
        assert!(lab.status().running);
        assert!(matches!(run(), Err(EngineError::CleanupRunning)));
        let preview = lab
            .t()
            .preview_cleanup(&lab.w.admin, lab.account, &months(0));
        assert!(matches!(preview, Err(EngineError::CleanupRunning)));
        first.wait().await;
        assert!(!lab.status().running);
        assert_eq!(lab.status().last_run.unwrap().removed, 3);
        let expunges = lab.server.commands();
        let expunges = expunges.iter().filter(|c| c.contains("EXPUNGE")).count();
        assert_eq!(expunges, 1);
    });
}

/// Un arrêt à chaque étape, puis un redémarrage : aucun drapeau oublié, et la base dit vrai.
#[test]
fn a_crash_at_any_step_is_made_good() {
    block_on(async {
        for point in ["cleanup.planned", "cleanup.deleted"] {
            let lab = Lab::with(plain(3), |c| {
                c.faults = Faults::new(move |p| {
                    if p == point {
                        Fault::Crash
                    } else {
                        Fault::None
                    }
                });
            })
            .await;
            lab.settle().await;
            lab.enable(&months(90)).await;
            let ticket = lab.t().run_cleanup(&lab.w.admin, lab.account).unwrap();
            ticket.wait().await;
            let gone = point == "cleanup.deleted";
            assert_eq!(lab.uids("INBOX").len(), if gone { 0 } else { 3 }, "{point}");

            let lab = lab.reopen(|_| {});
            let run = lab.status().last_run.unwrap();
            assert_eq!(run.failure.unwrap().kind, CleanupFailureKind::Stopped);
            let run = lab.pass().await;
            assert_eq!((run.removed, run.failure), (3, None), "{point}");
            let lines = lab.journal("cleanup_removed");
            assert_eq!(lines.len(), 1, "{point}");
            assert_eq!(lines[0]["data"]["recovered"], gone, "{point}");
            assert_eq!(lab.uids("INBOX"), [0; 0]);
        }
    });
}

/// Le serveur disparaît une fois les messages marqués, et ne revient qu'après un redémarrage.
#[test]
fn flags_left_by_a_lost_server_are_taken_back_first() {
    block_on(async {
        let lab = Lab::new(plain(3)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        let mut cut = false;
        lab.server.with(|s| {
            s.hook = Some(Box::new(move |_, command| {
                let act = if cut {
                    Act::CutBefore
                } else if command.starts_with("UID STORE") {
                    Act::CutAfter
                } else {
                    Act::Go
                };
                cut |= command.starts_with("UID STORE");
                act
            }));
        });
        let run = lab.pass().await;
        assert_eq!(
            (run.removed, run.failure.unwrap().kind),
            (0, CleanupFailureKind::Connection)
        );
        assert_eq!(lab.flagged_deleted(), [1, 2, 3]);
        // Pas une incohérence : rien à confirmer. Mais supprimer l'archive perdrait peut-être tout.
        assert_eq!(lab.status().held, None);
        let copies = lab.t().archive_only_copies(&lab.w.admin, lab.archive);
        assert_eq!(copies.unwrap(), 3);

        // Coupé par la personne entre-temps : nos drapeaux partent quand même.
        lab.t().disable_cleanup(&lab.w.admin, lab.account).unwrap();
        lab.server.with(|s| s.hook = None);
        let lab = lab.reopen(|c| c.scheduler_tick = Some(Duration::from_millis(20)));
        lab.w.live(400);
        lab.w.engine.start().unwrap();
        for _ in 0..500 {
            if lab.flagged_deleted().is_empty() && !lab.status().running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            (lab.flagged_deleted(), lab.uids("INBOX").len()),
            (vec![], 3)
        );
        let copies = lab.t().archive_only_copies(&lab.w.admin, lab.archive);
        assert_eq!(copies.unwrap(), 0);
        lab.w.engine.shutdown().await;
        let expunge = lab.server.commands();
        assert!(!expunge.iter().any(|c| c.contains("EXPUNGE")));
    });
}

#[test]
fn a_folder_lost_with_our_flags_is_told() {
    block_on(async {
        let lab = Lab::new(plain(3)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        lab.hook("UID STORE", |_| Act::CutAfter);
        // La première reconnexion trouve le dossier renuméroté.
        lab.server.with(|s| {
            let mut first = s.hook.take().unwrap();
            let mut stored = false;
            s.hook = Some(Box::new(move |folders, command| {
                if stored && command.starts_with("LIST") {
                    folders[0].validity = 9;
                }
                stored |= command.starts_with("UID STORE");
                first(folders, command)
            }));
        });
        let run = lab.pass().await;
        assert_eq!(run.failure.unwrap().kind, CleanupFailureKind::Inconsistent);
        assert!(lab.status().held.unwrap().message.contains("marqués"));
        assert_eq!(lab.journal("cleanup_unknown").len(), 1);
        // Personne ne peut dire s'ils y sont encore : l'archive compte comme leur seule copie.
        let copies = lab.t().archive_only_copies(&lab.w.admin, lab.archive);
        assert_eq!(copies.unwrap(), 3);
    });
}

#[test]
fn a_pass_is_capped_and_starts_with_the_oldest() {
    block_on(async {
        let tight = |c: &mut EngineConfig| {
            c.cleanup.max_per_pass = 3;
            c.cleanup.batch = 2;
        };
        let lab = Lab::with(
            |s| {
                // Le plus vieux n'est pas le premier arrivé.
                for (n, days) in [(1, 100), (2, 300), (3, 200), (4, 400), (5, 150)] {
                    s.put("INBOX", body(n), &ago(days), "");
                }
            },
            tight,
        )
        .await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        let run = lab.pass().await;
        assert_eq!((run.removed, run.remaining), (3, 2));
        assert_eq!(lab.uids("INBOX"), [1, 5]);
        assert_eq!(lab.pass().await.removed, 2);

        // Ce qui ne passe pas l'examen ne prend pas la place des suivants à chaque fois.
        let lab = Lab::with(
            |s| {
                for n in 1..=5 {
                    let text = String::from_utf8(body(n)).unwrap();
                    let text = if n < 5 {
                        text.replace("Message-ID:", "X-ID:")
                    } else {
                        text
                    };
                    s.put("INBOX", text, &ago(300 - n as i64), "");
                }
            },
            tight,
        )
        .await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        assert_eq!(lab.pass().await.removed, 0);
        let run = lab.pass().await;
        assert_eq!((run.removed, kept(&run)), (1, vec![("message_id", 4)]));
    });
}

#[test]
fn only_a_sound_clock_can_make_a_message_old() {
    block_on(async {
        let lab = Lab::new(|s| {
            s.put("INBOX", body(1), &ago(10), "");
        })
        .await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        // L'horloge du serveur saute de cent jours : le message n'en est pas plus vieux.
        lab.w.clock.jump(100 * DAY);
        assert!(lab.status().blockers.contains(&CleanupBlocker::Clock));
        assert!(lab.t().run_cleanup(&lab.w.admin, lab.account).is_err());
        assert!(
            lab.t()
                .preview_cleanup(&lab.w.admin, lab.account, &months(1))
                .is_err()
        );
        assert_eq!((lab.uids("INBOX"), lab.writes()), (vec![1], 0));
    });
}

#[test]
fn the_date_header_never_counts() {
    block_on(async {
        let lab = Lab::new(|s| {
            let text = String::from_utf8(body(1)).unwrap();
            let start = text.find("Date:").unwrap();
            let end = start + text[start..].find("\r\n").unwrap();
            let old = "Date: Mon, 1 Jan 2001 00:00:00 +0000";
            let text = format!("{}{old}{}", &text[..start], &text[end..]);
            s.put("INBOX", text, &ago(5), "");
        })
        .await;
        lab.settle().await;
        assert_eq!(lab.enable(&months(90)).await.count, 0);
        assert_eq!(kept(&lab.pass().await), [("recent", 1)]);
        assert_eq!(lab.uids("INBOX"), [1]);
    });
}

#[test]
fn another_mailbox_needs_a_new_confirmation() {
    block_on(async {
        let lab = Lab::new(plain(2)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        let (t, admin) = (lab.t(), &lab.w.admin);
        let mut settings = t.account(admin, lab.account).unwrap().settings;
        settings.name = "Autre nom".into();
        t.update_account(admin, lab.account, &settings, None)
            .unwrap();
        assert_eq!(lab.status().held, None);
        settings.server.as_mut().unwrap().username = "bob".into();
        let password = Secret::new(server::PASSWORD.to_owned());
        t.update_account(admin, lab.account, &settings, Some(&password))
            .unwrap();
        let held = lab.status().held.unwrap();
        assert_eq!(held.kind, CleanupFailureKind::AccountChanged);
        assert!(t.run_cleanup(admin, lab.account).is_err());
    });
}

#[test]
fn deleting_the_only_copy_asks_twice() {
    block_on(async {
        let lab = Lab::new(plain(3)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        lab.pass().await;
        let (t, admin) = (lab.t(), &lab.w.admin);
        let asks = |r: Result<()>| assert!(matches!(r, Err(EngineError::OnlyCopies(3))), "{r:?}");
        let years = |years| RetentionPolicy {
            years,
            fiscal_end_month: 12,
        };
        // Allonger ne demande rien.
        t.set_retention_policy(admin, years(10)).unwrap();
        asks(t.set_retention_policy(admin, years(0)));
        asks(t.set_retention_policy_confirmed(admin, years(0), 2));
        t.set_retention_policy_confirmed(admin, years(0), 3)
            .unwrap();

        assert_eq!(t.archive_only_copies(admin, lab.archive).unwrap(), 3);
        assert_eq!(t.account_only_copies(admin, lab.account).unwrap(), 3);
        asks(t.delete_archive(admin, lab.archive));
        asks(t.delete_account(admin, lab.account));
        assert_eq!(t.tenant_deletion_check(&root()).unwrap().only_copies, 3);
        asks(lab.w.engine.delete_tenant(&root(), lab.w.tenant));
        // Rien n'a bougé, et aucune tâche ratée ne traîne.
        assert_eq!(lab.w.contents()[&lab.archive].len(), 3);
        assert!(t.jobs(admin, None, 10).unwrap().is_empty());

        t.delete_archive_confirmed(admin, lab.archive, 3).unwrap();
        let line = lab.journal("deletion_requested").remove(0);
        assert_eq!(line["data"]["only_copies"], 3);
        // Il ne reste rien à perdre.
        lab.w.engine.delete_tenant(&root(), lab.w.tenant).unwrap();
    });
}

/// La preuve lue au départ n'est plus la dernière sauvegarde : dans le doute rien ne part, et le passage
/// suivant fait le travail.
#[test]
fn a_backup_finishing_during_a_pass_only_postpones_it() {
    block_on(async {
        let lab = Lab::new(plain(2)).await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        let (engine, to) = (lab.w.engine.clone(), lab.backups.path().to_owned());
        lab.hook("SELECT", move |_| {
            engine.backup(&root(), &to).unwrap();
            Act::Go
        });
        let run = lab.pass().await;
        assert_eq!(run.removed, 0, "{run:?}");
        assert_eq!(run.kept["not_backed_up"], 2, "{run:?}");
        assert_eq!(lab.uids("INBOX").len(), 2);
        assert_eq!(lab.pass().await.removed, 2);
    });
}

#[test]
fn the_scheduler_runs_it_when_due() {
    block_on(async {
        let lab = Lab::with(plain(2), |c| {
            c.scheduler_tick = Some(Duration::from_millis(20));
        })
        .await;
        lab.settle().await;
        lab.enable(&months(90)).await;
        // Sans l'entretien : sa sauvegarde, finie au milieu du passage, le reporterait (essai précédent).
        let mut settings = lab.w.engine.maintenance_settings(&root()).unwrap();
        settings.enabled = false;
        lab.w
            .engine
            .set_maintenance_settings(&root(), settings)
            .unwrap();
        lab.w.engine.start().unwrap();
        let until = async |n: usize| {
            for _ in 0..500 {
                let runs = lab.t().cleanup_runs(&lab.w.admin, lab.account, 10).unwrap();
                if runs.iter().filter(|r| r.finished_at.is_some()).count() == n {
                    return runs;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("passage {n} jamais fait");
        };
        let first = until(1).await.remove(0);
        assert_eq!(first.removed, 2, "{first:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        until(1).await;
        lab.w.clock.advance(3600);
        until(2).await;
        lab.w.engine.shutdown().await;
    });
}

/// Archiver, sauvegarder, nettoyer, détruire l'instance, restaurer : tout est là, à l'octet près.
#[test]
fn everything_removed_comes_back_from_the_backup() {
    block_on(async {
        let lab = Lab::new(|s| {
            plain(40)(s);
            s.put("Envoy&AOk-s", body(90), &ago(200), "");
        })
        .await;
        lab.sync().await;
        let first = lab.backup();
        lab.w.live(DAY);
        lab.enable(&months(0)).await;
        assert_eq!(lab.pass().await.removed, 41);
        assert_eq!(
            (lab.uids("INBOX").len(), lab.uids("Envoy&AOk-s").len()),
            (0, 0)
        );
        // Ce qui arrive après la sauvegarde n'est pas supprimé : l'instance peut brûler maintenant.
        lab.server.with(|s| s.put("INBOX", body(91), &ago(150), ""));
        lab.sync().await;
        lab.w.live(2 * DAY);
        assert_eq!(kept(&lab.pass().await), [("not_backed_up", 1)]);

        lab.backup();
        let key = lab.w.engine.control().export_master_key(&root()).unwrap();
        let key = || MasterKeySource::Value(Secret::new(key.expose().to_owned()));
        let (tenant, account, archive) = (lab.w.tenant, lab.account, lab.archive);
        let (clock, lost) = (lab.w.clock.clone(), lab.w.dir.path().to_owned());
        let Lab {
            w, server, backups, ..
        } = lab;
        drop(w);
        assert!(!lost.exists());
        let removed = || (1..=40).chain([90]);
        let check = |snapshot: Option<&str>, expected: Vec<usize>| {
            let target = tempfile::tempdir().unwrap();
            restore_backup(&root(), backups.path(), snapshot, target.path(), key()).unwrap();
            let engine = Engine::open(target.path(), key(), config(&clock)).unwrap();
            let admin = login(&engine, "admin-client");
            let t = engine.tenant(&admin, tenant).unwrap();
            let mut found = BTreeSet::new();
            for hashes in contents(&t, &admin).into_values() {
                found.extend(hashes.into_iter().map(|(_, hash)| hash));
            }
            let expected = expected.into_iter().map(|n| BlobHash::of(&body(n)));
            assert_eq!(found, expected.collect());
            let copies = t.archive_only_copies(&admin, archive).unwrap();
            (t.cleanup_status(&admin, account).unwrap(), copies)
        };
        // Celle d'avant l'activation : tout y est, et rien ne se nettoie.
        let (status, _) = check(Some(&first), removed().collect());
        assert_eq!(status.rules, None);
        // Celle d'après : suspendu, et chaque message compte peut-être comme une dernière copie.
        let (status, copies) = check(None, removed().chain([91]).collect());
        assert_eq!(status.held.unwrap().kind, CleanupFailureKind::Restored);
        assert_eq!(copies, 42);
        assert_eq!(server.with(|s| s.uids("INBOX")), [41]);
    });
}
