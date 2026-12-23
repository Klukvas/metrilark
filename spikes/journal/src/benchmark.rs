//! Open-loop synthetic SQL path; scheduled-arrival latency includes every queue.
use crate::batch::Batch;
use serde_json::{Value, json};
use sqlx::{Connection, Executor, PgPool, Row};
use std::collections::HashSet;
use std::{
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    task::JoinSet,
    time::{Instant, sleep_until},
};

type Failure = Box<dyn Error + Send + Sync>;

#[derive(Clone, Debug)]
struct Sample {
    stages: [f64; 7],
    events: usize,
    error: Option<String>,
    arrival: f64,
    new_events: usize,
    duplicate_events: usize,
    existing_candidates: usize,
    business_tags: usize,
}

fn milliseconds(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

async fn request(
    pool: PgPool,
    batch: usize,
    ordinal: u64,
    scheduled: Instant,
    baseline: Instant,
) -> Sample {
    let queue = milliseconds(scheduled);
    let pool_start = Instant::now();
    let mut stages = [queue, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let mut new_events = 0;
    let mut duplicate_events = 0;
    let mut existing_candidates = 0;
    let mut business_tags = 0;
    let work = async {
        let mut connection = pool.acquire().await?;
        stages[1] = milliseconds(pool_start);
        let batch_data = Batch::new(batch, ordinal);
        let environment = &batch_data.environment;
        let business = &batch_data.business;
        let mut transaction = connection.begin().await?;
        let lock_start = Instant::now();
        sqlx::query("SELECT journal.lock_keys($1)").bind(&batch_data.hashes).execute(&mut *transaction).await?;
        stages[2] = milliseconds(lock_start);
        transaction.execute("SET LOCAL plan_cache_mode=force_custom_plan").await?;
        let received = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock after epoch").as_secs_f64();
        let lookup_start = Instant::now();
        let found = sqlx::query("SELECT event_id,fp_tag FROM journal.dedup_event_key WHERE environment_id=md5($1::text)::uuid AND source_class=2 AND event_id=ANY($2) AND accepted_at>=to_timestamp($3)-interval '96 hours' AND accepted_at<to_timestamp($3)+interval '1 hour'")
            .bind(environment).bind(&batch_data.identifiers).bind(received).fetch_all(&mut *transaction).await?;
        let found_ids: HashSet<String> = found.iter().map(|row| row.get("event_id")).collect();
        let identifiers: Vec<String> = batch_data.identifiers.iter().filter(|id| !found_ids.contains(*id)).cloned().collect();
        duplicate_events = batch_data.identifiers.len()-identifiers.len();
        new_events = identifiers.len();
        existing_candidates = batch_data.existing_candidates;
        business_tags = business.len();
        let mut existing_business: HashSet<Vec<u8>> = HashSet::new();
        if !business.is_empty() {
            let found_business = sqlx::query("SELECT bk_tag,original_event_id FROM journal.dedup_business_key WHERE environment_id=md5($1::text)::uuid AND name='purchase' AND bk_tag=ANY($2) AND accepted_at>=to_timestamp($3)-interval '7 days' AND accepted_at<to_timestamp($3)+interval '1 hour'")
                .bind(environment).bind(business).bind(received).fetch_all(&mut *transaction).await?;
            existing_business = found_business.iter().map(|row|row.get("bk_tag")).collect();
        }
        let business: Vec<Vec<u8>> = business.iter().filter(|tag|!existing_business.contains(*tag)).cloned().collect();
        stages[3] = milliseconds(lookup_start);
        let insert_start = Instant::now();
        sqlx::query("INSERT INTO journal.dedup_event_key SELECT md5($1::text)::uuid,2,id,clock_timestamp(),md5($3::text)::uuid,decode(md5(id),'hex'),1,1,1 FROM unnest($2::text[])id")
            .bind(environment).bind(&identifiers).bind(&batch_data.organization).execute(&mut *transaction).await?;
        if !business.is_empty() {
            sqlx::query("INSERT INTO journal.dedup_business_key SELECT md5($1::text)::uuid,'purchase',tag,((n-1)%2+1)::smallint,clock_timestamp(),md5($3::text)::uuid,md5(n::text) FROM unnest($2::bytea[]) WITH ORDINALITY AS x(tag,n)")
                .bind(environment).bind(&business).bind(&batch_data.organization).execute(&mut *transaction).await?;
        }
        sqlx::query("INSERT INTO journal.bench_event(accepted_at,environment_id,organization_id,event_id,payload,record_bytes,batch_index) SELECT clock_timestamp(),md5($1::text)::uuid,md5($3::text)::uuid,id,convert_to(repeat('x',600),'UTF8'),720,(n-1)::smallint FROM unnest($2::text[]) WITH ORDINALITY x(id,n)")
            .bind(environment).bind(&identifiers).bind(&batch_data.organization).execute(&mut *transaction).await?;
        stages[4] = milliseconds(insert_start);
        let commit_start = Instant::now();
        transaction.commit().await?;
        if identifiers.is_empty() {
            let target: String = sqlx::query("SELECT pg_current_wal_flush_lsn()::text").fetch_one(&mut *connection).await?.get(0);
            let deadline = Instant::now()+Duration::from_secs(2);
            loop {
                let flushed: bool = sqlx::query("SELECT COALESCE(journal.standby_flush_lsn()>=$1::text::pg_lsn,false)").bind(&target).fetch_one(&mut *connection).await?.get(0);
                if flushed { break; }
                if Instant::now()>=deadline { return Err(sqlx::Error::Protocol("duplicate LSN barrier deadline".to_string())); }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        stages[5] = milliseconds(commit_start);
        Ok::<(), sqlx::Error>(())
    }.await;
    stages[6] = milliseconds(scheduled);
    Sample {
        stages,
        events: batch,
        error: work.err().map(|error| error.to_string()),
        arrival: scheduled.duration_since(baseline).as_secs_f64(),
        new_events,
        duplicate_events,
        existing_candidates,
        business_tags,
    }
}

fn stats(values: impl Iterator<Item = f64>) -> Value {
    let mut sorted: Vec<f64> = values.collect();
    sorted.sort_by(f64::total_cmp);
    let quantile = |p: f64| {
        sorted[((sorted.len() as f64 * p).ceil() as usize)
            .saturating_sub(1)
            .min(sorted.len() - 1)]
    };
    json!({"count": sorted.len(), "p50": quantile(0.50), "p95": quantile(0.95), "p99": quantile(0.99), "max": sorted[sorted.len()-1]})
}

pub async fn run(url: &str, batch: usize, seconds: u64, run: u64) -> Result<Value, Failure> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(48)
        .acquire_timeout(Duration::from_secs(30))
        .connect(url)
        .await?;
    let start = Instant::now() + Duration::from_millis(50);
    let arrivals = seconds * 1000 / batch as u64;
    let completed = Arc::new(AtomicUsize::new(0));
    let mut jobs = JoinSet::new();
    let mut samples = Vec::new();
    let mut backlog = Vec::new();
    for arrival in 0..arrivals {
        let scheduled = start + Duration::from_secs_f64(arrival as f64 * batch as f64 / 1000.0);
        sleep_until(scheduled).await;
        let connection_pool = pool.clone();
        let counter = completed.clone();
        jobs.spawn(async move {
            let sample = request(
                connection_pool,
                batch,
                run * 100_000_000 + arrival,
                scheduled,
                start,
            )
            .await;
            if sample.error.is_none() {
                counter.fetch_add(batch, Ordering::Relaxed);
            }
            sample
        });
        if (arrival * batch as u64).is_multiple_of(1000) {
            backlog.push(json!({"second": arrival * batch as u64 / 1000,
                "offered_events": (arrival+1)*batch as u64,
                "completed_events": completed.load(Ordering::Relaxed)}));
        }
        while let Some(result) = jobs.try_join_next() {
            samples.push(result?);
        }
    }
    while let Some(result) = jobs.join_next().await {
        samples.push(result?);
    }
    let elapsed = start.elapsed().as_secs_f64();
    pool.close().await;
    let stages = [
        "queue_ms",
        "pool_ms",
        "advisory_ms",
        "lookup_ms",
        "insert_ms",
        "sync_commit_ms",
        "scheduled_to_result_ms",
    ];
    let mut summary = serde_json::Map::new();
    for (index, name) in stages.iter().enumerate() {
        summary.insert(
            (*name).to_owned(),
            stats(samples.iter().map(|sample| sample.stages[index])),
        );
    }
    let windows: Vec<Value> = (0..3)
        .map(|window| {
            stats(
                samples
                    .iter()
                    .filter(|sample| (sample.arrival / seconds as f64 * 3.0) as usize == window)
                    .map(|sample| sample.stages[6]),
            )
        })
        .collect();
    let stride = (samples.len() / 1000).max(1);
    let raw: Vec<Value> = samples.iter().step_by(stride).map(|sample| json!({"scheduled_second":sample.arrival,"stages":sample.stages,"events":sample.events,"new_events":sample.new_events,"duplicate_events":sample.duplicate_events,"error":sample.error})).collect();
    let errors: Vec<&str> = samples
        .iter()
        .filter_map(|sample| sample.error.as_deref())
        .collect();
    Ok(
        json!({"batch":batch,"seconds":seconds,"pool_limit":48,"offered_eps":1000,
        "scheduled_events":arrivals*batch as u64,"completed_events":samples.iter().map(|sample|sample.events).sum::<usize>(),
        "new_events":samples.iter().map(|s|s.new_events).sum::<usize>(),
        "duplicate_events":samples.iter().map(|s|s.duplicate_events).sum::<usize>(),
        "existing_candidates":samples.iter().map(|s|s.existing_candidates).sum::<usize>(),
        "business_tag_count":samples.iter().map(|s|s.business_tags).sum::<usize>(),
        "successful_events":completed.load(Ordering::Relaxed),
        "wall_seconds_including_drain":elapsed,"achieved_eps_including_drain":completed.load(Ordering::Relaxed) as f64/elapsed,
        "errors":errors,"dropped_arrivals":0,"backlog_samples":backlog,
        "stages":summary,"third_window_total_ms":windows,"raw_sample_stride":stride,"raw_samples":raw}),
    )
}
