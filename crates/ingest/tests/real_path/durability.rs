//! E8 g/h through the real HTTP binary on its own TwoNode fixture.
use super::fixture::{
    Ingest, Scenario, Tenant, event_id, journal_admin, journal_options, journal_payloads,
};
use super::http::{Key, Post, open};
use super::{event, send};
use serde_json::Value;
use sqlx::PgPool;
use std::process::{Command, Output};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

fn docker(args: &[&str]) -> Output {
    let output = Command::new("docker")
        .args(args)
        .output()
        .expect("docker fixture command");
    assert!(
        output.status.success(),
        "docker {}: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn inspect(id: &str) -> Value {
    let output = docker(&["inspect", id]);
    let values: Vec<Value> = serde_json::from_slice(&output.stdout).expect("docker inspect JSON");
    assert_eq!(values.len(), 1, "exactly one fixture container");
    values.into_iter().next().expect("container")
}

/// Only the container serving this exact journal URL is allowed to identify
/// the pair. Neither a name prefix search nor a compose project is mutated.
struct Standby {
    primary: String,
    name: String,
    stopped: bool,
}

impl Standby {
    async fn owned(journal: &PgPool) -> Self {
        let hostname: String = sqlx::query_scalar("SELECT trim(pg_read_file('/etc/hostname'))")
            .fetch_one(journal)
            .await
            .expect("fixture container hostname");
        let hostname = hostname.trim();
        assert!(
            [12, 64].contains(&hostname.len())
                && hostname.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "Docker hostname"
        );
        let primary = inspect(hostname);
        let name = primary["Name"]
            .as_str()
            .expect("primary name")
            .trim_start_matches('/');
        let suffix = name
            .strip_prefix("metrilark-journal-e3-")
            .and_then(|name| name.strip_suffix("-primary"))
            .expect("owned E3 primary only");
        assert!(suffix.len() == 12 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(primary["State"]["Running"], true);
        let bindings = primary["NetworkSettings"]["Ports"]["5432/tcp"]
            .as_array()
            .expect("published port");
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0]["HostIp"], "127.0.0.1");
        assert_eq!(
            bindings[0]["HostPort"],
            journal_options("postgres").get_port().to_string()
        );
        let network = format!("metrilark-journal-e3-{suffix}");
        let standby_name = format!("{network}-standby");
        let standby = inspect(&standby_name);
        assert_eq!(standby["State"]["Running"], true);
        assert_eq!(standby["Config"]["Image"], primary["Config"]["Image"]);
        for container in [&primary, &standby] {
            let networks = container["NetworkSettings"]["Networks"]
                .as_object()
                .expect("networks");
            assert_eq!(networks.len(), 1);
            assert!(networks.contains_key(&network));
        }
        Self {
            primary: name.to_owned(),
            name: standby_name,
            stopped: false,
        }
    }

    fn stop(&mut self) {
        // Arm cleanup before the command: even a failed stop may have acted.
        self.stopped = true;
        docker(&["stop", "--time", "1", &self.name]);
    }

    async fn restore(&mut self, journal: &PgPool) {
        let barrier: String = sqlx::query_scalar("SELECT pg_current_wal_flush_lsn()::text")
            .fetch_one(journal)
            .await
            .expect("WAL flush before standby return");
        docker(&["start", &self.name]);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let synchronous: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_stat_replication WHERE application_name='journal_standby' AND state='streaming' AND sync_state='sync' AND flush_lsn >= $1::text::pg_lsn)")
                .bind(&barrier)
                .fetch_one(journal).await.expect("replica state");
            if synchronous {
                self.stopped = false;
                return;
            }
            assert!(
                Instant::now() < deadline,
                "standby never returned synchronous"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

impl Drop for Standby {
    fn drop(&mut self) {
        if !self.stopped {
            return;
        }
        // Drop also runs while unwinding. Use synchronous commands so the next
        // serial test cannot inherit a stopped replica after a panic.
        let started = Command::new("docker").args(["start", &self.name]).output();
        let deadline = Instant::now() + Duration::from_secs(30);
        if started.is_ok_and(|output| output.status.success()) {
            while Instant::now() < deadline {
                let ready = Command::new("docker").args([
                    "exec", &self.primary, "psql", "-X", "-qAt", "-U", "postgres", "-d", "postgres", "-c",
                    "SELECT count(*) FROM pg_stat_replication WHERE application_name='journal_standby' AND state='streaming' AND sync_state='sync'",
                ]).output();
                if ready.is_ok_and(|output| output.status.success() && output.stdout == b"1\n") {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        eprintln!("owned E3 standby restoration failed: {}", self.name);
    }
}

async fn sync_rep(journal: &PgPool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE usename='ingest_writer' AND wait_event='SyncRep' AND query='COMMIT'")
            .fetch_one(journal).await.expect("writer COMMIT wait");
        if waiting == 1 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the real writer never waited in COMMIT/SyncRep"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn warm(ingest: &Ingest, tenant: &Tenant) {
    let reply = send(
        ingest,
        Key::Backend(&tenant.backend_secret),
        event(&event_id("warm"), "purchase"),
    )
    .await;
    assert_eq!(reply.status, 202, "{}", reply.body);
    assert_eq!(reply.outcome(), "accepted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the owned TwoNode fixture of scripts/ci/ingest_real_path.py"]
async fn killed_ingest_in_sync_rep_has_no_ack_and_retries_as_duplicate() {
    let _time = Scenario::new("killed_ingest_in_sync_rep_has_no_ack_and_retries_as_duplicate");
    let journal = journal_admin().await;
    let tenant = Tenant::new().await;
    let ingest = Ingest::start(None).await;
    warm(&ingest, &tenant).await;
    let mut standby = Standby::owned(&journal).await;
    standby.stop();
    let id = event_id("killed-sync-rep");
    let body = event(&id, "purchase");
    let mut stream = open(
        ingest.addr,
        Post {
            key: Key::Backend(&tenant.backend_secret),
            forwarded_for: None,
            body: body.clone(),
        },
    )
    .await;
    sync_rep(&journal).await;
    let mut bytes = Vec::new();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), stream.read_buf(&mut bytes))
            .await
            .is_err(),
        "no HTTP response before the synchronous ACK: {bytes:?}"
    );
    ingest.kill();
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut bytes))
        .await
        .expect("killed ingest closes HTTP");
    if let Err(error) = read {
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    }
    assert!(
        bytes.is_empty(),
        "SIGKILL must not send an HTTP ACK: {bytes:?}"
    );
    standby.restore(&journal).await;
    let restarted = Ingest::start(None).await;
    assert_eq!(
        journal_payloads(&journal, &id).await.len(),
        1,
        "COMMIT persisted exactly once before retry"
    );
    let repeated = send(&restarted, Key::Backend(&tenant.backend_secret), body).await;
    assert_eq!(repeated.status, 202, "{}", repeated.body);
    assert_eq!(repeated.outcome(), "duplicate");
    assert_eq!(
        journal_payloads(&journal, &id).await.len(),
        1,
        "retry cannot append another record"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the owned TwoNode fixture of scripts/ci/ingest_real_path.py"]
async fn exhausted_real_writer_pool_is_transient_503_and_recovers() {
    let _time = Scenario::new("exhausted_real_writer_pool_is_transient_503_and_recovers");
    let journal = journal_admin().await;
    let tenant = Tenant::new().await;
    let ingest = Ingest::configured(&[
        ("METRILARK__JOURNAL_DB__MAX_CONNECTIONS", "1"),
        ("METRILARK__JOURNAL_DB__ACQUIRE_TIMEOUT_MS", "250"),
    ])
    .await;
    warm(&ingest, &tenant).await;
    let mut standby = Standby::owned(&journal).await;
    standby.stop();
    let held_id = event_id("pool-holder");
    let mut holder = open(
        ingest.addr,
        Post {
            key: Key::Backend(&tenant.backend_secret),
            forwarded_for: None,
            body: event(&held_id, "purchase"),
        },
    )
    .await;
    sync_rep(&journal).await;
    let refused_id = event_id("pool-refused");
    let refused_body = event(&refused_id, "purchase");
    let reply = send(
        &ingest,
        Key::Backend(&tenant.backend_secret),
        refused_body.clone(),
    )
    .await;
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(reply.code(), "temporarily_unavailable");
    let retry: u16 = reply
        .retry_after
        .as_deref()
        .expect("Retry-After")
        .parse()
        .expect("seconds");
    assert!(
        (4..=6).contains(&retry),
        "transient class, observed {retry}"
    );
    assert_eq!(
        ingest.metric(&[
            "ingest_responses_total{",
            "status=\"503\"",
            "reason=\"pool_exhausted\""
        ]),
        Some(1.0)
    );
    assert!(journal_payloads(&journal, &refused_id).await.is_empty());
    standby.restore(&journal).await;
    let mut raw = String::new();
    tokio::time::timeout(Duration::from_secs(5), holder.read_to_string(&mut raw))
        .await
        .expect("holder completes after replica return")
        .expect("holder response");
    assert!(raw.starts_with("HTTP/1.1 202"), "{raw}");
    assert_eq!(journal_payloads(&journal, &held_id).await.len(), 1);
    let recovered = send(&ingest, Key::Backend(&tenant.backend_secret), refused_body).await;
    assert_eq!(recovered.status, 202, "{}", recovered.body);
    assert_eq!(recovered.outcome(), "accepted");
    assert_eq!(journal_payloads(&journal, &refused_id).await.len(), 1);
}
