use super::*;
use metrilark_testkit::recorder::Recorded;
use std::{io::Cursor, sync::Mutex};
use store::Snapshot;

#[derive(Default)]
struct State {
    cursor: String,
    success: Option<DateTime<Utc>>,
    error: Option<FeedError>,
    writes: BTreeMap<[u8; 32], Reason>,
}

#[derive(Default)]
struct Memory(Mutex<Option<State>>);
impl Memory {
    fn seeded() -> Self {
        Self(Mutex::new(Some(State::default())))
    }
    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(self
            .0
            .lock()
            .expect("lock")
            .as_mut()
            .expect("seeded provider"))
    }
}
impl Store for Memory {
    async fn load(&self, provider: &str) -> Result<Snapshot, ()> {
        assert_eq!(provider, "fake");
        let locked = self.0.lock().expect("lock");
        let s = locked.as_ref().ok_or(())?;
        Ok(Snapshot {
            cursor: s.cursor.clone().into(),
            polled_at: s.success,
            server_now: Utc::now(),
        })
    }

    async fn fail(&self, _: &str, _: &Snapshot, error: FeedError) -> Result<(), ()> {
        self.with(|s| s.error = Some(error));
        Ok(())
    }

    async fn commit(&self, _: &str, old: &Snapshot, batch: Batch) -> Result<DateTime<Utc>, ()> {
        let now = Utc::now();
        self.with(|s| {
            assert_eq!(s.cursor, old.cursor.expose_secret());
            assert_eq!(s.success, old.polled_at);
            s.writes.extend(batch.writes);
            s.success = Some(now);
            s.cursor = batch.next.expose_secret().to_owned();
            s.error = None;
        });
        Ok(now)
    }
}

/// Same seek and decode path as the stand, with no file or database required.
struct Fixture<'a>(&'a str);
impl Provider for Fixture<'_> {
    fn name(&self) -> &'static str {
        "fake"
    }
    async fn page(
        &self,
        key: &SecretString,
        pos: &SecretString,
        sink: &mut Sink<'_>,
    ) -> Result<PageEnd, FeedError> {
        assert_eq!(key.expose_secret(), "read-only-test-key");
        fake::decode(Cursor::new(self.0.as_bytes()), pos, sink).await
    }
}

fn keys() -> SessionKeys {
    SessionKeys::new(
        1,
        "fixture-master-key-00000000000000000000".into(),
        None,
        "fixture-suppression-key-000000000000000".into(),
    )
    .expect("fixture keys")
}

const CANARY: &str = "{\"address\":\"bounce.canary+test@GMAIL.COM\",\"reason\":\"hard_bounce\"}\n";

/// Fail even if the response was logged under a harmless-looking field name.
struct NoLogs;
impl tracing::Subscriber for NoLogs {
    fn enabled(&self, meta: &tracing::Metadata<'_>) -> bool {
        !meta.target().starts_with("tokio") && !meta.target().starts_with("runtime")
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        panic!("bounce response entered a trace span")
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {
        panic!("bounce response produced a trace event")
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn bounce_poll_vectors() {
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    let _no_logs = tracing::subscriber::set_default(NoLogs);
    let key = "read-only-test-key".into();
    let db = Memory::seeded();
    let secret = keys();
    poll(&db, &secret, &Fixture(CANARY), &key)
        .await
        .expect("first poll");
    let mac = secret.suppression_mac("bouncecanary@gmail.com");
    db.with(|s| {
        assert_eq!(s.writes, BTreeMap::from([(mac, Reason::HardBounce)]));
        s.cursor.clear(); // provider replays the page
    });
    poll(&db, &secret, &Fixture(CANARY), &key)
        .await
        .expect("replay");
    db.with(|s| assert_eq!(s.writes.len(), 1));

    let db = Memory::seeded();
    let mut feed: String = (0..LIMIT)
        .map(|i| format!("{{\"address\":\"owner{i}@example.test\",\"reason\":\"complaint\"}}\n"))
        .collect();
    let boundary = feed.len();
    feed.push_str(CANARY);
    poll(&db, &secret, &Fixture(&feed), &key)
        .await
        .expect("capped");
    db.with(|s| {
        assert_eq!(s.cursor, boundary.to_string());
        assert_eq!(s.writes.len(), LIMIT);
        assert!(s.writes.values().all(|r| *r == Reason::Complaint));
    });
    assert_eq!(recorded.gauge("email_bounce_burst"), Some(1.0));
    // Fresh adapter and session keys: only the store survives the restart.
    poll(&db, &keys(), &Fixture(&feed), &key)
        .await
        .expect("tail");
    db.with(|s| {
        assert_eq!(s.cursor, feed.len().to_string());
        assert_eq!(s.writes.len(), LIMIT + 1);
        assert_eq!(s.writes.get(&mac), Some(&Reason::HardBounce));
    });
    assert_eq!(recorded.gauge("email_bounce_burst"), Some(0.0));
    assert_eq!(recorded.gauge("email_bounce_poll_stale"), Some(0.0));
}

#[tokio::test]
async fn failures_never_advance_or_leak_pages() {
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    let _no_logs = tracing::subscriber::set_default(NoLogs);
    let key = "read-only-test-key".into();
    let secret = keys();
    let feed = Fixture(CANARY);
    assert_eq!(
        poll(&Memory::default(), &secret, &feed, &key).await,
        Err(PollError::Storage)
    );
    assert_eq!(recorded.gauge("email_bounce_poll_stale"), Some(1.0));
    let db = Memory::seeded();
    assert_eq!(
        poll(&db, &secret, &feed, &" ".into()).await,
        Err(PollError::Credentials)
    );
    let at = Utc::now() - STALE_AFTER;
    db.with(|s| s.success = Some(at));
    let bad = format!("{CANARY}{{\"address\":\"secret-canary\",\"reason\":\"complaint\"}}\n");
    assert_eq!(
        poll(&db, &secret, &Fixture(&bad), &key).await,
        Err(PollError::Feed(FeedError::InvalidPage))
    );
    db.with(|s| {
        assert!(s.writes.is_empty() && s.cursor.is_empty());
        assert_eq!(s.success, Some(at));
        assert_eq!(s.error, Some(FeedError::InvalidPage));
    });
    assert_eq!(recorded.gauge("email_bounce_poll_stale"), Some(1.0));
    assert_eq!(
        recorded.gauge("email_bounce_poll_last_success_timestamp_seconds"),
        Some(at.timestamp() as f64)
    );
    observe(Some(at), at + STALE_AFTER - chrono::Duration::seconds(1));
    assert_eq!(recorded.gauge("email_bounce_poll_stale"), Some(0.0));
    observe(Some(at), at + STALE_AFTER);
    assert_eq!(recorded.gauge("email_bounce_poll_stale"), Some(1.0));
}

#[tokio::test]
async fn duplicates_count_towards_the_limit_but_exactly_one_thousand_is_not_a_burst() {
    let response = CANARY.repeat(LIMIT);
    let batch = collect(
        &keys(),
        &Fixture(&response),
        &"read-only-test-key".into(),
        &"".into(),
    )
    .await
    .expect("exactly the fuse");
    assert_eq!(batch.seen, LIMIT);
    assert_eq!(batch.writes.len(), 1);
    assert!(!batch.burst);
}

#[tokio::test]
async fn smtp_gate_blocks_each_database_step_and_cancelled_waits_release_the_queue() {
    use crate::mail::{MailConfig, PgMail};
    use metrilark_core::config::PostgresSettings;

    let mail = PgMail::new(
        &PostgresSettings {
            host: "127.0.0.1".into(),
            port: 1,
            user: "cp_api".into(),
            database: "fixture".into(),
            max_connections: 1,
            acquire_timeout_ms: 100,
            password: Some("fixture".into()),
            password_file: None,
        },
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
        Arc::new(keys()),
    )
    .expect("mail");
    let worker = mail.bounce_worker();
    // A closed pool refuses instantly, so only the shared gate can block.
    mail.pool.close().await;
    let smtp = mail.gate.acquire().await.expect("SMTP gate");
    let old = Snapshot {
        cursor: "".into(),
        polled_at: None,
        server_now: Utc::now(),
    };
    let batch = Batch {
        next: "1".into(),
        writes: BTreeMap::new(),
        seen: 1,
        burst: false,
    };
    let wait = Duration::from_millis(10);
    assert!(
        tokio::time::timeout(wait, worker.load("fake"))
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(wait, worker.fail("fake", &old, FeedError::Unavailable))
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(wait, worker.commit("fake", &old, batch))
            .await
            .is_err()
    );
    drop(smtp);
    assert!(worker.load("fake").await.is_err());
    assert_eq!(mail.gate.available_permits(), 1);
}
