use super::*;
use crate::totp::code_at;
use std::sync::Barrier;

const SOURCE: &str = "10.0.0.1";

struct Enrolled {
    env: Env,
    c: Control,
    user: UserId,
    access: Access,
    secret: String,
    codes: Vec<String>,
}

impl Enrolled {
    /// Le code de l'application, `drift` secondes à côté de l'horloge du serveur.
    fn code(&self, drift: i64) -> String {
        code_at(&self.secret, self.env.time.load(Ordering::SeqCst) + drift)
    }

    /// Passe au pas suivant : un code déjà accepté ne resserre pas.
    fn next_code(&self) -> String {
        self.env.advance(30);
        self.code(0)
    }

    fn challenge(&self, port: SessionPort) -> String {
        challenge(&self.c, "anne", port, ChallengeStep::Code)
    }

    fn verify(&self, challenge: &str, code: &str) -> Result<Session> {
        self.c
            .verify_second_factor(challenge, code, SOURCE, SessionPort::Admin)
    }
}

fn challenge(c: &Control, login: &str, port: SessionPort, expected: ChallengeStep) -> String {
    match c.sign_in(login, PASSWORD, SOURCE, port).unwrap() {
        SignIn::Challenge(challenge) => {
            assert_eq!(challenge.step, expected);
            challenge.secret.expose().to_owned()
        }
        SignIn::Session(_) => panic!("session ouverte sans seconde étape"),
    }
}

fn enroll(env: &Env, c: &Control, access: &Access, bearer: &str) -> (String, Vec<String>) {
    let enrollment = c.begin_second_factor(access, PASSWORD).unwrap();
    let secret = enrollment.secret.expose().to_owned();
    let code = code_at(&secret, env.time.load(Ordering::SeqCst));
    let codes = c.activate_second_factor(access, bearer, &code).unwrap();
    let codes = codes.iter().map(|c| c.expose().to_owned()).collect();
    (secret, codes)
}

fn bearer(c: &Control, login: &str) -> String {
    let session = c.login(login, PASSWORD, SOURCE).unwrap();
    session.secret.expose().to_owned()
}

fn enrolled() -> Enrolled {
    let env = Env::new();
    let c = env.open();
    let user = c.create_user(&op(), new_user("anne"), true).unwrap();
    let token = bearer(&c, "anne");
    let access = c.authenticate(&token).unwrap();
    let (secret, codes) = enroll(&env, &c, &access, &token);
    Enrolled {
        env,
        c,
        user,
        access,
        secret,
        codes,
    }
}

fn require(c: &Control, policy: &str) {
    let patch = SettingsPatch {
        require_two_factor: Some(policy.into()),
        ..Default::default()
    };
    c.update_settings(&op(), &patch).unwrap();
}

#[test]
fn activation_asks_the_password_and_a_good_code() {
    let env = Env::new();
    let c = env.open();
    c.create_user(&op(), new_user("anne"), false).unwrap();
    let other = bearer(&c, "anne");
    let token = bearer(&c, "anne");
    let access = c.authenticate(&token).unwrap();
    assert!(matches!(
        c.begin_second_factor(&access, "pas le bon mot de passe"),
        Err(ControlError::BadCredentials)
    ));
    let enrollment = c.begin_second_factor(&access, PASSWORD).unwrap();
    assert!(
        enrollment
            .uri
            .expose()
            .starts_with("otpauth://totp/Arcmail:anne?secret=")
    );
    // En attente : elle ne protège encore rien.
    assert!(!c.second_factor_status(&access).unwrap().enabled);
    bearer(&c, "anne");
    let secret = enrollment.secret.expose();
    let now = env.time.load(Ordering::SeqCst);
    let wrong = if code_at(secret, now) == "000000" {
        "111111"
    } else {
        "000000"
    };
    assert!(matches!(
        c.activate_second_factor(&access, &token, wrong),
        Err(ControlError::BadCode)
    ));
    let codes = c
        .activate_second_factor(&access, &token, &code_at(secret, now))
        .unwrap();
    assert_eq!(codes.len(), 10);
    let status = c.second_factor_status(&access).unwrap();
    assert!(status.enabled && !status.required);
    assert_eq!(status.recovery_codes_left, 10);
    // La session qui l'a activée reste, les autres tombent.
    c.authenticate(&token).unwrap();
    assert!(c.authenticate(&other).is_err());
    assert!(matches!(
        c.begin_second_factor(&access, PASSWORD),
        Err(ControlError::Invalid(_))
    ));
}

#[test]
fn an_unconfirmed_secret_expires() {
    let env = Env::new();
    let c = env.open();
    c.create_user(&op(), new_user("anne"), false).unwrap();
    let token = bearer(&c, "anne");
    let access = c.authenticate(&token).unwrap();
    let enrollment = c.begin_second_factor(&access, PASSWORD).unwrap();
    env.advance(601);
    let code = code_at(enrollment.secret.expose(), START + 601);
    assert!(matches!(
        c.activate_second_factor(&access, &token, &code),
        Err(ControlError::Invalid(_))
    ));
}

#[test]
fn a_password_alone_opens_nothing() {
    let e = enrolled();
    assert!(matches!(
        e.c.login("anne", PASSWORD, SOURCE),
        Err(ControlError::SecondFactorRequired)
    ));
    // Un mot de passe faux ne dit rien de la double authentification.
    assert!(matches!(
        e.c.sign_in("anne", "faux faux faux", SOURCE, SessionPort::Admin),
        Err(ControlError::BadCredentials)
    ));
    let state = e.challenge(SessionPort::Admin);
    for port in [SessionPort::Admin, SessionPort::Web] {
        assert!(e.c.authenticate_on(&state, port).is_err());
    }
    let session_like = state.replacen("arcc_", "arcs_", 1);
    assert!(e.c.authenticate(&session_like).is_err());
    let session = e.verify(&state, &e.next_code()).unwrap();
    assert_eq!(session.user, e.user);
    e.c.authenticate(session.secret.expose()).unwrap();
}

#[test]
fn the_intermediate_state_is_single_use_short_and_tied_to_its_port() {
    let e = enrolled();
    let state = e.challenge(SessionPort::Web);
    let code = e.next_code();
    assert!(matches!(
        e.verify(&state, &code),
        Err(ControlError::ChallengeExpired)
    ));
    e.c.verify_second_factor(&state, &code, SOURCE, SessionPort::Web)
        .unwrap();
    assert!(matches!(
        e.c.verify_second_factor(&state, &e.next_code(), SOURCE, SessionPort::Web),
        Err(ControlError::ChallengeExpired)
    ));
    let state = e.challenge(SessionPort::Admin);
    e.env.advance(5 * 60);
    assert!(matches!(
        e.verify(&state, &e.code(0)),
        Err(ControlError::ChallengeExpired)
    ));
    // Un secret faux sur un identifiant juste.
    let state = e.challenge(SessionPort::Admin);
    let mut forged = state.clone();
    forged.pop();
    forged.push(if state.ends_with('0') { '1' } else { '0' });
    assert!(matches!(
        e.verify(&forged, &e.next_code()),
        Err(ControlError::ChallengeExpired)
    ));
}

#[test]
fn a_changed_password_or_a_disabled_account_voids_the_state() {
    let e = enrolled();
    let state = e.challenge(SessionPort::Admin);
    e.c.set_password(&op(), e.user, "un autre mot de passe")
        .unwrap();
    assert!(matches!(
        e.verify(&state, &e.next_code()),
        Err(ControlError::ChallengeExpired)
    ));
    // Le mot de passe changé ne retire rien.
    let again =
        e.c.sign_in("anne", "un autre mot de passe", SOURCE, SessionPort::Admin)
            .unwrap();
    let SignIn::Challenge(challenge) = again else {
        panic!("la double authentification a disparu");
    };
    e.c.create_user(&op(), new_user("second"), true).unwrap();
    e.c.set_disabled(&op(), e.user, true).unwrap();
    assert!(matches!(
        e.verify(challenge.secret.expose(), &e.next_code()),
        Err(ControlError::ChallengeExpired)
    ));
}

#[test]
fn a_code_is_accepted_once_and_within_one_step() {
    let e = enrolled();
    let code = e.next_code();
    e.verify(&e.challenge(SessionPort::Admin), &code).unwrap();
    let state = e.challenge(SessionPort::Admin);
    assert!(matches!(
        e.verify(&state, &code),
        Err(ControlError::BadCode)
    ));
    // Téléphone en retard ou en avance d'un pas : accepté. De trois : refusé.
    e.env.advance(120);
    for drift in [-90, 90] {
        let refused = e.verify(&state, &e.code(drift));
        assert!(matches!(refused, Err(ControlError::BadCode)), "{drift}");
    }
    e.verify(&state, &e.code(-30)).unwrap();
    e.verify(&e.challenge(SessionPort::Admin), &e.code(30))
        .unwrap();
}

#[test]
fn the_code_of_another_person_is_refused() {
    let e = enrolled();
    e.c.create_user(&op(), new_user("bruno"), false).unwrap();
    let token = bearer(&e.c, "bruno");
    let access = e.c.authenticate(&token).unwrap();
    let (secret, codes) = enroll(&e.env, &e.c, &access, &token);
    e.env.advance(30);
    let state = e.challenge(SessionPort::Admin);
    let other = code_at(&secret, e.env.time.load(Ordering::SeqCst));
    assert_ne!(other, e.code(0));
    assert!(matches!(
        e.verify(&state, &other),
        Err(ControlError::BadCode)
    ));
    assert!(matches!(
        e.verify(&state, &codes[0]),
        Err(ControlError::BadCode)
    ));
}

#[test]
fn a_recovery_code_works_once() {
    let e = enrolled();
    let code = e.codes[3].to_lowercase().replace('-', "");
    e.verify(&e.challenge(SessionPort::Admin), &code).unwrap();
    let state = e.challenge(SessionPort::Admin);
    assert!(matches!(
        e.verify(&state, &e.codes[3]),
        Err(ControlError::BadCode)
    ));
    e.verify(&state, &e.codes[4]).unwrap();
    let status = e.c.second_factor_status(&e.access).unwrap();
    assert_eq!(status.recovery_codes_left, 8);
}

#[test]
fn two_simultaneous_sends_of_one_code_open_one_session() {
    let e = enrolled();
    for same_state in [true, false] {
        for code in [e.next_code(), e.codes[usize::from(same_state)].clone()] {
            let first = e.challenge(SessionPort::Admin);
            let second = if same_state {
                first.clone()
            } else {
                e.challenge(SessionPort::Admin)
            };
            // Deux processus sur la même base, comme deux ports.
            let other = e.env.open();
            let start = Barrier::new(2);
            let send = |c: &Control, state: &str| {
                start.wait();
                c.verify_second_factor(state, &code, SOURCE, SessionPort::Admin)
                    .is_ok()
            };
            let opened = std::thread::scope(|s| {
                let a = s.spawn(|| send(&e.c, &first));
                let b = s.spawn(|| send(&other, &second));
                [a.join().unwrap(), b.join().unwrap()]
            });
            assert_eq!(opened.iter().filter(|o| **o).count(), 1, "{same_state}");
        }
    }
}

#[test]
fn wrong_codes_end_the_state_then_slow_down() {
    let e = enrolled();
    let state = e.challenge(SessionPort::Admin);
    for _ in 0..5 {
        assert!(matches!(
            e.verify(&state, "abc"),
            Err(ControlError::BadCode)
        ));
    }
    // Sans avancer l'horloge : la seconde d'attente qui suit court toujours.
    assert!(matches!(
        e.verify(&state, &e.code(0)),
        Err(ControlError::ChallengeExpired)
    ));
    // Depuis une origine connue, le couple identifiant et origine finit par attendre.
    let state = e.challenge(SessionPort::Admin);
    assert!(matches!(
        e.verify(&state, "abc"),
        Err(ControlError::RateLimited { .. })
    ));
    // Le mot de passe, lui, n'est pas compté avec.
    e.challenge(SessionPort::Admin);
    e.env.advance(900);
    e.verify(&e.challenge(SessionPort::Admin), &e.next_code())
        .unwrap();
}

#[test]
fn guesses_from_elsewhere_do_not_block_the_owner() {
    let e = enrolled();
    // Le propriétaire s'est déjà connecté d'ici.
    e.verify(&e.challenge(SessionPort::Admin), &e.next_code())
        .unwrap();
    let mut blocked = false;
    for i in 0..40 {
        let source = format!("192.0.2.{i}");
        let SignIn::Challenge(state) =
            e.c.sign_in("anne", PASSWORD, &source, SessionPort::Admin)
                .unwrap()
        else {
            panic!("session sans code");
        };
        let tried =
            e.c.verify_second_factor(state.secret.expose(), "abc", &source, SessionPort::Admin);
        blocked |= matches!(tried, Err(ControlError::RateLimited { .. }));
    }
    assert!(blocked, "des essais répartis ne sont pas freinés");
    e.verify(&e.challenge(SessionPort::Admin), &e.next_code())
        .unwrap();
}

#[test]
fn the_obligation_lets_nothing_through_before_activation() {
    let env = Env::new();
    let c = env.open();
    let tenant = c.create_tenant(&op(), "A").unwrap();
    member(&c, tenant, "chef", Role::Admin, &[]);
    member(&c, tenant, "lecteur", Role::Auditor, &[]);
    c.create_user(&op(), new_user("root"), true).unwrap();
    let before = bearer(&c, "chef");
    require(&c, "admins");
    bearer(&c, "lecteur");
    challenge(&c, "root", SessionPort::Admin, ChallengeStep::Enroll);
    let state = challenge(&c, "chef", SessionPort::Web, ChallengeStep::Enroll);
    assert!(c.authenticate_on(&state, SessionPort::Web).is_err());
    assert!(matches!(
        c.begin_required_second_factor(&state, SessionPort::Admin),
        Err(ControlError::ChallengeExpired)
    ));
    // Un état d'activation ne vaut pas un état de code.
    assert!(matches!(
        c.verify_second_factor(&state, "123456", SOURCE, SessionPort::Web),
        Err(ControlError::ChallengeExpired)
    ));
    let enrollment = c
        .begin_required_second_factor(&state, SessionPort::Web)
        .unwrap();
    let code = code_at(enrollment.secret.expose(), START);
    let (session, codes) = c
        .finish_required_second_factor(&state, &code, SOURCE, SessionPort::Web)
        .unwrap();
    assert_eq!(codes.len(), 10);
    c.authenticate_on(session.secret.expose(), SessionPort::Web)
        .unwrap();
    assert!(c.authenticate(&before).is_err());
    assert!(matches!(
        c.finish_required_second_factor(&state, &code, SOURCE, SessionPort::Web),
        Err(ControlError::ChallengeExpired)
    ));
    require(&c, "all");
    challenge(&c, "lecteur", SessionPort::Admin, ChallengeStep::Enroll);
    require(&c, "off");
    bearer(&c, "lecteur");
}

#[test]
fn an_unknown_obligation_is_refused() {
    let env = Env::new();
    let c = env.open();
    let patch = SettingsPatch {
        require_two_factor: Some("parfois".into()),
        ..Default::default()
    };
    assert!(c.update_settings(&op(), &patch).is_err());
    assert_eq!(c.settings().unwrap().require_two_factor, "off");
}

#[test]
fn disabling_and_renewing_ask_the_password_and_a_code() {
    let e = enrolled();
    let code = e.next_code();
    let wrong = "faux faux faux";
    assert!(matches!(
        e.c.disable_second_factor(&e.access, wrong, &code),
        Err(ControlError::BadCredentials)
    ));
    assert!(matches!(
        e.c.disable_second_factor(&e.access, PASSWORD, "abc"),
        Err(ControlError::BadCode)
    ));
    assert!(matches!(
        e.c.renew_recovery_codes(&e.access, wrong, &code),
        Err(ControlError::BadCredentials)
    ));
    let renewed =
        e.c.renew_recovery_codes(&e.access, PASSWORD, &code)
            .unwrap();
    assert_eq!(renewed.len(), 10);
    let state = e.challenge(SessionPort::Admin);
    assert!(matches!(
        e.verify(&state, &e.codes[0]),
        Err(ControlError::BadCode)
    ));
    // Un code de secours vaut aussi ici.
    e.c.disable_second_factor(&e.access, PASSWORD, renewed[0].expose())
        .unwrap();
    assert!(!e.c.second_factor_status(&e.access).unwrap().enabled);
    bearer(&e.c, "anne");
}

#[test]
fn disabling_what_is_required_closes_the_sessions() {
    let e = enrolled();
    require(&e.c, "all");
    let token = e
        .verify(&e.challenge(SessionPort::Admin), &e.next_code())
        .unwrap();
    let access = e.c.authenticate(token.secret.expose()).unwrap();
    assert!(e.c.second_factor_status(&access).unwrap().required);
    e.c.disable_second_factor(&access, PASSWORD, &e.next_code())
        .unwrap();
    assert!(e.c.authenticate(token.secret.expose()).is_err());
    challenge(&e.c, "anne", SessionPort::Admin, ChallengeStep::Enroll);
}

#[test]
fn a_lost_phone_is_handled_by_someone_at_least_as_powerful() {
    let env = Env::new();
    let c = env.open();
    let a = c.create_tenant(&op(), "A").unwrap();
    let b = c.create_tenant(&op(), "B").unwrap();
    let (chef, chef_access) = member(&c, a, "chef", Role::Admin, &[]);
    let (_, auditor) = member(&c, a, "audit", Role::Auditor, &[]);
    let (_, elsewhere) = member(&c, b, "autre", Role::Admin, &[]);
    let (lost, _) = member(&c, a, "distrait", Role::User, &[]);
    let root = c.create_user(&op(), new_user("root"), true).unwrap();
    let root_access = access_of(&c, "root");
    let enroll_as = |login: &str| {
        let token = bearer(&c, login);
        let access = c.authenticate(&token).unwrap();
        let secret = enroll(&env, &c, &access, &token).0;
        (token, secret)
    };
    let (token, _) = enroll_as("distrait");
    enroll_as("root");
    enroll_as("chef");
    let forbidden = |r: Result<()>| assert!(matches!(r, Err(ControlError::Forbidden)), "{r:?}");
    forbidden(c.remove_second_factor(&auditor, lost));
    forbidden(c.remove_second_factor(&elsewhere, lost));
    // Jamais le sien, pas plus puissant que soi.
    forbidden(c.remove_second_factor(&chef_access, chef));
    forbidden(c.remove_second_factor(&chef_access, root));
    forbidden(c.remove_second_factor(&root_access, root));
    // Connexions et rôles à part : `trail.rs`.
    let removals = || {
        let mut events = c.pending_security_events().unwrap();
        events.retain(|e| e.kind == "second_factor_removed");
        events
    };
    assert!(removals().is_empty());
    c.authenticate(&token).unwrap();

    c.remove_second_factor(&chef_access, lost).unwrap();
    assert!(c.authenticate(&token).is_err());
    bearer(&c, "distrait");
    let events = removals();
    assert_eq!(events.len(), 1);
    assert_eq!(
        (events[0].tenant, &events[0].data["user"]),
        (a, &lost.to_string().into())
    );
    assert_eq!(events[0].actor, chef_access.principal().to_string());
    c.acknowledge_security_events(&events[..1]).unwrap();
    assert!(removals().is_empty());
    assert!(matches!(
        c.remove_second_factor(&chef_access, lost),
        Err(ControlError::Invalid(_))
    ));
    // En dernier recours, sur le serveur : sans rôle, le retrait va au journal de chaque client.
    assert_eq!(c.user_by_login(&op(), " ROOT ").unwrap(), root);
    c.remove_second_factor(&op(), root).unwrap();
    let events = removals();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|e| e.actor == "operator"));
}

#[test]
fn creating_a_token_asks_a_fresh_code() {
    let e = enrolled();
    let asked = |code: Option<&str>| e.c.require_recent_code(&e.access, code);
    assert!(matches!(asked(None), Err(ControlError::CodeRequired)));
    assert!(matches!(asked(Some("abc")), Err(ControlError::BadCode)));
    let code = e.next_code();
    asked(Some(&code)).unwrap();
    assert!(matches!(asked(Some(&code)), Err(ControlError::BadCode)));
    // Sans double authentification, rien n'est demandé.
    e.c.create_user(&op(), new_user("bruno"), false).unwrap();
    e.c.require_recent_code(&access_of(&e.c, "bruno"), None)
        .unwrap();
}

/// Ni la clé ni les codes de secours ne se lisent dans les fichiers de la base.
#[test]
fn nothing_secret_is_readable_in_the_database() {
    let e = enrolled();
    let raw = data_encoding::BASE32_NOPAD
        .decode(e.secret.as_bytes())
        .unwrap();
    let mut needles = vec![e.secret.clone().into_bytes(), raw];
    for code in &e.codes {
        needles.push(code.clone().into_bytes());
        needles.push(code.replace('-', "").into_bytes());
    }
    for name in ["control.sqlite", "control.sqlite-wal"] {
        let Ok(bytes) = std::fs::read(e.env.dir.path().join(name)) else {
            continue;
        };
        for needle in &needles {
            assert!(!bytes.windows(needle.len()).any(|w| w == needle), "{name}");
        }
    }
    let shown = format!("{:?}", e.c);
    assert!(!shown.contains(&e.secret));
}

/// Le mot de passe seul, redonné entre deux essais, ne remet pas le compteur des codes à zéro.
#[test]
fn the_password_does_not_reset_the_code_counter() {
    let e = enrolled();
    let mut blocked = false;
    for _ in 0..8 {
        let tried = e.c.disable_second_factor(&e.access, PASSWORD, "abc");
        blocked |= matches!(tried, Err(ControlError::RateLimited { .. }));
        // Refusée (déjà active), mais le mot de passe était juste.
        let _ = e.c.begin_second_factor(&e.access, PASSWORD);
    }
    assert!(blocked);
}

/// Après une coupure, un code qui a servi ne doit pas resservir : tout ce qui le consomme, active
/// ou retire la double authentification attend le disque.
#[test]
fn a_consumed_code_waits_for_the_disk() {
    const FULL: i64 = 2;
    let full = |levels: &[i64]| !levels.is_empty() && levels.iter().all(|l| *l == FULL);
    let env = Env::new();
    let c = env.open();
    let user = c.create_user(&op(), new_user("anne"), true).unwrap();
    let token = bearer(&c, "anne");
    let access = c.authenticate(&token).unwrap();
    let secret = c.begin_second_factor(&access, PASSWORD).unwrap().secret;
    let code = || code_at(secret.expose(), env.time.load(Ordering::SeqCst));
    let (codes, levels) =
        synchronous_of(|| c.activate_second_factor(&access, &token, &code()).unwrap());
    assert!(full(&levels), "activation : {levels:?}");

    let verify = |given: &str| {
        let state = challenge(&c, "anne", SessionPort::Admin, ChallengeStep::Code);
        let (_, levels) = synchronous_of(|| {
            c.verify_second_factor(&state, given, SOURCE, SessionPort::Admin)
                .unwrap()
        });
        levels
    };
    env.advance(30);
    let levels = verify(&code());
    assert!(full(&levels), "code à usage unique : {levels:?}");
    let levels = verify(codes[0].expose());
    assert!(full(&levels), "code de secours : {levels:?}");

    let (_, levels) = synchronous_of(|| c.remove_second_factor(&op(), user).unwrap());
    assert!(full(&levels), "retrait : {levels:?}");
}
