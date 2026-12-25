//! Un moteur réel dans un dossier temporaire, deux clients, un utilisateur de chaque rôle, et le
//! routeur appelé en mémoire.

use arcmail_api::ApiConfig;
use arcmail_control::{Access, MasterKeySource, NewApiToken, NewUser, PasswordParams, Role};
use arcmail_core::{
    AccountId, ArchiveId, FolderPath, IncomingMessage, IngestOutcome, IngestSink, MessageId,
    Origin, TenantId,
};
use arcmail_engine::{
    AccountSettings, Engine, EngineConfig, ExtractWorker, HoldTarget, NewArchive, RetentionPolicy,
};
use arcmail_extract::{Limits, WORKER_ARG};
use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, Request, StatusCode},
};
use serde_json::Value;
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};
use tempfile::TempDir;
use tower::ServiceExt;

pub const PASSWORD: &str = "mot de passe de test";
/// Nom de pièce jointe piégé : retour à la ligne, guillemet, accent, chemin.
pub const HOSTILE_HTML: &str = "<script>alert(1)</script>";

/// Les identités de la matrice, dans l'ordre de ses colonnes.
pub const IDENTITIES: [&str; 6] = ["none", "other", "user", "auditor", "admin", "root"];

pub fn message() -> Vec<u8> {
    format!(
        "From: Client <client@example.ch>\r\n\
         To: compta@example.ch\r\n\
         Subject: facture mars\r\n\
         Message-ID: <1@example.ch>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=b\r\n\r\n\
         --b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nBonjour\r\n\
         --b\r\nContent-Type: text/html\r\n\
         Content-Disposition: attachment;\r\n \
         filename*=UTF-8''..%2F%0D%0AX%3A%201%22%C3%A9t%C3%A9%E2%80%AEfdp.html\r\n\r\n\
         {HOSTILE_HTML}\r\n--b--\r\n"
    )
    .into_bytes()
}

pub struct World {
    pub engine: Engine,
    pub router: Router,
    pub tenant: TenantId,
    /// « Client B », vide.
    pub other: TenantId,
    pub tenant_name: String,
    pub account: AccountId,
    pub archive: ArchiveId,
    pub message: MessageId,
    pub hold: i64,
    pub target_user: String,
    pub api_token: String,
    tokens: [String; 6],
    pub ahead: Arc<AtomicI64>,
    /// Le pack qui tient le message.
    pub pack: String,
    _dir: TempDir,
}

fn worker() -> ExtractWorker {
    let program = env!("CARGO_BIN_EXE_arcmail-api-test-worker").into();
    ExtractWorker::with_command(program, vec![WORKER_ARG.into()], Limits::default())
}

pub fn engine(dir: &TempDir) -> Engine {
    engine_at(dir, Arc::default())
}

/// `ahead` : secondes d'avance de l'horloge du moteur, pour faire passer les jours.
pub fn engine_at(dir: &TempDir, ahead: Arc<AtomicI64>) -> Engine {
    let clock = move || {
        let now = jiff::Timestamp::now().as_second() + ahead.load(Ordering::SeqCst);
        jiff::Timestamp::from_second(now).unwrap()
    };
    let config = EngineConfig {
        clock: Arc::new(clock),
        password_params: PasswordParams::new(8, 1, 1, None).unwrap(),
        min_free_bytes: 0,
        block_cache_bytes: 1 << 20,
        cpu_threads: 2,
        extractor: Some(worker()),
        scheduler_tick: None,
        ..Default::default()
    };
    let key = MasterKeySource::from_vars(dir.path(), |_| None);
    Engine::open(dir.path(), key, config).unwrap()
}

pub fn session(engine: &Engine, login: &str) -> (String, Access) {
    let session = engine.control().login(login, PASSWORD, "test").unwrap();
    let token = session.secret.expose().to_owned();
    let access = engine.control().authenticate(&token).unwrap();
    (token, access)
}

impl World {
    pub async fn new() -> Self {
        Self::with(ApiConfig::default()).await
    }

    /// Redémarre sans le dossier de ce client, qui est alors refusé.
    pub async fn restart_without(&mut self, tenant: TenantId) {
        let spare_dir = tempfile::tempdir().unwrap();
        let spare = engine(&spare_dir);
        self.router = Router::new();
        let old = std::mem::replace(&mut self.engine, spare);
        old.shutdown().await;
        let data = old.data_dir().to_owned();
        drop(old);
        let folder = data.join("tenants").join(tenant.to_string());
        std::fs::rename(folder, data.join("ecarte")).unwrap();
        self.engine = engine_at(&self._dir, Arc::clone(&self.ahead));
        self.router = arcmail_api::router(self.engine.clone(), ApiConfig::default()).unwrap();
    }

    /// Nouvelle session, après un saut de l'horloge qui a fait expirer la précédente.
    pub fn reconnect(&mut self, identity: &str) {
        let column = IDENTITIES.iter().position(|i| *i == identity).unwrap();
        self.tokens[column] = session(&self.engine, identity).0;
    }

    pub async fn with(config: ApiConfig) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ahead = Arc::<AtomicI64>::default();
        let engine = engine_at(&dir, Arc::clone(&ahead));
        let control = engine.control();
        let operator = Access::local_operator();
        // Les serveurs d'essai sont sur cette machine, fermée sans ce réglage.
        let here = arcmail_control::SettingsPatch {
            imap_allowed_networks: Some(vec!["127.0.0.0/8".parse().unwrap()]),
            ..Default::default()
        };
        control.update_settings(&operator, &here).unwrap();
        let tenant = engine.create_tenant(&operator, "Fiduciaire A").unwrap();
        let other = engine.create_tenant(&operator, "Client B").unwrap();
        let new = |login| NewUser {
            login,
            password: PASSWORD,
        };
        control.create_user(&operator, new("root"), true).unwrap();
        control
            .create_tenant_user(&operator, tenant, new("admin"), Role::Admin, &[])
            .unwrap();
        control
            .create_tenant_user(&operator, other, new("other"), Role::Admin, &[])
            .unwrap();
        control
            .create_tenant_user(&operator, tenant, new("auditor"), Role::Auditor, &[])
            .unwrap();

        let (admin_token, admin) = session(&engine, "admin");
        let handle = engine.tenant(&admin, tenant).unwrap();
        let settings = AccountSettings {
            name: "Compta".into(),
            address: "compta@example.ch".into(),
            server: None,
        };
        let account = handle.create_account(&admin, &settings, None).unwrap();
        let archive_settings = NewArchive {
            name: "Principale".into(),
            ..Default::default()
        };
        let archive = handle
            .create_archive(&admin, account, &archive_settings)
            .unwrap();
        let none = RetentionPolicy {
            years: 0,
            fiscal_end_month: 12,
        };
        handle.set_retention_policy(&admin, none).unwrap();
        control
            .create_tenant_user(&operator, tenant, new("user"), Role::User, &[account])
            .unwrap();
        let target_user = control
            .create_tenant_user(&operator, tenant, new("cible"), Role::User, &[])
            .unwrap()
            .to_string();
        let (api_token, _) = control
            .create_api_token(
                &admin,
                tenant,
                NewApiToken {
                    name: "essai",
                    role: Role::Auditor,
                    accounts: &[],
                    expires_at: None,
                },
            )
            .unwrap();

        let incoming = IncomingMessage {
            raw: message(),
            origin: Origin::Import {
                reference: "1".into(),
            },
            internal_date: Some(1_700_000_000),
            flags: Vec::new(),
        };
        let outcome = handle
            .sink(&admin)
            .unwrap()
            .ingest(
                archive,
                &FolderPath(vec!["INBOX".into()]),
                vec![incoming],
                Vec::new(),
                None,
            )
            .await
            .unwrap();
        let IngestOutcome::Stored(message) = outcome[0] else {
            panic!("message non archivé : {outcome:?}");
        };
        let hold = handle
            .add_hold(&admin, HoldTarget::Archive(archive), "litige")
            .unwrap();
        handle.run_pending(&admin).unwrap();

        let tokens = [
            String::new(),
            session(&engine, "other").0,
            session(&engine, "user").0,
            session(&engine, "auditor").0,
            admin_token,
            session(&engine, "root").0,
        ];
        let packs = dir.path().join("tenants").join(tenant.to_string());
        let pack = std::fs::read_dir(packs.join("packs"))
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .find_map(|n| n.strip_suffix(".pack").map(str::to_owned))
            .unwrap();
        let router = arcmail_api::router(engine.clone(), config).unwrap();
        Self {
            engine,
            router,
            tenant,
            other,
            tenant_name: "Fiduciaire A".into(),
            account,
            archive,
            message,
            hold,
            target_user,
            api_token: api_token.to_string(),
            tokens,
            ahead,
            pack,
            _dir: dir,
        }
    }

    pub fn token(&self, identity: &str) -> Option<&str> {
        let i = IDENTITIES.iter().position(|n| *n == identity).unwrap();
        Some(self.tokens[i].as_str()).filter(|t| !t.is_empty())
    }

    /// `/api/v1/tenants/{A}` suivi de `rest`.
    pub fn url(&self, rest: &str) -> String {
        format!("/api/v1/tenants/{}{rest}", self.tenant)
    }

    pub async fn send(
        &self,
        method: &str,
        uri: &str,
        identity: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Reply {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = self.token(identity) {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if !content_type.is_empty() {
            request = request.header("content-type", content_type);
        }
        send(&self.router, request.body(Body::from(body)).unwrap()).await
    }

    pub async fn get(&self, uri: &str, identity: &str) -> Reply {
        self.send("GET", uri, identity, "", Vec::new()).await
    }

    pub async fn json(&self, method: &str, uri: &str, identity: &str, body: &Value) -> Reply {
        let body = serde_json::to_vec(body).unwrap();
        self.send(method, uri, identity, "application/json", body)
            .await
    }
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Reply {
    pub fn value(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn code(&self) -> String {
        self.value()["error"]["code"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
}

pub async fn send(router: &Router, request: Request<Body>) -> Reply {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    Reply {
        status,
        headers,
        body,
    }
}
