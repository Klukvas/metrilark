//! Frozen single-candidate runner. Emits every scheduled request, never subsamples.
mod batch;
mod timestamp;
use batch::Batch;
use serde_json::{Value, json};
use sqlx::{Connection, Executor, PgPool, Row};
use std::{
    collections::HashSet,
    error::Error,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use timestamp::Timestamp;
use tokio::{
    task::JoinSet,
    time::{Instant, sleep_until},
};
type Failure = Box<dyn Error + Send + Sync>;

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
}

async fn request(context: Context, index: u64) -> Value {
    let scheduled_us = index * context.batch as u64 * 1000;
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
    let mut row = json!({"request_id":index,"run_id":context.run,"freeze_id":context.freeze,
        "roster_id":context.roster,"phase":context.phase,"batch":context.batch,
        "scheduled_us":scheduled_us,"scheduled_utc_us":context.utc+scheduled_us,
        "received_us":received_us,"received_utc_us":received_utc,"begin_us":null,
        "begin_utc_us":null,"commit_us":null,"commit_utc_us":null,"pid":null,
        "result_us":null,"result_utc_us":null,"outcome":"reject","discarded":false,
        "commit_started":false,"failure_stage":"pool","error":null,"pool_ms":null,
        "advisory_ms":null,"lookup_ms":null,"insert_ms":null,"sync_commit_ms":null,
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
        sqlx::query("SELECT journal.lock_keys($1)")
            .bind(&batch_data.hashes)
            .execute(&mut *transaction)
            .await?;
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
        let event_lower = Timestamp(received_utc as i64 - 96 * 3_600_000_000);
        let business_lower = Timestamp(received_utc as i64 - 168 * 3_600_000_000);
        let upper = Timestamp(received_utc as i64 + 3_600_000_000);
        let found = sqlx::query(include_str!("../sql/event_c.sql"))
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
            let found = sqlx::query(include_str!("../sql/business_c.sql"))
                .bind(&environment)
                .bind("purchase")
                .bind(&lookup_keys.business)
                .bind(business_lower)
                .bind(upper)
                .fetch_all(&mut *transaction)
                .await?;
            found_tags = found.iter().map(|r| r.get("bk_tag")).collect();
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
            .bind(&batch_data.environment).bind(&identifiers).bind(&batch_data.organization).bind(Timestamp(received_utc as i64)).execute(&mut *transaction).await?;
        if !business.is_empty() {
            sqlx::query("INSERT INTO journal.dedup_business_key SELECT md5($1::text)::uuid,'purchase',tag,kid,$4::timestamptz,md5($3::text)::uuid,original FROM unnest($2::bytea[],$5::text[],$6::smallint[]) x(tag,original,kid)")
                .bind(&batch_data.environment).bind(&business).bind(&batch_data.organization).bind(Timestamp(received_utc as i64)).bind(&originals).bind(&kids).execute(&mut *transaction).await?;
        }
        sqlx::query("INSERT INTO journal.bench_event(accepted_at,environment_id,organization_id,event_id,payload,record_bytes,batch_index) SELECT $4::timestamptz,md5($1::text)::uuid,md5($3::text)::uuid,id,convert_to(repeat('x',600),'UTF8'),720,(n-1)::smallint FROM unnest($2::text[]) WITH ORDINALITY x(id,n)")
            .bind(&batch_data.environment).bind(&identifiers).bind(&batch_data.organization).bind(Timestamp(received_utc as i64)).execute(&mut *transaction).await?;
        row["insert_ms"] = json!(milliseconds(start));
        transaction.execute("SET LOCAL statement_timeout=0").await?;
        row["failure_stage"] = json!("sync_commit");
        row["commit_us"] = json!(elapsed_us(context.baseline));
        row["commit_utc_us"] = json!(utc_us());
        row["commit_started"] = json!(true);
        let start = Instant::now();
        transaction.commit().await?;
        if identifiers.is_empty() {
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
                    return Err(sqlx::Error::Protocol(
                        "duplicate flush barrier ACK25s".into(),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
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
                return Err(sqlx::Error::Protocol("INCOMPLETE writer settings mismatch".into()));
            }
            Ok(())
        }))
        .connect(url).await?;
    Ok(pool)
}

#[tokio::main]
async fn main() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 2 && args[1] == "version" {
        println!("journal-capacity-210 sqlx0.9 tokio1.54; PRELIMINARY O-7 unconfirmed");
        return Ok(());
    }
    if args.len() == 3 && args[1] == "check-sessions" {
        if args[2] != "postgres://ingest_writer@127.0.0.1:27432/journal" {
            return Err("only owned writer session check allowed".into());
        }
        let pool = writer_pool(&args[2]).await?;
        let mut held = Vec::new();
        let mut sessions = Vec::new();
        for _ in 0..48 {
            let mut connection = pool.acquire().await?;
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *connection)
                .await?;
            sessions.push(pid);
            held.push(connection);
        }
        let seed_base: i64 = std::env::var("JOURNAL_CAPACITY_SEED_BASE_US")?.parse()?;
        let received = seed_base + 123457;
        let connection = &mut held[0];
        let environment: String = sqlx::query_scalar("SELECT md5('0')::uuid::text")
            .fetch_one(&mut **connection)
            .await?;
        let event_ids: Vec<String> = sqlx::query_scalar("SELECT md5('event_400')")
            .fetch_all(&mut **connection)
            .await?;
        let tags: Vec<Vec<u8>> = sqlx::query_scalar("SELECT decode(md5('business_400_1'),'hex')")
            .fetch_all(&mut **connection)
            .await?;
        for execution in 1..=6 {
            let events = sqlx::query(include_str!("../sql/event_c.sql"))
                .bind(&environment)
                .bind(2i16)
                .bind(&event_ids)
                .bind(Timestamp(received - 96 * 3_600_000_000))
                .bind(Timestamp(received + 3_600_000_000))
                .fetch_all(&mut **connection)
                .await?;
            let business = sqlx::query(include_str!("../sql/business_c.sql"))
                .bind(&environment)
                .bind("purchase")
                .bind(&tags)
                .bind(Timestamp(received - 168 * 3_600_000_000))
                .bind(Timestamp(received + 3_600_000_000))
                .fetch_all(&mut **connection)
                .await?;
            if events.len() != 1 || business.len() != 1 {
                return Err("binary timestamptz bind probe mismatch".into());
            }
            if execution == 6 {
                let mut incoming = Batch::new(1, 999, 0);
                incoming.identifiers = vec!["C210-incoming-business-hit".to_string()];
                incoming.business_keys = vec![
                    (incoming.identifiers[0].clone(), tags[0].clone(), 2),
                    (
                        incoming.identifiers[0].clone(),
                        b"C210-other-live-tag-Y".to_vec(),
                        1,
                    ),
                ];
                let found: HashSet<Vec<u8>> =
                    business.iter().map(|row| row.get("bk_tag")).collect();
                let accepted = incoming.accepted(&HashSet::new(), &found);
                if !accepted.identifiers.is_empty() || !accepted.business.is_empty() {
                    return Err(
                        "real business C hit did not suppress event and both kid rows".into(),
                    );
                }
                eprintln!(
                    "{}",
                    json!({"type":"real_business_hit_probe","stored_seed_ordinal":400,"stored_seed_kid":1,"input_tag_provenance_kid":2,"other_live_tag_provenance_kid":1,"other_live_tag_different":true,"actual_found_tag_count":found.len(),"accepted_event_count":accepted.identifiers.len(),"accepted_business_tag_count":accepted.business.len(),"journal_insert_count":0,"ingestion_writes_executed":false,"same_acceptance_helper_as_request":true})
                );
            }
            eprintln!(
                "{}",
                json!({"type":"binary_bind_probe","execution":execution,"event_hits":events.len(),"business_hits":business.len(),"received_utc_us":received,"event_lower_utc_us":received-96*3_600_000_000i64,"business_lower_utc_us":received-168*3_600_000_000i64,"strict_upper_utc_us":received+3_600_000_000i64})
            );
        }
        println!(
            "{}",
            json!({"type":"session_check","unique_pids":sessions,"writers":48,"workload_executed":false})
        );
        drop(held);
        pool.close().await;
        return Ok(());
    }
    if args.len() != 9 {
        return Err(
            "usage: binary URL batch seconds run_id freeze_id roster_id phase ordinal_base".into(),
        );
    }
    if std::env::var("JOURNAL_CAPACITY_FROZEN_GATE").as_deref() != Ok("VERIFIED_BY_RUN_FROZEN") {
        return Err("use run_frozen.py; no direct timed profiles".into());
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
    if ![1, 10, 100].contains(&batch) || ![60, 300].contains(&seconds) {
        return Err("frozen profile only".into());
    }
    let pool = writer_pool(&args[1]).await?;
    let baseline = Instant::now() + Duration::from_millis(100);
    let utc = utc_us() + 100000;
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
        minimum_existing_slot: std::env::var("JOURNAL_CAPACITY_MIN_EXISTING_SLOT")?.parse()?,
    };
    let arrivals = seconds * 1000 / batch as u64;
    let mut jobs = JoinSet::new();
    let mut count = 0;
    for index in 0..arrivals {
        sleep_until(baseline + Duration::from_micros(index * batch as u64 * 1000)).await;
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
    eprintln!(
        "{}",
        json!({"type":"drain","requests":count,"offered_end_us":seconds*1000000,"drain_end_us":elapsed_us(baseline),"utc_start_us":utc,"utc_end_us":utc_us(),"writers":48,"name_groups_per_batch":1})
    );
    pool.close().await;
    Ok(())
}
