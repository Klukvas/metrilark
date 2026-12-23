use chrono::{DateTime, Duration as Span, Utc};
use metrilark_ingestion::budget_sampler::{AuditThresholds, SamplerConfig, SamplerTimings};
use metrilark_ingestion::journal_lifecycle::{
    ACTOR_PROGRAM, ActorFuture, ActorOutput, LifecyclePools, LifecycleTimings, Node, ReadbackActor,
    business_hour, floor_hour,
};
use metrilark_ingestion::journal_readback::ActorPhase;
use metrilark_ingestion::journal_runtime::{
    Maintenance, Rounds, TaskEvent, dedicated_pool, maintenance_with_sink_and_due_anchors,
    sampler_with_sink,
};
use serde_json::Value;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{PgPool, Row};
use std::future::Future;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};
use uuid::Uuid;

pub type Events = Arc<Mutex<Vec<Value>>>;

pub fn options(name: &str) -> PgConnectOptions {
    PgConnectOptions::from_str(
        &std::env::var(name).unwrap_or_else(|_| panic!("{name}: run journal_runtime.py")),
    )
    .expect("url")
    .ssl_mode(PgSslMode::Disable)
}

pub async fn admin() -> PgPool {
    PgPoolOptions::new()
        .max_connections(3)
        .connect_with(options("METRILARK_E5_ADMIN_URL"))
        .await
        .expect("admin")
}

fn maint_pool(name: &str) -> PgPool {
    dedicated_pool(options(name), Duration::from_secs(10))
}

pub struct Running {
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), ()>>,
    pub events: Events,
    pub application_name: Option<String>,
}

impl Running {
    pub async fn stop(self) {
        self.stop_with_bound(Duration::from_secs(60))
            .await
            .expect("stop");
    }

    pub async fn stop_with_bound(mut self, bound: Duration) -> Result<(), &'static str> {
        let signalled = self.stop.send(()).is_ok();
        match timeout(bound, &mut self.task).await {
            Ok(Ok(Ok(()))) if signalled => Ok(()),
            Ok(_) => Err("runtime stop failed"),
            Err(_) => {
                self.task.abort();
                match self.task.await {
                    Ok(_) | Err(_) => Err("runtime stop timed out; task terminated"),
                }
            }
        }
    }
}

/// Each event as the process logs it: a catalog line with the code in
/// `code` (4-08 S6), or the closed JSON line a lifecycle event still writes
/// to stderr, with the code in `event`.
fn record(events: Events) -> impl FnMut(TaskEvent<'_>) + Send + 'static {
    move |event| {
        let value = if let TaskEvent::Lifecycle(lifecycle) = event {
            let value: Value = serde_json::from_str(&lifecycle.json_line()).expect("event json");
            assert_eq!(value["event"], event.code());
            assert_eq!(value["level"], event.level());
            value
        } else {
            let mut lines = crate::task_log::logged(|| event.log());
            assert_eq!(lines.len(), 1, "{lines:?}");
            let value = lines.remove(0);
            assert_eq!(value["code"], event.code());
            assert_eq!(value["level"], event.level().to_ascii_uppercase());
            value
        };
        assert!(
            [
                "budget_sampler",
                "journal_cleanup",
                "journal_lifecycle",
                "journal_runtime"
            ]
            .contains(&event.task())
        );
        events.lock().expect("events").push(value);
    }
}

pub fn sampler() -> Running {
    let config = SamplerConfig::new("runtime-test", Some("42949672960"))
        .expect("config")
        .with_test_overrides(
            SamplerTimings {
                cycle: Duration::from_millis(100),
                key_refresh: Duration::from_secs(1),
                closed_key_every: Duration::from_secs(1),
                audit_every: Duration::from_secs(60),
            },
            20_000,
            64 * 1024 * 1024,
            AuditThresholds {
                mismatch_permille: 200,
                min_compare_bytes: 1 << 30,
            },
        )
        .expect("overrides");
    let (stop, stopped) = oneshot::channel();
    let events = Events::default();
    let task = tokio::spawn(sampler_with_sink(
        options("METRILARK_RUNTIME_SAMPLER_URL"),
        config,
        dedicated_pool(
            options("METRILARK_RUNTIME_SAMPLER_URL"),
            Duration::from_secs(1),
        ),
        async move {
            stopped.await.expect("stop");
            "shutdown"
        },
        record(events.clone()),
    ));
    Running {
        stop,
        task,
        events,
        application_name: None,
    }
}

pub fn maintenance(rounds: Rounds, anchors: Vec<(DateTime<Utc>, DateTime<Utc>)>) -> Running {
    maintenance_configured(rounds, anchors, false)
}

pub fn blocked_maintenance() -> Running {
    maintenance_configured(Rounds::ForwardOnly, vec![], true)
}

fn maintenance_configured(
    rounds: Rounds,
    anchors: Vec<(DateTime<Utc>, DateTime<Utc>)>,
    blockable: bool,
) -> Running {
    let application_name = format!("runtime-maint-{}", Uuid::new_v4());
    let pool = |name| {
        dedicated_pool(
            options(name).application_name(&application_name),
            Duration::from_secs(10),
        )
    };
    let parts = Maintenance {
        cleanup: pool("METRILARK_E5_MAINT_URL"),
        lifecycle: LifecyclePools {
            primary: primary_pool(&application_name, blockable),
            detach: pool("METRILARK_E5_MAINT_URL"),
            standby: pool("METRILARK_E5_STANDBY_MAINT_URL"),
        },
        rounds,
        timings: LifecycleTimings {
            tick: Duration::from_secs(1),
            ..LifecycleTimings::PRODUCTION
        },
    };
    let (stop, stopped) = oneshot::channel();
    let events = Events::default();
    let task = tokio::spawn(maintenance_with_sink_and_due_anchors(
        parts,
        async move {
            stopped.await.expect("stop");
            "shutdown"
        },
        record(events.clone()),
        anchors,
    ));
    Running {
        stop,
        task,
        events,
        application_name: Some(application_name),
    }
}

fn primary_pool(application_name: &str, blockable: bool) -> PgPool {
    if blockable {
        let options = options("METRILARK_E5_MAINT_URL")
            .application_name(application_name)
            .options([
                ("lock_timeout", "60s"),
                ("statement_timeout", "60s"),
                ("transaction_timeout", "60s"),
            ]);
        dedicated_pool(options, Duration::from_secs(10))
    } else {
        dedicated_pool(
            options("METRILARK_E5_MAINT_URL").application_name(application_name),
            Duration::from_secs(10),
        )
    }
}

pub async fn poll<F, Fut>(mut probe: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    timeout(Duration::from_secs(60), async {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        loop {
            if probe().await {
                break;
            }
            tick.tick().await;
        }
    })
    .await
    .expect("condition within 60 seconds");
}

pub fn has_event(events: &Events, code: &str) -> bool {
    events
        .lock()
        .expect("events")
        .iter()
        .any(|event| event["event"] == code || event["code"] == code)
}

pub async fn count(admin: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(admin)
        .await
        .expect("count")
}

pub async fn now(admin: &PgPool) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(admin)
        .await
        .expect("clock")
}

/// A due pair of empty key leaves `back` hours ago; rounds over rows are E5's subject.
pub async fn create_pair(admin: &PgPool, back: i64) -> DateTime<Utc> {
    let hour = floor_hour(now(admin).await) - Span::hours(back);
    let pool = maint_pool("METRILARK_E5_MAINT_URL");
    for (parent, at) in [
        ("dedup_event_key", hour),
        ("dedup_business_key", business_hour(hour)),
    ] {
        sqlx::query("SELECT journal.lifecycle_create_leaf($1, $2)")
            .bind(parent)
            .bind(at)
            .execute(&pool)
            .await
            .expect("pair leaf");
    }
    pool.close().await;
    hour
}

/// Reset only this disposable fixture's forward horizon before starting runtime.
pub async fn clear_forward_leaves(admin: &PgPool) {
    let names: Vec<String> = sqlx::query_scalar("SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_inherits h ON h.inhrelid = c.oid WHERE h.inhparent IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, 'journal.dedup_business_key'::regclass) AND n.nspname = 'journal_part' AND substring(pg_get_expr(c.relpartbound, c.oid), '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz >= date_trunc('hour', clock_timestamp())")
        .fetch_all(admin).await.expect("forward fixture leaves");
    for name in names {
        assert!(
            name.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP TABLE journal_part.{name}"
        )))
        .execute(admin)
        .await
        .expect("reset fixture forward horizon");
    }
}

pub async fn clear_next_hour(admin: &PgPool) {
    clear_future_hour(admin, 1).await;
}

pub async fn clear_future_hour(admin: &PgPool, offset: i64) {
    let hour = floor_hour(now(admin).await) + Span::hours(offset);
    let rows = sqlx::query("SELECT c.oid::bigint, n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_inherits h ON h.inhrelid = c.oid WHERE h.inhparent IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, 'journal.dedup_business_key'::regclass) AND n.nspname = 'journal_part' AND pg_get_expr(c.relpartbound, c.oid) LIKE '%' || to_char($1::timestamptz AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24') || ':%'")
        .bind(hour).fetch_all(admin).await.expect("next leaves");
    for row in rows {
        let name: String = row.get("relname");
        assert!(
            name.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP TABLE journal_part.{name}"
        )))
        .execute(admin)
        .await
        .expect("remove fixture leaf");
    }
}

pub struct DockerActor;
impl ReadbackActor for DockerActor {
    fn run(
        &self,
        node: Node,
        operation_id: Uuid,
        phase: ActorPhase,
        bound: Duration,
    ) -> ActorFuture<'_> {
        let key = match node {
            Node::Primary => "METRILARK_E5_PRIMARY_CONTAINER",
            Node::Standby => "METRILARK_E5_STANDBY_CONTAINER",
        };
        let container = std::env::var(key).expect("container");
        Box::pin(async move {
            let output = timeout(
                bound,
                tokio::process::Command::new("docker")
                    .args([
                        "exec",
                        "-u",
                        "postgres",
                        &container,
                        ACTOR_PROGRAM,
                        &operation_id.to_string(),
                        phase.as_str(),
                    ])
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .map_err(|_| "actor_timeout")?
            .map_err(|_| "actor_spawn")?;
            Ok(ActorOutput {
                exit_code: output.status.code().unwrap_or(-1),
                stdout: output.stdout,
            })
        })
    }
}

pub fn enabled() -> Rounds {
    Rounds::Enabled {
        primary: Arc::new(DockerActor),
        standby: Arc::new(DockerActor),
    }
}

pub fn instant() -> Instant {
    Instant::now()
}

pub fn event_count(events: &Events, code: &str) -> usize {
    events
        .lock()
        .expect("events")
        .iter()
        .filter(|event| event["event"] == code || event["code"] == code)
        .count()
}

pub async fn forward_pass(admin: &PgPool, events: &Events) {
    let before = event_count(events, "journal_lifecycle_leaf_created");
    clear_next_hour(admin).await;
    poll(|| async { event_count(events, "journal_lifecycle_leaf_created") > before }).await;
}

/// What the task sessions and events looked like, for an assertion message.
pub async fn diagnose(admin: &PgPool, application_name: &str, events: &Events) -> String {
    let sessions: Vec<String> = sqlx::query_scalar(
        "SELECT format('%s/%s/%s/%s', a.state, a.wait_event_type, a.wait_event, left(a.query, 90)) FROM pg_stat_activity a WHERE a.application_name = $1 ORDER BY a.pid",
    )
    .bind(application_name)
    .fetch_all(admin)
    .await
    .expect("task sessions");
    let codes: Vec<String> = events
        .lock()
        .expect("events")
        .iter()
        .map(|event| event.to_string())
        .collect();
    format!("sessions={sessions:?} events={codes:?}")
}
