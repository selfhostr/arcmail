use super::*;
use crate::keys::crash;
use std::sync::atomic::Ordering;

#[test]
fn key_file_is_created_private_and_reused() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "Dupont SA").unwrap();
    let key = *c.tenant_key(t).unwrap().expose();
    for name in ["master.key", "control.sqlite", "control.sqlite-wal"] {
        let meta = std::fs::metadata(env.dir.path().join(name)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600, "{name}");
    }
    drop(c);
    assert_eq!(env.open().tenant_key(t).unwrap().expose(), &key);
}

#[test]
fn every_tenant_has_its_own_key() {
    let env = Env::new();
    let c = env.open();
    let a = c.create_tenant(&op(), "a").unwrap();
    let b = c.create_tenant(&op(), "b").unwrap();
    assert_ne!(
        c.tenant_key(a).unwrap().expose(),
        c.tenant_key(b).unwrap().expose()
    );
}

#[test]
fn missing_key_with_existing_database_is_refused_and_not_regenerated() {
    let env = Env::new();
    drop(env.open());
    let path = env.dir.path().join("master.key");
    std::fs::remove_file(&path).unwrap();
    let err = env.try_open(env.source()).unwrap_err();
    assert!(matches!(err, ControlError::MasterKeyMissing(_)), "{err}");
    assert!(!path.exists());
}

#[test]
fn wrong_or_damaged_key_is_refused() {
    let env = Env::new();
    drop(env.open());
    let other = MasterKey::generate().unwrap().to_recovery_text();
    let err = env.try_open(MasterKeySource::Value(other.clone()));
    assert!(matches!(err, Err(ControlError::WrongMasterKey)));

    let path = env.dir.path().join("master.key");
    std::fs::write(&path, other.expose()).unwrap();
    let err = env.try_open(env.source());
    assert!(matches!(err, Err(ControlError::WrongMasterKey)));

    std::fs::write(&path, "n'importe quoi").unwrap();
    let err = env.try_open(env.source());
    assert!(matches!(err, Err(ControlError::InvalidMasterKey(_))));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "n'importe quoi");
}

#[test]
fn lost_control_database_is_not_silently_recreated() {
    let env = Env::new();
    std::fs::create_dir_all(env.dir.path().join("tenants/abc")).unwrap();
    let err = env.try_open(env.source()).unwrap_err();
    assert!(matches!(err, ControlError::ControlDatabaseLost(_)), "{err}");
    assert!(!env.dir.path().join("master.key").exists());
}

#[test]
fn provided_key_and_secret_file() {
    let env = Env::new();
    let key = MasterKey::generate().unwrap().to_recovery_text();
    let secret = env.dir.path().join("secret");
    let missing = env.try_open(MasterKeySource::SecretFile(secret.clone()));
    assert!(matches!(missing, Err(ControlError::MasterKeyMissing(_))));
    assert!(!secret.exists());
    drop(env.try_open(MasterKeySource::Value(key.clone())).unwrap());
    std::fs::write(&secret, format!("{}\n", key.expose())).unwrap();
    env.try_open(MasterKeySource::SecretFile(secret)).unwrap();
    assert!(!env.dir.path().join("master.key").exists());
}

#[test]
fn source_from_environment() {
    let dir = std::path::Path::new("/d");
    let pick = |pairs: &[(&str, &str)]| {
        let source = MasterKeySource::from_vars(dir, |name| {
            pairs
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        });
        format!("{source:?}")
    };
    assert_eq!(pick(&[]), "ManagedFile(/d/master.key)");
    assert_eq!(
        pick(&[("ARCMAIL_MASTER_KEY", " ")]),
        "ManagedFile(/d/master.key)"
    );
    assert_eq!(pick(&[("ARCMAIL_MASTER_KEY_FILE", "/s")]), "SecretFile(/s)");
    assert_eq!(pick(&[("ARCMAIL_MASTER_KEY", "topsecret")]), "Value(***)");
}

#[test]
fn recovery_text_round_trip_and_typos() {
    let key = MasterKey::generate().unwrap();
    let text = key.to_recovery_text();
    let text = text.expose();
    assert_eq!(text.len(), 7 + 15 * 5);
    let back = MasterKey::from_recovery_text(text).unwrap();
    assert_eq!(back.fingerprint(), key.fingerprint());
    // Recopie à la main : minuscules, espaces, O pour 0, l pour 1.
    let sloppy = text[8..]
        .to_lowercase()
        .replace('-', "  ")
        .replace('0', "o");
    let sloppy = format!("arckey1 {}", sloppy.replace('1', "l"));
    let back = MasterKey::from_recovery_text(&sloppy).unwrap();
    assert_eq!(back.fingerprint(), key.fingerprint());

    for (i, c) in text.char_indices().skip(8).filter(|(_, c)| *c != '-') {
        for other in "0123456789ABCDEFGHJKMNPQRSTVWXYZ".chars() {
            if other == c {
                continue;
            }
            let mut typo = text.to_string();
            typo.replace_range(i..=i, &other.to_string());
            assert!(MasterKey::from_recovery_text(&typo).is_err(), "{i} {other}");
        }
    }
    let longer = format!("{text}0");
    for bad in ["", "ARCKEY1", &text[..text.len() - 1], &longer, &text[1..]] {
        assert!(MasterKey::from_recovery_text(bad).is_err());
    }
}

#[test]
fn exported_key_restores_access() {
    let env = Env::new();
    let c = env.open();
    let text = c.export_master_key(&op()).unwrap();
    drop(c);
    std::fs::remove_file(env.dir.path().join("master.key")).unwrap();
    env.try_open(MasterKeySource::Value(text)).unwrap();
}

#[test]
fn wrapped_key_cannot_move_between_tenants() {
    let env = Env::new();
    let c = env.open();
    let a = c.create_tenant(&op(), "a").unwrap();
    let b = c.create_tenant(&op(), "b").unwrap();
    env.raw()
        .execute(
            "UPDATE tenants SET wrapped_key = (SELECT wrapped_key FROM tenants WHERE id = ?1)
             WHERE id = ?2",
            [a.to_string(), b.to_string()],
        )
        .unwrap();
    c.tenant_key(a).unwrap();
    assert!(matches!(c.tenant_key(b), Err(ControlError::Decrypt)));
    // Une clé illisible fait échouer toute la rotation, sans rien changer.
    assert!(matches!(
        c.rotate_master_key(&op(), |_| {}),
        Err(ControlError::Decrypt)
    ));
    drop(c);
    env.open().tenant_key(a).unwrap();
}

#[test]
fn altered_database_is_refused() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let alter = |sql: &str| env.raw().execute(sql, []).unwrap();
    alter("UPDATE tenants SET wrapped_key = x'00'");
    assert!(matches!(c.tenant_key(t), Err(ControlError::Decrypt)));
    drop(c);

    alter("UPDATE meta SET value = x'0102' WHERE name = 'instance_key'");
    let err = env.try_open(env.source());
    assert!(matches!(err, Err(ControlError::Corrupt(_))));

    alter("DELETE FROM meta WHERE name = 'master_fingerprint'");
    let err = env.try_open(env.source());
    assert!(matches!(err, Err(ControlError::Corrupt(_))));
}

#[test]
fn garbage_file_is_an_error() {
    let env = Env::new();
    std::fs::write(env.dir.path().join("control.sqlite"), vec![0x5a; 8192]).unwrap();
    assert!(matches!(
        env.try_open(env.source()),
        Err(ControlError::Database(_))
    ));
}

#[test]
fn newer_database_is_refused() {
    let env = Env::new();
    drop(env.open());
    env.raw()
        .execute("INSERT INTO schema_migrations VALUES (99, 0)", [])
        .unwrap();
    assert!(matches!(
        env.try_open(env.source()),
        Err(ControlError::DatabaseTooNew { found: 99, .. })
    ));
}

#[test]
fn secrets_are_bound_to_scope_and_object() {
    let env = Env::new();
    let c = env.open();
    let a = SecretScope::Tenant(c.create_tenant(&op(), "a").unwrap());
    let b = SecretScope::Tenant(c.create_tenant(&op(), "b").unwrap());
    for scope in [a, SecretScope::Instance] {
        let sealed = c.encrypt_secret(scope, "account:1", b"imap-pass").unwrap();
        assert!(!sealed.windows(9).any(|w| w == b"imap-pass"));
        let plain = c.decrypt_secret(scope, "account:1", &sealed).unwrap();
        assert_eq!(*plain, b"imap-pass");
        for (s, o) in [(scope, "account:2"), (b, "account:1")] {
            assert!(matches!(
                c.decrypt_secret(s, o, &sealed),
                Err(ControlError::Decrypt)
            ));
        }
        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        for bad in [&tampered[..], &sealed[..10], &[]] {
            assert!(c.decrypt_secret(scope, "account:1", bad).is_err());
        }
    }
}

#[test]
fn rotation_keeps_tenant_keys_and_secrets() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let scope = SecretScope::Tenant(t);
    let key = *c.tenant_key(t).unwrap().expose();
    let sealed = c.encrypt_secret(scope, "o", b"s").unwrap();
    c.set_secret_setting(&op(), SecretSetting::TimestampPassword, Some("tsa"))
        .unwrap();
    let old = c.export_master_key(&op()).unwrap();

    c.rotate_master_key(&op(), |_| {}).unwrap();

    assert_eq!(c.tenant_key(t).unwrap().expose(), &key);
    drop(c);
    let c = env.open();
    assert_eq!(c.tenant_key(t).unwrap().expose(), &key);
    assert_eq!(*c.decrypt_secret(scope, "o", &sealed).unwrap(), b"s");
    let tsa = c.secret_setting(SecretSetting::TimestampPassword).unwrap();
    assert_eq!(tsa.unwrap().expose(), "tsa");
    assert!(matches!(
        env.try_open(MasterKeySource::Value(old)),
        Err(ControlError::WrongMasterKey)
    ));
}

#[test]
fn crash_during_rotation_is_recovered() {
    for point in [
        crash::AFTER_NEXT_FILE,
        crash::BEFORE_COMMIT,
        crash::AFTER_COMMIT,
    ] {
        let env = Env::new();
        let c = env.open();
        let t = c.create_tenant(&op(), "a").unwrap();
        let key = *c.tenant_key(t).unwrap().expose();
        c.crash_at.store(point, Ordering::SeqCst);
        c.rotate_master_key(&op(), |_| {}).unwrap_err();
        assert!(env.dir.path().join("master.key.next").exists(), "{point}");
        drop(c);
        let c = env.open();
        assert_eq!(c.tenant_key(t).unwrap().expose(), &key, "{point}");
        assert!(!env.dir.path().join("master.key.next").exists(), "{point}");
        c.rotate_master_key(&op(), |_| {}).unwrap();
        assert_eq!(c.tenant_key(t).unwrap().expose(), &key);
    }
}

#[test]
fn running_instance_finishes_an_interrupted_rotation() {
    let env = Env::new();
    let server = env.open();
    let cli = env.open();
    cli.crash_at.store(crash::AFTER_COMMIT, Ordering::SeqCst);
    cli.rotate_master_key(&op(), |_| {}).unwrap_err();
    let t = server.create_tenant(&op(), "a").unwrap();
    assert!(!env.dir.path().join("master.key.next").exists());
    env.open().tenant_key(t).unwrap();
}

#[test]
fn other_instance_follows_a_rotation() {
    let env = Env::new();
    let server = env.open();
    let cli = env.open();
    cli.rotate_master_key(&op(), |_| {}).unwrap();
    let t = server.create_tenant(&op(), "a").unwrap();
    env.open().tenant_key(t).unwrap();
}

#[test]
fn external_key_rotation() {
    let env = Env::new();
    let old = MasterKey::generate().unwrap().to_recovery_text();
    let c = env.try_open(MasterKeySource::Value(old.clone())).unwrap();
    let stale = env.try_open(MasterKeySource::Value(old.clone())).unwrap();
    let t = c.create_tenant(&op(), "a").unwrap();
    assert!(matches!(
        c.rotate_master_key(&op(), |_| {}),
        Err(ControlError::ExternalMasterKey)
    ));
    let new = MasterKey::generate().unwrap();
    c.rotate_master_key_to(&op(), &new, |_| {}).unwrap();
    c.tenant_key(t).unwrap();
    // Un processus resté sur l'ancienne clé ne doit rien écrire avec.
    assert!(matches!(
        stale.create_tenant(&op(), "b"),
        Err(ControlError::WrongMasterKey)
    ));
    assert!(env.try_open(MasterKeySource::Value(old)).is_err());
    env.try_open(MasterKeySource::Value(new.to_recovery_text()))
        .unwrap()
        .tenant_key(t)
        .unwrap();
}

/// Une fois la clé changée, l'effacement des restes peut échouer (disque plein) : la nouvelle est montrée,
/// rien ne passe pour un échec, et la base s'ouvre.
#[test]
fn a_failed_purge_neither_hides_the_new_key_nor_blocks_the_opening() {
    let env = Env::new();
    let c = env.open();
    c.crash_at.store(crash::PURGE, Ordering::SeqCst);
    let mut shown = None;
    let left = c
        .rotate_master_key(&op(), |key| shown = Some(key.clone()))
        .unwrap();
    assert_eq!(left.len(), 1, "{left:?}");
    let shown = shown.unwrap();
    assert_eq!(shown.expose(), c.export_master_key(&op()).unwrap().expose());
    assert!(c.purge_if_pending().is_ok());
    let kept = |c: &Control| crate::keys::meta_get(&c.conn(), "purge_pending").unwrap();
    assert!(kept(&c).is_some());
    drop(c);
    assert!(kept(&env.open()).is_none(), "refait à l'ouverture");
}

/// Un fichier de clé qui ne se remplace pas : refusé avant de rien changer, marche à suivre comprise.
#[test]
fn a_key_file_that_cannot_be_replaced_stops_the_rotation_first() {
    let env = Env::new();
    let c = env.open();
    let old = c.export_master_key(&op()).unwrap();
    let path = env.dir.path().join("master.key");
    let elsewhere = env.dir.path().join("ailleurs");
    std::fs::rename(&path, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    let refused = c.rotate_master_key(&op(), |_| panic!("rien à montrer"));
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("ARCMAIL_MASTER_KEY_FILE"), "{refused}");
    // Un dossier à cette place refuse le renommage, comme un point de montage.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let refused = c.rotate_master_key(&op(), |_| panic!("rien à montrer"));
    assert!(matches!(
        refused,
        Err(ControlError::KeyFileNotReplaceable { .. })
    ));
    assert_eq!(c.export_master_key(&op()).unwrap().expose(), old.expose());
    assert!(!env.dir.path().join("master.key.next").exists());
    assert!(!env.dir.path().join("master.key.essai").exists());
    env.try_open(MasterKeySource::Value(old)).unwrap();
}

/// Une version d'avant a pu laisser la nouvelle clé à côté d'un fichier qu'on ne remplace pas.
#[test]
fn a_key_left_beside_its_place_still_opens() {
    let env = Env::new();
    let c = env.open();
    c.crash_at.store(crash::AFTER_COMMIT, Ordering::SeqCst);
    c.rotate_master_key(&op(), |_| {}).unwrap_err();
    drop(c);
    let path = env.dir.path().join("master.key");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(path.join("monté")).unwrap();
    let source = MasterKeySource::ManagedFile(path);
    env.try_open(source).unwrap();
    assert!(env.dir.path().join("master.key.next").exists());
}

fn files_contain(env: &Env, needle: &[u8]) -> bool {
    std::fs::read_dir(env.dir.path())
        .unwrap()
        .map(|e| std::fs::read(e.unwrap().path()).unwrap())
        .any(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
}

#[test]
fn deleted_tenant_key_is_gone_from_the_files() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let keep = c.create_tenant(&op(), "b").unwrap();
    let wrapped: Vec<u8> = env
        .raw()
        .query_row(
            "SELECT wrapped_key FROM tenants WHERE id = ?1",
            [t.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    // Le chiffré seul, sans format ni nonce : ce qui permettrait de retrouver la clé.
    let needle = &wrapped[25..];
    assert!(files_contain(&env, needle));

    assert!(matches!(
        c.delete_tenant(&op(), t, DeleteConfirmation::default()),
        Err(ControlError::RetentionNotChecked)
    ));
    c.tenant_key(t).unwrap();

    let done = c.delete_tenant(&op(), t, CONFIRMED).unwrap();
    assert!(done.remnants_purged);
    assert!(!files_contain(&env, needle));
    assert!(matches!(c.tenant_key(t), Err(ControlError::TenantDeleted)));
    c.tenant_key(keep).unwrap();
    let listed = c.list_tenants(&op()).unwrap();
    assert!(listed.iter().any(|i| i.id == t && i.deleted_at.is_some()));
}

#[test]
fn blocked_purge_is_reported_and_retried() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let reader = env.raw();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader
        .query_row("SELECT COUNT(*) FROM tenants", [], |r| r.get(0))
        .unwrap();
    // Sinon le test attend le délai de verrou complet.
    c.conn()
        .busy_timeout(std::time::Duration::from_millis(50))
        .unwrap();
    let done = c.delete_tenant(&op(), t, CONFIRMED).unwrap();
    assert!(!done.remnants_purged);
    reader.execute_batch("ROLLBACK").unwrap();
    assert!(c.purge_remnants().unwrap());
}

#[test]
fn debug_output_hides_secrets() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let key = c.tenant_key(t).unwrap();
    assert_eq!(format!("{key:?}"), "SecretKey(***)");
    let text = c.export_master_key(&op()).unwrap();
    assert_eq!(format!("{text:?}"), "Secret(***)");
    let master = MasterKey::from_recovery_text(text.expose()).unwrap();
    assert_eq!(format!("{master:?}"), "MasterKey(SecretKey(***))");
}

/// La copie d'avant migration garde les clés des clients : elle ne survit ni à la suppression d'un
/// client, ni à un changement de clé maître.
#[test]
fn the_migration_copy_leaves_with_a_tenant_or_a_master_key() {
    let env = Env::new();
    let control = env.open();
    let tenant = control.create_tenant(&op(), "parti").unwrap();
    let database = env.dir.path().join("control.sqlite");
    let copy = arcmail_meta::premigration::copy_path(&database);
    std::fs::write(&copy, "clés").unwrap();
    control.delete_tenant(&op(), tenant, CONFIRMED).unwrap();
    assert!(!copy.exists());
    std::fs::write(&copy, "clés").unwrap();
    control.rotate_master_key(&op(), |_| {}).unwrap();
    assert!(!copy.exists());
}
