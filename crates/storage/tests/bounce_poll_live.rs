//! S14. Real cp_api, append-only fake feed and a disposable migrated CP.
#![cfg(feature = "fake-providers")]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "billing_schema_live/fixture.rs"]
mod fixture;

use metrilark_core::config::PostgresSettings;
use metrilark_identity::{SecretString, SessionKeys};
use metrilark_storage::mail::{
    MailConfig, MailPoll, PgMail,
    bounce::{FeedError, PageEnd, PollError, Provider, Sink, fake::Fake},
};
use metrilark_testkit::recorder::Recorded;
use sqlx::PgPool;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::timeout;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("bounce-{}.jsonl", std::process::id()));
        std::fs::File::create(&path).unwrap();
        Self(path)
    }

    fn append(&self, payload: &str) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.0)
            .unwrap();
        file.write_all(payload.as_bytes()).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn api(db: &PgPool) -> PostgresSettings {
    let variable = |field| std::env::var(format!("METRILARK__CONTROL_DB__{field}")).ok();
    let password = variable("PASSWORD").expect("disposable PostgreSQL password");
    fixture::set_login_password("cp_api").await;
    PostgresSettings {
        host: variable("HOST").unwrap_or_else(|| "127.0.0.1".into()),
        port: variable("PORT").map_or(5432, |value| value.parse().unwrap()),
        database: sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(db)
            .await
            .unwrap(),
        user: "cp_api".into(),
        max_connections: 1,
        acquire_timeout_ms: 5_000,
        password: Some(password.into()),
        password_file: None,
    }
}

fn sender(settings: &PostgresSettings, keys: &Arc<SessionKeys>) -> PgMail {
    PgMail::new(
        settings,
        MailConfig {
            host: "127.0.0.1".into(),
            port: 1,
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env: None,
            credentials: None,
            google: false,
        },
        keys.clone(),
    )
    .unwrap()
}

struct BlockedFeed(Notify);
impl Provider for BlockedFeed {
    fn name(&self) -> &'static str {
        "fake"
    }
    async fn page(
        &self,
        _: &SecretString,
        _: &SecretString,
        _: &mut Sink<'_>,
    ) -> Result<PageEnd, FeedError> {
        self.0.notify_one();
        std::future::pending().await
    }
}

const WAIT: Duration = Duration::from_secs(10);

async fn state(db: &PgPool) -> (String, i64, Option<String>) {
    sqlx::query_as(
        "SELECT cursor,(SELECT count(*) FROM email_suppression),last_error
            FROM email_bounce_cursor WHERE provider='fake'",
    )
    .fetch_one(db)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL control plane"]
async fn bounce_poll_persists_restart_and_rolls_back_on_shutdown() {
    let database = fixture::Database::new().await;
    let db = &database.admin;
    let settings = api(db).await;
    let keys = Arc::new(
        SessionKeys::new(
            1,
            "fixture-master-key-00000000000000000000".into(),
            None,
            "fixture-suppression-key-000000000000000".into(),
        )
        .unwrap(),
    );
    let file = Fixture::new();
    let feed = Fake::new(file.0.clone());
    let key = SecretString::from("fixture-read-key");
    let metrics = Recorded::default();
    let _capture = metrics::set_default_local_recorder(&metrics);
    let mail = sender(&settings, &keys);
    let worker = mail.bounce_worker();
    assert_eq!(worker.poll(&feed, &key).await, Err(PollError::Storage));
    assert_eq!(metrics.gauge("email_bounce_poll_stale"), Some(1.0));
    sqlx::query("INSERT INTO email_bounce_cursor (provider) VALUES ('fake')")
        .execute(db)
        .await
        .unwrap();

    let page: String = (0..1000)
        .map(|i| format!("{{\"address\":\"sample{i}@example.test\",\"reason\":\"hard_bounce\"}}\n"))
        .collect();
    let extra = "{\"address\":\"owner+canary@example.test\",\"reason\":\"complaint\"}\n";
    file.append(&page);
    file.append(extra);
    let boundary = page.len().to_string();
    {
        // A provider stalled after load must not hold the mail gate. A second
        // pass can reach the same cursor and commit while it waits.
        let blocked = BlockedFeed(Notify::new());
        let slow = worker.poll(&blocked, &key);
        tokio::pin!(slow);
        tokio::select! {
            result = &mut slow => panic!("unexpected early result {result:?}"),
            signal = timeout(WAIT, blocked.0.notified()) => signal.unwrap(),
        }
        timeout(WAIT, worker.poll(&feed, &key))
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(state(db).await, (boundary.clone(), 1000, None));
    assert_eq!(metrics.gauge("email_bounce_burst"), Some(1.0));
    drop(worker);
    drop(mail);

    let mail = sender(&settings, &keys);
    let worker = mail.bounce_worker();
    // Block the first suppression write AFTER the cursor update, then drop
    // the in-flight pass exactly as the API's shutdown select does.
    let mut blocker = db.begin().await.unwrap();
    sqlx::query("LOCK TABLE email_suppression IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    {
        let polling = worker.poll(&feed, &key);
        tokio::pin!(polling);
        let waiting = async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database()
                     AND usename='cp_api' AND wait_event_type='Lock' AND query LIKE '%mail_bounce_upsert%')"
                ).fetch_one(db).await.unwrap();
                if blocked {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        };
        tokio::select! {
            result = &mut polling => panic!("unexpected unblocked result {result:?}"),
            signal = timeout(WAIT, waiting) => signal.unwrap(),
        }
        // Outbox skips its tick while the bounce transaction owns the gate.
        assert!(matches!(
            timeout(Duration::from_secs(1), mail.poll()).await,
            Ok(Ok(MailPoll::Idle))
        ));
    }
    blocker.rollback().await.unwrap();
    assert_eq!(state(db).await, (boundary, 1000, None));
    timeout(WAIT, worker.poll(&feed, &key))
        .await
        .unwrap()
        .unwrap();
    let end = (page.len() + extra.len()).to_string();
    assert_eq!(state(db).await, (end.clone(), 1001, None));
    assert_eq!(metrics.gauge("email_bounce_burst"), Some(0.0));
    let mac = keys.suppression_mac("owner@example.test");
    let reason: String = sqlx::query_scalar(
        "SELECT reason FROM email_suppression WHERE address_hmac=$1 AND expires_at=created_at+interval '13 months'"
    ).bind(mac.as_slice()).fetch_one(db).await.unwrap();
    assert_eq!(reason, "complaint");

    // A replay refreshes one suppression without duplicating its HMAC.
    sqlx::query("UPDATE email_suppression SET expires_at=now() WHERE address_hmac=$1")
        .bind(mac.as_slice())
        .execute(db)
        .await
        .unwrap();
    sqlx::query("UPDATE email_bounce_cursor SET cursor=$1")
        .bind(page.len().to_string())
        .execute(db)
        .await
        .unwrap();
    worker.poll(&feed, &key).await.unwrap();
    assert_eq!(state(db).await, (end.clone(), 1001, None));
    let extended: bool =
        sqlx::query_scalar("SELECT expires_at>now() FROM email_suppression WHERE address_hmac=$1")
            .bind(mac.as_slice())
            .fetch_one(db)
            .await
            .unwrap();
    assert!(extended);
    sqlx::query("UPDATE email_bounce_cursor SET polled_at=now()-interval '2 hours'")
        .execute(db)
        .await
        .unwrap();
    file.append("{\"address\":\"malformed-canary\",\"reason\":\"complaint\"}\n");
    assert_eq!(
        worker.poll(&feed, &key).await,
        Err(PollError::Feed(FeedError::InvalidPage))
    );
    assert_eq!(state(db).await, (end, 1001, Some("invalid_page".into())));
    assert_eq!(metrics.gauge("email_bounce_poll_stale"), Some(1.0));
}
