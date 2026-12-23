//! Fixture pairs of past hours: the due lookback hour pool the suite draws
//! from and the leaves and synthetic rows of one pair (journal_maint, product DDL).
use crate::support::{cleanup_staged, dataset, exec, now, primary_container, standby_container};
use chrono::{DateTime, Duration as Span, Utc};
use metrilark_ingestion::journal_lifecycle::{Lifecycle, business_hour, floor_hour, operation_id};
use sqlx::{PgPool, Row};
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};
use uuid::Uuid;

/// A pair of past hours with rows from the table owner (journal_maint).
///
/// Dropping the last clone releases its hour lease so a later allocation may
/// reclaim the completed audit of an unleased hour inside the lookback pool.
#[derive(Debug)]
pub struct Pair {
    pub event_hour: DateTime<Utc>,
    pub business_hour: DateTime<Utc>,
    pub event_leaf: i64,
    pub business_leaf: Option<i64>,
    pub operation_id: Uuid,
    pub canary_event: String,
    pub canary_tag: Vec<u8>,
}

impl Clone for Pair {
    fn clone(&self) -> Self {
        lease_hour(self.event_hour);
        Self {
            event_hour: self.event_hour,
            business_hour: self.business_hour,
            event_leaf: self.event_leaf,
            business_leaf: self.business_leaf,
            operation_id: self.operation_id,
            canary_event: self.canary_event.clone(),
            canary_tag: self.canary_tag.clone(),
        }
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        unlease_hour(self.event_hour);
    }
}

/// Due event-hour offsets that stay inside the product's 168 h restart lookback.
///
/// A leaf is due at `t+97h5min`, so offset ≥ 98; offset 168 is the first hour a
/// restart no longer scans (2-40). The old even-only grid (`98 + 2k`, k ≤ 34)
/// plus a monotonic `NEXT_PAIR` never reused hours and died at 35 slots; the
/// suite performs ~74 runtime draws (helpers like `waiting_pair` / `two_pairs`
/// multiply call sites). Even/odd was only an allocator split under that
/// counter — not a pair invariant (`business_hour` is `event − 72h` on another
/// parent, and for due offsets that business hour falls outside this pool).
///
/// Both allocators scan this shared range. A completed round drops its leaves
/// but leaves the manifest; live [`Pair`] values lease their event hour, and
/// an unleased hour with no leaves is reclaimed by deleting that operation's
/// audit so the suite can draw again without leaving the lookback. Nothing is
/// ever emitted older than `base − 167`, so the k > 34 / past-lookback failure
/// mode cannot return.
const LOOKBACK_DUE_OFFSETS: RangeInclusive<i64> = 98..=167;

/// Whole hours in [`LOOKBACK_DUE_OFFSETS`].
const PAIR_HOUR_POOL_LEN: i64 = 167 - 98 + 1;

/// Largest number of live pairs one E5 test holds at once (e.g. three waiting
/// rounds plus a fresh due). Total suite draws exceed the pool; reclaim of
/// completed (leafless) unleased hours covers that. Bump if a test keeps more
/// pairs alive together.
const PEAK_CONCURRENT_PAIR_HOURS: i64 = 8;

/// Slots kept free above peak concurrent leases.
const PAIR_HOUR_POOL_HEADROOM: i64 = 8;

const _: () = assert!(
    PAIR_HOUR_POOL_LEN >= PEAK_CONCURRENT_PAIR_HOURS + PAIR_HOUR_POOL_HEADROOM,
    "E5 lookback due pool cannot cover peak concurrent pair hours with headroom"
);

fn hour_leases() -> &'static Mutex<HashMap<i64, usize>> {
    static LEASES: OnceLock<Mutex<HashMap<i64, usize>>> = OnceLock::new();
    LEASES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lease_hour(hour: DateTime<Utc>) {
    let mut leases = hour_leases().lock().expect("pair hour leases");
    *leases.entry(hour.timestamp()).or_insert(0) += 1;
}

fn unlease_hour(hour: DateTime<Utc>) {
    let mut leases = hour_leases().lock().expect("pair hour leases");
    let key = hour.timestamp();
    let Some(count) = leases.get_mut(&key) else {
        return;
    };
    *count -= 1;
    if *count == 0 {
        leases.remove(&key);
    }
}

fn hour_leased(hour: DateTime<Utc>) -> bool {
    hour_leases()
        .lock()
        .expect("pair hour leases")
        .contains_key(&hour.timestamp())
}

fn no_live_leases() -> bool {
    hour_leases().lock().expect("pair hour leases").is_empty()
}

/// Distinct synthetic labels per call.
pub fn unique() -> u64 {
    static COUNTER: AtomicI64 = AtomicI64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    u64::try_from(nanos & 0xffff_ffff_ffff).expect("nanos")
        ^ u64::try_from(COUNTER.fetch_add(1, Ordering::SeqCst)).expect("counter")
}

/// The hour the lookback due pool counts from, read once per run of the
/// suite. A clock hour that ends mid-suite would otherwise move the pool by
/// one hour under a live `now` read.
async fn grid_base(admin: &PgPool) -> DateTime<Utc> {
    static BASE: OnceLock<DateTime<Utc>> = OnceLock::new();
    if let Some(base) = BASE.get() {
        return *base;
    }
    let read = floor_hour(now(admin).await);
    *BASE.get_or_init(|| read)
}

/// First free event hour in [`LOOKBACK_DUE_OFFSETS`], reclaiming an unleased
/// completed fixture hour when only its audit still marks it taken.
pub async fn pair_hour(admin: &PgPool) -> DateTime<Utc> {
    free_lookback_due_hour(admin).await
}

async fn hour_taken(admin: &PgPool, dataset: Uuid, hour: DateTime<Utc>) -> bool {
    sqlx::query("SELECT EXISTS (SELECT FROM journal.readback_manifest WHERE operation_id = $1) OR EXISTS (SELECT FROM pg_inherits h JOIN pg_class c ON c.oid = h.inhrelid WHERE h.inhparent IN ('journal.dedup_event_key'::regclass, 'journal.dedup_business_key'::regclass) AND pg_get_expr(c.relpartbound, c.oid) LIKE '%' || to_char($2 AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24') || ':%' )")
        .bind(operation_id(dataset, hour))
        .bind(hour)
        .fetch_one(admin)
        .await
        .expect("hour taken")
        .get(0)
}

async fn hour_has_leaf(admin: &PgPool, hour: DateTime<Utc>) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM pg_inherits h
             JOIN pg_class c ON c.oid = h.inhrelid
             WHERE h.inhparent IN (
                     'journal.dedup_event_key'::regclass,
                     'journal.dedup_business_key'::regclass
                   )
               AND pg_get_expr(c.relpartbound, c.oid)
                   LIKE '%' || to_char($1 AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24') || ':%'
         )",
    )
    .bind(hour)
    .fetch_one(admin)
    .await
    .expect("hour leaf")
}

/// Remove append-only readback rows for one operation (children before parent).
async fn delete_operation_audit(admin: &PgPool, operation: Uuid) {
    sqlx::query("DELETE FROM journal.readback_inventory WHERE operation_id = $1")
        .bind(operation)
        .execute(admin)
        .await
        .expect("delete inventory");
    sqlx::query("DELETE FROM journal.readback_phase WHERE operation_id = $1")
        .bind(operation)
        .execute(admin)
        .await
        .expect("delete phases");
    sqlx::query("DELETE FROM journal.readback_manifest WHERE operation_id = $1")
        .bind(operation)
        .execute(admin)
        .await
        .expect("delete manifest");
}

/// Native create-once receipts keep the operation_id even after the catalog
/// audit is gone; leaving them makes a reused hour fail with receipt_conflict.
fn delete_operation_receipts(operation: Uuid) {
    let pattern = format!("{operation}.*");
    for (container, dir) in [
        (
            primary_container(),
            "/var/lib/postgresql/metrilark-readback",
        ),
        (standby_container(), "/var/lib/metrilark-readback"),
    ] {
        let script = format!("rm -f {dir}/{pattern}");
        let out = exec(&container, "postgres", &["sh", "-c", &script]);
        assert!(
            out.status.success(),
            "clear receipts for {operation} in {container}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Clear audit and actor receipts for an unleased hour whose leaves are
/// already gone (completed round). Does not DROP leaves: leftover leaves stay
/// taken, and staged `*_detaching` names are cleared only between tests via
/// [`cleanup_staged`].
async fn reclaim_unleased_hour(admin: &PgPool, dataset: Uuid, hour: DateTime<Utc>) -> bool {
    if hour_leased(hour) || hour_has_leaf(admin, hour).await {
        return false;
    }
    let operation = operation_id(dataset, hour);
    delete_operation_audit(admin, operation).await;
    delete_operation_receipts(operation);
    !hour_taken(admin, dataset, hour).await
}

async fn free_lookback_due_hour(admin: &PgPool) -> DateTime<Utc> {
    // Between tests every Pair has dropped; clear a leftover staged detach so
    // the next round is not refused with "another leaf is being detached".
    if no_live_leases() {
        cleanup_staged(admin).await;
    }
    let base = grid_base(admin).await;
    let dataset = dataset(admin).await;
    for offset in LOOKBACK_DUE_OFFSETS {
        let hour = base - Span::hours(offset);
        if !hour_taken(admin, dataset, hour).await {
            return hour;
        }
    }
    for offset in LOOKBACK_DUE_OFFSETS {
        let hour = base - Span::hours(offset);
        if reclaim_unleased_hour(admin, dataset, hour).await {
            return hour;
        }
    }
    panic!(
        "no free or reclaimable hour left in due lookback offsets {LOOKBACK_DUE_OFFSETS:?}: recreate the fixture"
    );
}

/// A free event hour that a restarted lifecycle still scans (2-31): same due
/// lookback pool as `pair_hour`, so a restart finds the round by its manifest
/// without leaving the 168 h window.
pub async fn lookback_pair_hour(admin: &PgPool) -> DateTime<Utc> {
    free_lookback_due_hour(admin).await
}

pub async fn create_leaf(maint: &PgPool, parent: &str, hour: DateTime<Utc>) -> i64 {
    sqlx::query("SELECT journal.lifecycle_create_leaf($1, $2)::bigint")
        .bind(parent)
        .bind(hour)
        .fetch_one(maint)
        .await
        .expect("create leaf")
        .get(0)
}

pub async fn insert_rows(maint: &PgPool, pair: &Pair, events: i64, businesses: i64, kid: i16) {
    sqlx::query("INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) \
                 SELECT gen_random_uuid(), 1, CASE WHEN g = 1 THEN $1 ELSE 'e5-event-' || lpad(g::text, 12, '0') END, $2::timestamptz + g * interval '1 second', \
                 gen_random_uuid(), '\\x00112233445566778899aabbccddeeff'::bytea, $4, 1, 1 FROM generate_series(1, $3::int) g")
        .bind(&pair.canary_event)
        .bind(pair.event_hour)
        .bind(i32::try_from(events).expect("count"))
        .bind(kid)
        .execute(maint)
        .await
        .expect("event keys");
    if businesses > 0 {
        sqlx::query("INSERT INTO journal.dedup_business_key (environment_id, name, bk_tag, kid, accepted_at, organization_id, original_event_id) \
                     SELECT gen_random_uuid(), 'e5-name-' || g, CASE WHEN g = 1 THEN $1 ELSE substring(sha256(g::text::bytea) from 1 for 16) END, $4, \
                     $2::timestamptz + g * interval '1 second', gen_random_uuid(), 'e5-original-' || g FROM generate_series(1, $3::int) g")
            .bind(&pair.canary_tag)
            .bind(pair.business_hour)
            .bind(i32::try_from(businesses).expect("count"))
            .bind(kid)
            .execute(maint)
            .await
            .expect("business keys");
    }
}

/// A due pair with rows in both leaves (canary first) by the product DDL.
pub async fn pair(admin: &PgPool, maint: &PgPool, events: i64, businesses: i64) -> Pair {
    pair_with(admin, maint, events, businesses, true, 1).await
}

pub async fn pair_with(
    admin: &PgPool,
    maint: &PgPool,
    events: i64,
    businesses: i64,
    with_business: bool,
    kid: i16,
) -> Pair {
    let event_hour = pair_hour(admin).await;
    pair_at(
        admin,
        maint,
        event_hour,
        (events, businesses),
        with_business,
        kid,
    )
    .await
}

/// A due pair of 20 + 20 rows older than the 168 h restart lookback (2-33):
/// offsets 201..=299 h, outside [`LOOKBACK_DUE_OFFSETS`].
pub async fn old_pair(admin: &PgPool, maint: &PgPool) -> Pair {
    let base = grid_base(admin).await;
    let dataset = dataset(admin).await;
    for offset in 201..=299 {
        let hour = base - Span::hours(offset);
        if !hour_taken(admin, dataset, hour).await {
            return pair_at(admin, maint, hour, (20, 20), true, 1).await;
        }
    }
    panic!("no free hour left behind the restart lookback: recreate the fixture");
}

/// A due pair of 20 + 20 rows at an hour inside the restart lookback.
pub async fn lookback_pair(admin: &PgPool, maint: &PgPool) -> Pair {
    let event_hour = lookback_pair_hour(admin).await;
    pair_at(admin, maint, event_hour, (20, 20), true, 1).await
}

async fn pair_at(
    admin: &PgPool,
    maint: &PgPool,
    event_hour: DateTime<Utc>,
    (events, businesses): (i64, i64),
    with_business: bool,
    kid: i16,
) -> Pair {
    let business = business_hour(event_hour);
    let event_leaf = create_leaf(maint, "dedup_event_key", event_hour).await;
    let business_leaf = if with_business {
        Some(create_leaf(maint, "dedup_business_key", business).await)
    } else {
        None
    };
    let label = format!("{:012x}", unique() & 0xffff_ffff_ffff);
    lease_hour(event_hour);
    let pair = Pair {
        event_hour,
        business_hour: business,
        event_leaf,
        business_leaf,
        operation_id: operation_id(dataset(admin).await, event_hour),
        canary_event: format!("e5canaryEV{label}"),
        canary_tag: format!("BKCANARY{}", &label[..8]).into_bytes(),
    };
    insert_rows(
        maint,
        &pair,
        events,
        if with_business { businesses } else { 0 },
        kid,
    )
    .await;
    pair
}

/// Anchor the fixture pair's due at the primary's now (explicit model shift).
pub async fn anchor_now(lifecycle: &mut Lifecycle, admin: &PgPool, pair: &Pair) -> DateTime<Utc> {
    let at = now(admin).await;
    lifecycle.anchor_due(pair.event_hour, at);
    at
}
