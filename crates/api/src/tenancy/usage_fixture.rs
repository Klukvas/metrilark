//! Live fixtures of the `getUsage` tests (ticket 3-11): an API over the
//! dedicated task PostgreSQL as `cp_api`, rows written by psql as the
//! superuser (or as `cp_ingest` where the mirror function demands it).
use crate::{dto, http};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use chrono::{DateTime, Utc};
use metrilark_core::{
    config::PostgresSettings,
    telemetry::{self, LogFormat},
};
use metrilark_identity::{
    AuthRateLimiter, DeviceLabels, ExposeSecret, PasswordEngine, PasswordPepper, RawToken,
    SessionKeys,
};
use metrilark_storage::{
    auth::PgAuth,
    lifecycle_copy::{LifecycleCopy, PutFuture},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    io::Write,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;
use uuid::Uuid;

#[derive(Debug)]
struct UnusedCopy;
impl LifecycleCopy for UnusedCopy {
    fn put<'a>(&'a self, _: &'a str, _: Vec<u8>) -> PutFuture<'a> {
        panic!("usage HTTP fixtures must not write lifecycle copies")
    }
}

pub(crate) fn settings(role: &str) -> PostgresSettings {
    PostgresSettings {
        host: "127.0.0.1".into(),
        port: std::env::var("METRILARK_AUTH_TEST_PG_PORT")
            .expect("dedicated PG port")
            .parse()
            .expect("port"),
        user: role.into(),
        database: std::env::var("METRILARK_AUTH_TEST_PG_DATABASE").unwrap_or("metrilark".into()),
        max_connections: 4,
        acquire_timeout_ms: 5000,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    }
}

pub(crate) fn app() -> http::App {
    let auth = PgAuth::new(&settings("cp_api")).expect("auth");
    let keys = Arc::new(
        SessionKeys::new(
            1,
            "fixture-master-key-32-characters-minimum".into(),
            None,
            "fixture-suppression-key-32-characters".into(),
        )
        .expect("keys"),
    );
    http::App {
        tenancy: auth.tenancy(keys.clone()),
        auth,
        keys,
        plan: Arc::new(metrilark_control::plan::RealPlan),
        copy: Arc::new(UnusedCopy),
        passwords: PasswordEngine::new(
            PasswordPepper {
                kid: 1,
                secret: "fixture-pepper-key-32-characters-minimum".into(),
            },
            vec![],
        )
        .expect("passwords"),
        rates: Arc::new(AuthRateLimiter::new().expect("rates")),
        login_failures: Arc::new(crate::passwords::failures::FailureWrites::new()),
        recovery_writes: Arc::new(crate::passwords::failures::FailureWrites::recovery()),
        registration_writes: Arc::new(crate::passwords::failures::FailureWrites::registration()),
        devices: Arc::new(DeviceLabels::new().expect("devices")),
        google: None,
        origin: "http://127.0.0.1".into(),
        trusted_proxies: vec![],
        query_ch: None,
        checkpoint_stream: "main".into(),
        report_queue: Arc::new(crate::reports::ReportQueue::new()),
        downloads: crate::exports::download::Downloads::unused(),
        billing: Default::default(),
    }
}

/// Runs a script under `role` with `vars` bound as psql variables; returns
/// the `name|value` lines it selects. Any SQL error fails the test.
pub(crate) fn psql(role: &str, vars: &[(&str, String)], script: &str) -> HashMap<String, String> {
    let output = psql_started(role, vars, script)
        .wait_with_output()
        .expect("psql");
    assert!(
        output.status.success(),
        "fixture SQL failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("fixture output")
        .lines()
        .filter_map(|line| line.split_once('|'))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

/// A psql client already fed `script` and still running it.
fn psql_started(role: &str, vars: &[(&str, String)], script: &str) -> Child {
    let config = settings(role);
    let mut args = vec![
        "-X".to_owned(),
        "-qAt".to_owned(),
        "-h".to_owned(),
        config.host.clone(),
        "-p".to_owned(),
        config.port.to_string(),
        "-U".to_owned(),
        config.user.clone(),
        "-d".to_owned(),
        config.database.clone(),
        "-v".to_owned(),
        "ON_ERROR_STOP=1".to_owned(),
    ];
    for (name, value) in vars {
        args.push("-v".to_owned());
        args.push(format!("{name}={value}"));
    }
    let mut child = Command::new("psql")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql fixture client");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("fixture input");
    child
}

/// `ACCESS EXCLUSIVE` on a table, held by another session until released
/// (or dropped): a read of the table waits until its statement timeout
/// fires, the pattern of the projects snapshot test.
pub(crate) struct TableLock {
    table: String,
    holder: Child,
}

impl TableLock {
    /// Returns once the lock is granted.
    pub(super) fn hold(table: &str) -> Self {
        let script = format!(
            "BEGIN;\nLOCK TABLE public.{table} IN ACCESS EXCLUSIVE MODE;\nSELECT pg_sleep(60);\nCOMMIT;\n"
        );
        let lock = Self {
            table: table.to_owned(),
            holder: psql_started("postgres", &[], &script),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while lock.holders("count(*)") != "1" {
            assert!(Instant::now() < deadline, "{table} lock not granted");
            std::thread::sleep(Duration::from_millis(20));
        }
        lock
    }

    /// `select` over the granted lock rows, as one `name|value` line.
    fn holders(&self, select: &str) -> String {
        let probe = format!(
            "SELECT 'out|' || {select} FROM pg_locks WHERE relation='public.{}'::regclass AND mode='AccessExclusiveLock' AND granted;",
            self.table
        );
        psql("postgres", &[], &probe)["out"].clone()
    }
}

impl Drop for TableLock {
    /// The server keeps a sleeping backend after its client dies, so the
    /// holder is ended on the server side, then reaped.
    fn drop(&mut self) {
        self.holders("count(pg_terminate_backend(pid))");
        // Drop may run while a failed assertion unwinds: report, don't panic.
        if let Err(error) = self.holder.wait() {
            eprintln!("lock holder not reaped: {error}");
        }
    }
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);
impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("logs").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `get_usage` under the production JSON log format; returns the events
/// logged while serving it.
pub(crate) async fn get_usage_logged(
    router: &axum::Router,
    caller: &Member,
    organization: Uuid,
) -> (StatusCode, Value, Vec<Value>) {
    let logs = Captured::default();
    let sink = logs.clone();
    let subscriber = telemetry::subscriber(LogFormat::Json, Some("info"), move || sink.clone())
        .expect("subscriber");
    let (status, body) = get_usage(router, caller, organization)
        .with_subscriber(subscriber)
        .await;
    let output = String::from_utf8(logs.0.lock().expect("logs").clone()).expect("UTF8");
    let events = output
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON log"))
        .collect();
    (status, body, events)
}

/// Asserts the refused screen logged its invariant once, as an error with
/// the catalogued message and the model's reason.
pub(crate) fn assert_invariant_logged(events: &[Value]) {
    let refused: Vec<&Value> = events
        .iter()
        .filter(|event| event["code"] == "usage_screen_invariant_broken")
        .collect();
    assert_eq!(refused.len(), 1, "one refusal event: {events:?}");
    let event = refused[0];
    assert_eq!(event["level"], "ERROR", "{event}");
    assert_eq!(
        event["message"], "usage screen invariant broken; screen refused",
        "{event}"
    );
    assert!(
        event["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty()),
        "{event}"
    );
}

pub(crate) fn uuid(rows: &HashMap<String, String>, name: &str) -> Uuid {
    Uuid::parse_str(&rows[name]).unwrap_or_else(|_| panic!("{name} is not a UUID"))
}

pub(crate) fn epoch(rows: &HashMap<String, String>, name: &str) -> i64 {
    rows[name]
        .parse()
        .unwrap_or_else(|_| panic!("{name} is not an epoch"))
}

/// A timestamp of the response as Unix seconds.
pub(crate) fn seconds(value: &Value) -> i64 {
    value
        .as_str()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|at| at.with_timezone(&Utc).timestamp())
        .unwrap_or_else(|| panic!("{value} is not a date-time"))
}

/// A signed-in member: their organizations come from the test's own seed.
pub(crate) struct Member {
    pub(crate) user_id: Uuid,
    pub(crate) cookie: String,
    pub(crate) csrf: String,
}

/// A fresh user with a live session; `label` keeps addresses unique.
pub(crate) fn member(app: &http::App, label: &str) -> Member {
    let session = RawToken::generate().expect("session");
    let digest: String = session
        .session_digest()
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let email = format!("usage-{label}-{}@example.test", Uuid::new_v4().simple());
    let rows = psql(
        "postgres",
        &[("email", email), ("digest", digest)],
        r#"
INSERT INTO public."user" (email,email_canonical) VALUES (:'email',:'email') RETURNING id \gset
INSERT INTO public.auth_session (id_hash,user_id,idle_expires_at,absolute_expires_at,amr,device_label)
VALUES (decode(:'digest','hex'),:'id',now()+interval '1 day',now()+interval '2 days',ARRAY['password'],'Firefox on Linux');
SELECT 'user|' || :'id';
"#,
    );
    Member {
        user_id: uuid(&rows, "user"),
        cookie: format!("__Host-mlk_session={}", session.expose().expose_secret()),
        csrf: app
            .keys
            .csrf(&session.session_digest())
            .expose_secret()
            .to_owned(),
    }
}

/// An organization owned by `owner`; `viewer`, when given, joins as viewer.
pub(crate) fn organization(owner: &Member, viewer: Option<&Member>) -> Uuid {
    let viewer = viewer.map_or_else(String::new, |v| v.user_id.to_string());
    let rows = psql(
        "postgres",
        &[("owner", owner.user_id.to_string()), ("viewer", viewer)],
        r#"
BEGIN;
INSERT INTO public.organization (name,created_by) VALUES ('Usage org',:'owner') RETURNING id \gset
INSERT INTO public.membership (organization_id,user_id,role) VALUES (:'id',:'owner','owner');
INSERT INTO public.membership (organization_id,user_id,role)
SELECT :'id',NULLIF(:'viewer','')::uuid,'viewer' WHERE :'viewer'<>'';
COMMIT;
SELECT 'org|' || :'id';
"#,
    );
    uuid(&rows, "org")
}

pub(crate) fn usage_path(organization: Uuid) -> String {
    format!("/api/v1/orgs/{}/usage", dto::typeid("org", organization))
}

pub(crate) async fn get_usage(
    router: &axum::Router,
    caller: &Member,
    organization: Uuid,
) -> (StatusCode, Value) {
    get(router, caller, &usage_path(organization)).await
}

/// A GET of `path` as `caller`, with its JSON body.
pub(crate) async fn get(router: &axum::Router, caller: &Member, path: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header("cookie", &caller.cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", &caller.csrf)
        .body(Body::empty())
        .expect("request");
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    (status, serde_json::from_slice(&bytes).expect("JSON body"))
}
