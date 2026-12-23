//! Frozen single-candidate runner. Emits every scheduled request, never subsamples.
#[path = "../batch.rs"]
mod batch;
#[path = "../timestamp.rs"]
mod timestamp;
use batch::Batch;
use serde_json::{Value, json};
use sqlx::{Connection, Executor, PgPool, Row};
use std::{
    collections::HashSet,
    error::Error,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use timestamp::Timestamp;
use tokio::{
    task::JoinSet,
    time::{Instant, sleep_until, timeout_at},
};
type Failure = Box<dyn Error + Send + Sync>;

unsafe extern "C" {
    fn getppid() -> i32;
}

fn start_parent_watchdog() -> Result<(), Failure> {
    use std::io::{Read, Write};
    let expected: i32 = std::env::var("JOURNAL_CAPACITY_PARENT_PID")?.parse()?;
    // The launcher supplies its PID before spawn, so an already orphaned runner
    // cannot accept its reparented PID as the legitimate owner.
    if expected <= 1 || unsafe { getppid() } != expected {
        return Err("launcher parent changed before runner start".into());
    }
    std::thread::spawn(move || {
        let mut byte = [0u8; 1];
        loop {
            match std::io::stdin().read(&mut byte) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                _ => {
                    let _ = writeln!(
                        std::io::stderr(),
                        "{}",
                        json!({"type":"watchdog", "status":"INVALID", "reason":"launcher pipe closed/changed; terminating runner"})
                    );
                    // Exit closes connections and the runtime before further arrivals.
                    std::process::exit(2);
                }
            }
        }
    });
    Ok(())
}

fn utc_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_micros() as u64
}
fn elapsed_us(start: Instant) -> u64 {
    start.elapsed().as_micros() as u64
}
fn milliseconds(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

#[derive(Clone)]
struct Context {
    pool: PgPool,
    run: String,
    freeze: String,
    roster: String,
    phase: String,
    batch: usize,
    baseline: Instant,
    utc: u64,
    ordinal_base: u64,
    minimum_existing_slot: u64,
    interval_us: u64,
    offered_eps: u64,
    overlap: Option<Arc<tokio::sync::Barrier>>,
}

async fn request(context: Context, index: u64) -> Value {
    let scheduled_us = index * context.interval_us;
    let batch_data = Batch::new(
        context.batch,
        context.ordinal_base + index,
        context.minimum_existing_slot,
    );
    let lookup_keys = batch_data.lookup_keys();
    // Synthetic complete body/cleaning precedes the actual received_at sample.
    let received_us = elapsed_us(context.baseline);
    let received_utc = utc_us();
    let received = Instant::now();
    let begin_deadline = received + Duration::from_secs(2);
    let ack_deadline = received + Duration::from_secs(25);
    let mut row = json!({"request_id":index,"ordinal":context.ordinal_base+index,"run_id":context.run,"freeze_id":context.freeze,
        "roster_id":context.roster,"phase":context.phase,"batch":context.batch,
        "scheduled_us":scheduled_us,"scheduled_utc_us":context.utc+scheduled_us,
        "received_us":received_us,"received_utc_us":null,"body_utc_us":received_utc,
        "offered_eps":context.offered_eps,"interval_us":context.interval_us,"begin_us":null,
        "begin_utc_us":null,"commit_us":null,"commit_utc_us":null,"pid":null,
        "result_us":null,"result_utc_us":null,"outcome":"reject","discarded":false,
        "commit_started":false,"failure_stage":"pool","error":null,"pool_ms":null,
        "advisory_ms":null,"lookup_ms":null,"insert_ms":null,"sync_commit_ms":null,"barrier_ms":null,
        "name_groups_per_packet":1,"offered_event_keys":batch_data.identifiers,"offered_business_keys":batch_data.business_keys,
        "new_events":0,"duplicate_events":0,"business_tags":0,"offered_existing_candidates":batch_data.existing_candidates});
    let acquired = tokio::time::timeout_at(begin_deadline, context.pool.acquire()).await;
    let mut connection = match acquired {
        Ok(Ok(connection)) => connection,
        other => {
            row["error"] = json!(format!("BEGIN2s/pool: {other:?}"));
            row["pool_ms"] = json!(milliseconds(received));
            row["result_us"] = json!(elapsed_us(context.baseline));
            row["result_utc_us"] = json!(utc_us());
            return row;
        }
    };
    row["pool_ms"] = json!(milliseconds(received));
    let work = async {
        row["failure_stage"] = json!("begin");
        let mut transaction = tokio::time::timeout_at(begin_deadline, connection.begin())
            .await
            .map_err(|_| sqlx::Error::Protocol("server-confirmed BEGIN2s deadline".into()))??;
        row["begin_us"] = json!(elapsed_us(context.baseline));
        row["begin_utc_us"] = json!(utc_us());
        transaction
            .execute("SET LOCAL statement_timeout='5s'")
            .await?;
        row["failure_stage"] = json!("advisory");
        let start = Instant::now();
        let primary_received: i64 = sqlx::query_scalar("SELECT journal.lock_keys_received($1)")
            .bind(&batch_data.hashes)
            .fetch_one(&mut *transaction)
            .await?;
        row["received_utc_us"] = json!(primary_received);
        row["advisory_ms"] = json!(milliseconds(start));
        row["pid"] = json!(
            sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
                .fetch_one(&mut *transaction)
                .await?
        );
        let start = Instant::now();
        row["failure_stage"] = json!("lookup");
        // One group per environment/source or environment/name; exact binary UTC bounds.
        let environment: String = sqlx::query_scalar("SELECT md5($1::text)::uuid::text")
            .bind(&batch_data.environment)
            .fetch_one(&mut *transaction)
            .await?;
        let event_lower = Timestamp(primary_received - 96 * 3_600_000_000);
        let business_lower = Timestamp(primary_received - 168 * 3_600_000_000);
        let upper = Timestamp(primary_received + 3_600_000_000);
        let found = sqlx::query(include_str!("../../sql/event_c.sql"))
            .bind(&environment)
            .bind(2i16)
            .bind(&lookup_keys.identifiers)
            .bind(event_lower)
            .bind(upper)
            .fetch_all(&mut *transaction)
            .await?;
        let found_ids: HashSet<String> = found.iter().map(|r| r.get("event_id")).collect();
        let mut found_tags = HashSet::<Vec<u8>>::new();
        if !lookup_keys.business.is_empty() {
            let found = sqlx::query(include_str!("../../sql/business_c.sql"))
                .bind(&environment)
                .bind("purchase")
                .bind(&lookup_keys.business)
                .bind(business_lower)
                .bind(upper)
                .fetch_all(&mut *transaction)
                .await?;
            found_tags = found.iter().map(|r| r.get("bk_tag")).collect();
        }
        if let Some(barrier) = &context.overlap {
            // Every transaction has executed the real C lookup before any may roll back.
            barrier.wait().await;
            let locks = sqlx::query("SELECT count(*)::bigint AS total, count(*) FILTER (WHERE locktype='relation')::bigint AS relations, count(*) FILTER (WHERE locktype='relation' AND fastpath)::bigint AS fastpath FROM pg_locks WHERE pid=pg_backend_pid()")
                .fetch_one(&mut *transaction).await?;
            row["locks"] = json!(locks.get::<i64, _>("total"));
            row["relation_locks"] = json!(locks.get::<i64, _>("relations"));
            row["fastpath_locks"] = json!(locks.get::<i64, _>("fastpath"));
            barrier.wait().await;
            transaction.rollback().await?;
            return Ok::<(), sqlx::Error>(());
        }
        let batch::Accepted {
            identifiers,
            business,
            originals,
            kids,
        } = batch_data.accepted(&found_ids, &found_tags);
        row["lookup_ms"] = json!(milliseconds(start));
        row["new_events"] = json!(identifiers.len());
        row["duplicate_events"] = json!(context.batch - identifiers.len());
        row["business_tags"] = json!(business.len());
        row["failure_stage"] = json!("insert");
        let start = Instant::now();
        sqlx::query("INSERT INTO journal.dedup_event_key SELECT md5($1::text)::uuid,2,id,$4::timestamptz,md5($3::text)::uuid,decode(md5(id),'hex'),1,1,1 FROM unnest($2::text[])id")
            .bind(&batch_data.environment).bind(&identifiers).bind(&batch_data.organization).bind(Timestamp(primary_received)).execute(&mut *transaction).await?;
        if !business.is_empty() {
            sqlx::query("INSERT INTO journal.dedup_business_key SELECT md5($1::text)::uuid,'purchase',tag,kid,$4::timestamptz,md5($3::text)::uuid,original FROM unnest($2::bytea[],$5::text[],$6::smallint[]) x(tag,original,kid)")
                .bind(&batch_data.environment).bind(&business).bind(&batch_data.organization).bind(Timestamp(primary_received)).bind(&originals).bind(&kids).execute(&mut *transaction).await?;
        }
        sqlx::query("INSERT INTO journal.bench_event(accepted_at,environment_id,organization_id,event_id,payload,record_bytes,batch_index) SELECT $4::timestamptz,md5($1::text)::uuid,md5($3::text)::uuid,id,convert_to(repeat('x',600),'UTF8'),720,(n-1)::smallint FROM unnest($2::text[]) WITH ORDINALITY x(id,n)")
            .bind(&batch_data.environment).bind(&identifiers).bind(&batch_data.organization).bind(Timestamp(primary_received)).execute(&mut *transaction).await?;
        row["insert_ms"] = json!(milliseconds(start));
        transaction.execute("SET LOCAL statement_timeout=0").await?;
        row["failure_stage"] = json!("sync_commit");
        row["commit_us"] = json!(elapsed_us(context.baseline));
        row["commit_utc_us"] = json!(utc_us());
        row["commit_started"] = json!(true);
        let start = Instant::now();
        transaction.commit().await?;
        // ADR-0001 "Решения 2-01 S4": the product waits for the standby flush after
        // every COMMIT, with or without inserts, so the measured ACK must include it.
        row["failure_stage"] = json!("flush_barrier");
        let barrier_start = Instant::now();
        let fence: String = sqlx::query_scalar("SELECT pg_current_wal_flush_lsn()::text")
            .fetch_one(&mut *connection)
            .await?;
        let barrier_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let flushed: bool = sqlx::query_scalar(
                "SELECT COALESCE(journal.standby_flush_lsn()>=$1::text::pg_lsn,false)",
            )
            .bind(&fence)
            .fetch_one(&mut *connection)
            .await?;
            if flushed {
                break;
            }
            if Instant::now() >= barrier_deadline || Instant::now() >= ack_deadline {
                return Err(sqlx::Error::Protocol("flush barrier 2s/ACK25s".into()));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        row["barrier_ms"] = json!(milliseconds(barrier_start));
        row["sync_commit_ms"] = json!(milliseconds(start));
        Ok::<(), sqlx::Error>(())
    };
    match tokio::time::timeout_at(ack_deadline, work).await {
        Ok(Ok(())) if Instant::now() <= ack_deadline => {
            row["outcome"] = json!("success");
            row["error"] = Value::Null;
            row["failure_stage"] = Value::Null;
        }
        failure => {
            row["outcome"] = json!(if row["commit_started"] == true {
                "unresolved"
            } else {
                "error"
            });
            row["error"] = json!(format!("{failure:?}"));
            row["discarded"] = json!(true);
            // Dropping a detached connection physically discards; never CancelRequest or pool reuse.
            drop(connection.detach());
        }
    }
    row["result_us"] = json!(elapsed_us(context.baseline));
    row["result_utc_us"] = json!(utc_us());
    row
}

async fn writer_pool(url: &str) -> Result<PgPool, sqlx::Error> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(48).min_connections(48)
        .acquire_timeout(Duration::from_secs(2))
        .after_connect(|connection, _| Box::pin(async move {
            let row = sqlx::query("SELECT pg_backend_pid(),current_setting('statement_timeout'),current_setting('transaction_timeout'),current_setting('lock_timeout'),current_setting('plan_cache_mode'),current_setting('synchronous_commit'),current_setting('jit'),current_setting('TimeZone'),current_setting('default_transaction_isolation')")
                .fetch_one(&mut *connection).await?;
            let settings: Vec<String> = (1..9).map(|index| row.get(index)).collect();
            eprintln!("{}", json!({"type":"writer_session","pid":row.get::<i32,_>(0),"settings":settings}));
            if settings != ["0", "8s", "2s", "force_custom_plan", "on", "off", "UTC", "read committed"] {
                return Err(sqlx::Error::Protocol("INVALID writer settings mismatch".into()));
            }
            Ok(())
        }))
        .connect(url).await?;
    Ok(pool)
}

async fn overlap(context: &Context, drain_deadline: Instant) -> Result<(), Failure> {
    // Reuse all 48 warmup sessions. The enclosing warmup drain owns this deadline;
    // there is no separate overlap window or offered-time charge.
    let start_us = elapsed_us(context.baseline);
    let overlap_context = Context {
        phase: "overlap".into(),
        ordinal_base: 9_000_000_000 + context.batch as u64 * 1000,
        baseline: Instant::now(),
        utc: utc_us(),
        overlap: Some(Arc::new(tokio::sync::Barrier::new(48))),
        ..context.clone()
    };
    let rows = timeout_at(drain_deadline, async {
        let mut jobs = JoinSet::new();
        for index in 0..48 {
            jobs.spawn(request(overlap_context.clone(), index));
        }
        let mut rows = Vec::new();
        while let Some(result) = jobs.join_next().await {
            rows.push(result?);
        }
        Ok::<_, Failure>(rows)
    })
    .await
    .map_err(|_| "INVALID warmup drain + overlap >30s")??;
    let valid = rows.iter().all(|row| row["outcome"] == "success")
        && rows
            .iter()
            .filter_map(|row| row["pid"].as_i64())
            .collect::<HashSet<_>>()
            .len()
            == 48;
    eprintln!(
        "{}",
        json!({"type":"overlap","batch":context.batch,"offered_eps":context.offered_eps,
        "max_concurrent_open":if valid {48} else {0},"writers":rows,
        "lock_sum":rows.iter().filter_map(|row| row["locks"].as_i64()).sum::<i64>(),
        "start_us":start_us,"end_us":elapsed_us(context.baseline)})
    );
    if valid {
        Ok(())
    } else {
        Err("INVALID overlap <48".into())
    }
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!(
            "{}",
            json!({"type":"runner_error","error":error.to_string()})
        );
        std::process::exit(2);
    }
}

async fn run() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 2 && args[1] == "version" {
        println!("journal-capacity-stage2 ticket2-17 offered500");
        return Ok(());
    }
    if args.len() != 10 {
        return Err(
            "usage: binary URL batch seconds run_id freeze_id roster_id phase ordinal_base offered_eps".into(),
        );
    }
    if std::env::var("JOURNAL_CAPACITY_STAGE2_GATE").as_deref() != Ok("VERIFIED_BY_STAGE2_RUN") {
        return Err("use stage2_run.py; no direct timed profiles".into());
    }
    let url = url::Url::parse(&args[1])?;
    if url.host_str() != Some("127.0.0.1")
        || url.port() != Some(27432)
        || url.path() != "/journal"
        || url.username() != "ingest_writer"
        || url.password().is_some()
    {
        return Err("only own 27432 synthetic writer allowed".into());
    }
    let batch: usize = args[2].parse()?;
    let seconds: u64 = args[3].parse()?;
    let offered_eps: u64 = args[9].parse()?;
    let (interval_us, arrivals) = schedule(batch, seconds, &args[7], offered_eps)?;
    let minimum_existing_slot: u64 =
        std::env::var("JOURNAL_CAPACITY_MIN_EXISTING_SLOT")?.parse()?;
    if minimum_existing_slot >= 34_560 {
        return Err("invalid seed suffix".into());
    }
    start_parent_watchdog()?;
    let pool = writer_pool(&args[1]).await?;
    let delay = Duration::from_millis(100);
    let baseline = Instant::now() + delay;
    let utc = utc_us() + delay.as_micros() as u64;
    let context = Context {
        pool: pool.clone(),
        run: args[4].clone(),
        freeze: args[5].clone(),
        roster: args[6].clone(),
        phase: args[7].clone(),
        batch,
        baseline,
        utc,
        ordinal_base: args[8].parse()?,
        minimum_existing_slot,
        interval_us,
        offered_eps,
        overlap: None,
    };
    let drain_deadline = baseline + Duration::from_secs(seconds + 30);
    let mut count = 0;
    let outcome = timeout_at(drain_deadline, async {
        let mut jobs = JoinSet::new();
        for index in 0..arrivals {
            sleep_until(baseline + Duration::from_micros(index * interval_us)).await;
            jobs.spawn(request(context.clone(), index));
            while let Some(result) = jobs.try_join_next() {
                println!("{}", result?);
                count += 1;
            }
        }
        while let Some(result) = jobs.join_next().await {
            println!("{}", result?);
            count += 1;
        }
        sleep_until(baseline + Duration::from_secs(seconds)).await;
        if context.phase == "warmup" {
            overlap(&context, drain_deadline).await?;
        }
        Ok::<_, Failure>(())
    })
    .await;
    // Keep offered vectors/drain auditable when the subsequent overlap fails.
    eprintln!(
        "{}",
        json!({"type":"drain","offered_eps":offered_eps,"interval_us":interval_us,"requests":count,"offered_end_us":seconds*1000000,"drain_end_us":elapsed_us(baseline),"utc_start_us":utc,"utc_end_us":utc_us(),"writers":48,"name_groups_per_batch":1})
    );
    pool.close().await;
    outcome.map_err(|_| "INVALID drain >30s")??;
    Ok(())
}

fn schedule(
    batch: usize,
    seconds: u64,
    phase: &str,
    offered_eps: u64,
) -> Result<(u64, u64), Failure> {
    let duration = match (batch, phase) {
        (1 | 10 | 100, "warmup") => 60,
        (1 | 10, "measured") => 60,
        (100, "measured") | (1 | 10 | 100, "repeat1" | "repeat2" | "repeat3") => 300,
        _ => return Err("unfrozen profile".into()),
    };
    if offered_eps != 500 || seconds != duration {
        return Err("unfrozen rate/duration".into());
    }
    let batch = batch as u64;
    if (batch * 1_000_000) % offered_eps != 0 || (seconds * offered_eps) % batch != 0 {
        return Err("nonintegral cadence/arrivals".into());
    }
    Ok((
        batch * 1_000_000 / offered_eps,
        seconds * offered_eps / batch,
    ))
}

#[cfg(test)]
mod stage2_tests {
    use super::*;
    #[test]
    fn watchdog_probe() {
        if std::env::var("STAGE2_WATCHDOG_PROBE").as_deref() != Ok("1") {
            return;
        }
        start_parent_watchdog().unwrap();
        use std::io::Write;
        println!("watchdog ready");
        std::io::stdout().flush().unwrap();
        std::thread::park();
    }

    #[test]
    fn watchdog_stops_on_launcher_pipe_eof() {
        assert_watchdog_exit(false);
    }

    #[test]
    fn watchdog_stops_even_when_stderr_is_broken() {
        assert_watchdog_exit(true);
    }

    fn assert_watchdog_exit(broken_stderr: bool) {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "stage2_tests::watchdog_probe", "--nocapture"])
            .env("STAGE2_WATCHDOG_PROBE", "1")
            .env(
                "JOURNAL_CAPACITY_PARENT_PID",
                std::process::id().to_string(),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if broken_stderr {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line.contains("watchdog ready") {
                break;
            }
            line.clear();
        }
        drop(child.stderr.take());
        drop(child.stdin.take());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(2));
                break;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("watchdog did not terminate after launcher EOF");
            }
            std::thread::yield_now();
        }
    }

    #[test]
    fn watchdog_rejects_already_changed_parent() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "stage2_tests::watchdog_probe", "--nocapture"])
            .env("STAGE2_WATCHDOG_PROBE", "1")
            .env("JOURNAL_CAPACITY_PARENT_PID", "1")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("launcher parent changed"));
    }

    #[test]
    fn frozen_schedule_and_totals() {
        for (batch, seconds, interval, arrivals) in [
            (1, 60, 2000, 30000),
            (10, 60, 20000, 3000),
            (100, 300, 200000, 1500),
        ] {
            assert_eq!(
                schedule(batch, seconds, "measured", 500).unwrap(),
                (interval, arrivals)
            );
            assert_eq!(arrivals * batch as u64, seconds * 500);
            assert!(schedule(batch, seconds, "measured", 501).is_err());
            assert!(schedule(batch, seconds, "measured", 1000).is_err());
        }
        assert!(schedule(100, 60, "measured", 500).is_err());
        assert!(schedule(2, 60, "measured", 500).is_err());
        assert!(schedule(1, 300, "other", 500).is_err());
        assert!(schedule(100, 60, "overlap", 500).is_err());
        assert_eq!(schedule(100, 300, "repeat3", 500).unwrap(), (200000, 1500));
    }
}
