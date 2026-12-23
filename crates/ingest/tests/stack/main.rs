//! `ingest` and `worker` as processes on an empty two-node journal (2-30).
//!
//! The journal of the fixture is migrated and bootstrapped, nothing more: no
//! leaf, no budget snapshot. Only the two binaries can make it accept an
//! event. The worker creates the leaves, the sampler inside `ingest` writes
//! the snapshot, and a stop of both leaves no session behind.
//!
//! Needs the fixture of `scripts/ci/ingest_stack.py`. Nothing is skipped
//! without it.
// The fixture serves the `real_path` tests too; this target uses a part of it.
#[allow(dead_code)]
#[path = "../real_path/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "../real_path/http.rs"]
mod http;

use fixture::{
    Ingest, Tenant, control_options, env, event_id, journal_admin, journal_options,
    journal_payloads, options, stop_cleanly,
};
use http::{Key, Post, post};
use metrilark_testkit::Process;
use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::time::Instant;

const LEAVES: &str = "SELECT count(*) FROM pg_inherits WHERE inhparent IN \
     ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, \
      'journal.dedup_business_key'::regclass)";
/// Parents that have the leaf of the current UTC hour.
const PARENTS_OPEN_NOW: &str = "SELECT count(DISTINCT h.inhparent) FROM pg_inherits h \
     JOIN pg_class c ON c.oid = h.inhrelid \
     WHERE h.inhparent IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, \
                           'journal.dedup_business_key'::regclass) \
       AND pg_get_expr(c.relpartbound, c.oid) LIKE 'FOR VALUES FROM (''' \
           || to_char(date_trunc('hour', clock_timestamp() AT TIME ZONE 'UTC'), 'YYYY-MM-DD HH24') \
           || ':00:00+00'') TO %'";
/// Parents with the whole 72 hours ahead (a new hour may start meanwhile).
const PARENTS_WITH_72_HOURS: &str = "SELECT count(*) FROM (SELECT inhparent FROM pg_inherits \
     WHERE inhparent IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, \
                         'journal.dedup_business_key'::regclass) \
     GROUP BY inhparent HAVING count(*) >= 72) parents";
/// The sampler of `ingest` on `(10601, 5)` and the lifecycle of `worker` on
/// `(10601, 3)`, each on the session its binary opened for it.
const LEADERS: &str = "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
     WHERE l.locktype = 'advisory' AND l.classid = 10601 AND l.objsubid = 2 AND l.granted \
       AND ((l.objid = 5 AND a.usename = 'budget_sampler' \
             AND a.application_name = 'metrilark-journal_sampler_db') \
         OR (l.objid = 3 AND a.usename = 'journal_maint' \
             AND a.application_name = 'metrilark-journal_maint_db'))";
const JOB_SESSIONS: &str = "SELECT count(*) FROM pg_stat_activity \
     WHERE usename IN ('budget_sampler', 'journal_maint')";
const WRITTEN_AT: &str = "SELECT written_at FROM journal.budget_snapshot WHERE scope = 'global'";

async fn count(pool: &PgPool, query: &'static str) -> i64 {
    sqlx::query_scalar(query)
        .fetch_one(pool)
        .await
        .expect("count")
}

/// Quota cells of one organization published by the current sampler cycle.
async fn current_quota_cells(pool: &PgPool, organization: uuid::Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM journal.budget_snapshot \
         WHERE scope = 'quota' AND organization_id = $1 \
         AND written_at = (SELECT written_at FROM journal.budget_snapshot WHERE scope = 'global')",
    )
    .bind(organization)
    .fetch_one(pool)
    .await
    .expect("quota cells")
}

async fn wait_for<F, Fut>(what: &str, limit: Duration, mut reached: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + limit;
    while !reached().await {
        assert!(Instant::now() < deadline, "{what}: not within {limit:?}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// The `worker` binary under the logins a deployment gives it: `cp_janitor`
/// and, on both journal nodes, `journal_maint`.
struct Worker {
    process: Process,
    ops: SocketAddr,
}

impl Worker {
    fn start() -> Self {
        let binary = env("METRILARK_STACK_WORKER_BIN");
        let mut command = metrilark_testkit::command(&binary);
        command
            // The analytics store stays unreachable: nothing here needs it.
            .envs(metrilark_testkit::UNREACHABLE_DEPENDENCIES.iter().copied())
            .env("METRILARK__WORKER__OPS_LISTEN_ADDR", "127.0.0.1:0");
        // HEAD worker (3-01) embeds `[collector_db]` and requires that login.
        // N-1 binaries reject the unknown section (`deny_unknown_fields`). Compat
        // overwrites this harness onto the archive, so only inject when the
        // binary embeds the section marker from `config/default.toml`.
        let knows_collector = binary_embeds_collector_db(&binary);
        if !knows_collector {
            // HEAD testkit may put collector_db in UNREACHABLE_DEPENDENCIES.
            for key in [
                "METRILARK__COLLECTOR_DB__HOST",
                "METRILARK__COLLECTOR_DB__PORT",
                "METRILARK__COLLECTOR_DB__USER",
                "METRILARK__COLLECTOR_DB__DATABASE",
                "METRILARK__COLLECTOR_DB__PASSWORD",
            ] {
                command.env_remove(key);
            }
        }
        let mut sections: Vec<(&str, PgConnectOptions)> = vec![
            ("CONTROL_DB", control_options("cp_janitor")),
            ("JOURNAL_MAINT_DB", journal_options("journal_maint")),
            // The synchronous standby; only the worker logs in there.
            (
                "JOURNAL_MAINT_STANDBY_DB",
                options(&env("METRILARK_REAL_JOURNAL_STANDBY_URL"), "journal_maint"),
            ),
        ];
        if knows_collector {
            sections.insert(1, ("COLLECTOR_DB", control_options("cp_collector")));
        }
        for (section, options) in &sections {
            command
                .env(format!("METRILARK__{section}__HOST"), options.get_host())
                .env(
                    format!("METRILARK__{section}__PORT"),
                    options.get_port().to_string(),
                )
                .env(
                    format!("METRILARK__{section}__USER"),
                    options.get_username(),
                )
                .env(
                    format!("METRILARK__{section}__DATABASE"),
                    options.get_database().expect("database"),
                )
                .env(format!("METRILARK__{section}__PASSWORD"), "unused-trust");
        }
        let process = Process::spawn(command);
        let ops = process.listener_addr("ops");
        Self { process, ops }
    }

    fn metrics(&self) -> String {
        let (status, body) = metrilark_testkit::get(self.ops, "/metrics");
        assert_eq!(status, 200, "{body}");
        body
    }

    /// The readiness report: which dependencies of the worker answer.
    fn readiness(&self) -> serde_json::Value {
        let (_, body) = metrilark_testkit::get(self.ops, "/readyz");
        serde_json::from_str(&body).unwrap_or_else(|_| panic!("readiness: {body}"))
    }

    /// SIGTERM, then the journal task events of the binary.
    fn stop(mut self) -> Vec<serde_json::Value> {
        let stopped = stop_cleanly(&mut self.process, "worker");
        assert!(
            stopped
                .iter()
                .any(|event| event["code"] == "journal_runtime_stopping"),
            "the maintenance stopped by itself: {stopped:?}"
        );
        stopped
    }
}

/// True when the worker binary embeds the 3-01 `[collector_db]` defaults section.
fn binary_embeds_collector_db(path: &str) -> bool {
    const MARKER: &[u8] = b"[collector_db]";
    std::fs::read(path)
        .map(|bytes| bytes.windows(MARKER.len()).any(|window| window == MARKER))
        .unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/ingest_stack.py"]
async fn ingest_and_worker_open_an_empty_journal_for_events() {
    let journal = journal_admin().await;
    assert_eq!(
        count(&journal, LEAVES).await,
        0,
        "no leaf before the worker"
    );
    assert_eq!(
        count(&journal, "SELECT count(*) FROM journal.budget_snapshot").await,
        0,
        "no snapshot before ingest"
    );

    let worker = Worker::start();
    wait_for(
        "the worker creates the leaves of the current hour",
        Duration::from_secs(60),
        || async { count(&journal, PARENTS_OPEN_NOW).await == 3 },
    )
    .await;

    // Returns once ingestion reads a fresh snapshot: only its sampler writes one.
    let ingest = Ingest::start(None).await;
    wait_for(
        "the sampler and the lifecycle lead at the same time",
        Duration::from_secs(30),
        || async { count(&journal, LEADERS).await == 2 },
    )
    .await;
    let first: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(WRITTEN_AT)
        .fetch_one(&journal)
        .await
        .expect("snapshot");
    wait_for(
        "the snapshot is rewritten",
        Duration::from_secs(20),
        || async {
            let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(WRITTEN_AT)
                .fetch_one(&journal)
                .await
                .expect("snapshot");
            now > first
        },
    )
    .await;

    let tenant = Tenant::new().await;
    // The organization does not exist until this moment, so the fresh snapshot
    // has no quota cells for it. Admission keeps that unknown (503) until the
    // sampler's next control-plane read publishes the twelve cells. That read
    // is at most a minute behind.
    let organization: uuid::Uuid =
        sqlx::query_scalar("SELECT organization_id FROM public.project WHERE id = $1")
            .bind(tenant.project)
            .fetch_one(&tenant.admin)
            .await
            .expect("organization");
    wait_for(
        "the sampler publishes the new organization's quota grid",
        Duration::from_secs(90),
        || async { current_quota_cells(&journal, organization).await == 12 },
    )
    .await;
    let id = event_id("stack");
    let reply = post(
        ingest.addr,
        Post {
            key: Key::Backend(&tenant.backend_secret),
            forwarded_for: None,
            body: json!({
                "schema_version": 1,
                "event_id": id,
                "name": "purchase",
                "occurred_at": chrono::Utc::now()
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            }),
        },
    )
    .await;
    assert_eq!(reply.status, 202, "{}", reply.body);
    assert_eq!(reply.outcome(), "accepted");
    assert_eq!(journal_payloads(&journal, &id).await.len(), 1);
    let schema: String = sqlx::query_scalar(
        "SELECT c.relnamespace::regnamespace::text FROM journal.event e \
         JOIN pg_class c ON c.oid = e.tableoid WHERE e.event_id = $1",
    )
    .bind(&id)
    .fetch_one(&journal)
    .await
    .expect("leaf of the event");
    assert_eq!(schema, "journal_part", "the row is in a leaf of the worker");

    wait_for(
        "the worker keeps 72 hours of leaves ahead",
        Duration::from_secs(180),
        || async { count(&journal, PARENTS_WITH_72_HOURS).await == 3 },
    )
    .await;
    wait_for(
        "the cleanup has passed",
        Duration::from_secs(90),
        || async {
            worker.metrics().lines().any(|line| {
                line.starts_with("journal_task_last_success_timestamp_seconds{")
                    && line.contains("task=\"journal_cleanup\"")
            })
        },
    )
    .await;
    assert_eq!(
        count(
            &journal,
            "SELECT count(*) FROM journal.journal_meta WHERE privacy_closed_at IS NOT NULL"
        )
        .await,
        0,
        "forward-only maintenance never closes ingestion"
    );

    // The worker reports the journal as its maintenance logs in; the analytics
    // store is away here, so the report as a whole is not ready. The first
    // report opens the probe's own sessions, which may take longer than one
    // probe.
    wait_for(
        "the worker reports its journal and control plane logins",
        Duration::from_secs(15),
        || async {
            let checks = worker.readiness()["checks"].clone();
            checks["journal_maint_db"] == "ok" && checks["control_db"] == "ok"
        },
    )
    .await;
    let checks = worker.readiness()["checks"].clone();
    for foreign in ["journal_db", "journal_maint_standby_db"] {
        assert!(checks.get(foreign).is_none(), "{foreign} in {checks}");
    }

    let ingest_events = ingest.stop();
    let worker_events = worker.stop();
    for (binary, events) in [("ingest", &ingest_events), ("worker", &worker_events)] {
        // Catalog lines spell the level in capitals, lifecycle lines do not.
        let errors: Vec<_> = events
            .iter()
            .filter(|event| {
                event["level"]
                    .as_str()
                    .is_some_and(|level| level.eq_ignore_ascii_case("error"))
            })
            .collect();
        assert!(errors.is_empty(), "{binary} reported: {errors:?}");
    }
    wait_for(
        "the stop leaves no journal session and no leader lock",
        Duration::from_secs(15),
        || async { count(&journal, JOB_SESSIONS).await == 0 },
    )
    .await;
}
