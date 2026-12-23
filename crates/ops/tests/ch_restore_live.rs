//! 4-07 S21 live ClickHouse 26.8: the `ch restore` steps on a migrated
//! ClickHouse under the real users (`scripts/ci.sh --only integration`).
//! Every test writes rows of its own fresh projects and removes them. The
//! registry pass names its mutations by diffing the table's ids, so CI runs
//! this binary alone, one test at a time (`scripts/ci/steps.sh`).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{Days, NaiveDate, Utc};
use clickhouse::{Client, Row};
use metrilark_ops::restore::clickhouse::floors::{actual_floors, mark_staging_floor_unknown};
use metrilark_ops::restore::clickhouse::registry_pass::{PassLimits, full_registry_pass};
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::deletion::verify::ch::project_rows;
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_storage::staging_floor::load_staging_floor;
use serde::Deserialize;
use std::time::Duration;
use uuid::Uuid;

const TODAY: &str = "SELECT today() AS day";
const INSERT_RAW: &str = "INSERT INTO events_raw (organization_id, project_id, environment_id, analytic_date, event_id, journal_seq, properties) SELECT {organization:UUID}, {project:UUID}, {environment:UUID}, {day:Date}, toString(generateUUIDv4()), 1, map({key:String}, {value:String})";
const INSERT_AGG_DAY: &str = "INSERT INTO agg_day (organization_id, project_id, environment_id, analytic_date) SELECT {organization:UUID}, {project:UUID}, {environment:UUID}, {day:Date}";
const KEY_ROWS: &str = "SELECT count() AS n FROM events_raw WHERE project_id = {project:UUID} AND mapContains(properties, {key:String})";
const PROJECT_RAW: &str = "SELECT count() AS n FROM events_raw WHERE project_id = {project:UUID}";
const CLEAN_RAW: &str = "ALTER TABLE events_raw DELETE WHERE project_id IN {projects:Array(UUID)}";
const CLEAN_AGG: &str = "ALTER TABLE agg_day DELETE WHERE project_id IN {projects:Array(UUID)}";
const CLEAN_UNKNOWN: &str =
    "ALTER TABLE staging_raw_floor DELETE WHERE unknown_since >= toDateTime({since:UInt32})";

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

fn password(names: &[&str]) -> String {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .unwrap_or_else(|| panic!("none of {names:?} is set"))
}

fn login(user: &str, password: &str) -> Client {
    Client::default()
        .with_url(env("METRILARK__CLICKHOUSE__URL"))
        .with_user(user)
        .with_password(password)
        .with_database("metrilark")
}

fn admin() -> Client {
    login(
        "metrilark",
        &password(&[
            "METRILARK__CLICKHOUSE__PASSWORD",
            "METRILARK_DEV_CLICKHOUSE_MIGRATION_PASSWORD",
        ]),
    )
    .with_setting("mutations_sync", "2")
}

fn maint() -> MaintClient {
    MaintClient::new(login(
        "maint",
        &password(&[
            "METRILARK__CLICKHOUSE_MAINT__PASSWORD",
            "METRILARK_DEV_CLICKHOUSE_MAINT_PASSWORD",
        ]),
    ))
}

#[derive(Row, Deserialize)]
struct DayRow {
    #[serde(with = "clickhouse::serde::chrono::date")]
    day: NaiveDate,
}

#[derive(Row, Deserialize)]
struct Count {
    n: u64,
}

async fn today(client: &Client) -> NaiveDate {
    client
        .query(TODAY)
        .fetch_one::<DayRow>()
        .await
        .expect("today")
        .day
}

fn ago(today: NaiveDate, days: u64) -> NaiveDate {
    today.checked_sub_days(Days::new(days)).expect("date")
}

async fn raw(client: &Client, organization: Uuid, project: Uuid, day: NaiveDate, key: &str) {
    client
        .query(INSERT_RAW)
        .param("organization", organization)
        .param("project", project)
        .param("environment", Uuid::new_v4())
        .param("day", day)
        .param("key", key)
        .param("value", "v")
        .execute()
        .await
        .expect("raw row");
}

async fn agg_day(client: &Client, project: Uuid, day: NaiveDate) {
    client
        .query(INSERT_AGG_DAY)
        .param("organization", Uuid::new_v4())
        .param("project", project)
        .param("environment", Uuid::new_v4())
        .param("day", day)
        .execute()
        .await
        .expect("agg_day row");
}

async fn key_rows(client: &Client, project: Uuid, key: &str) -> u64 {
    client
        .query(KEY_ROWS)
        .param("project", project)
        .param("key", key)
        .fetch_one::<Count>()
        .await
        .expect("key rows")
        .n
}

async fn project_raw(client: &Client, project: Uuid) -> u64 {
    client
        .query(PROJECT_RAW)
        .param("project", project)
        .fetch_one::<Count>()
        .await
        .expect("project rows")
        .n
}

async fn clean(client: &Client, projects: &[Uuid]) {
    client
        .query(CLEAN_RAW)
        .param("projects", projects.to_vec())
        .execute()
        .await
        .expect("raw cleanup");
    client
        .query(CLEAN_AGG)
        .param("projects", projects.to_vec())
        .execute()
        .await
        .expect("agg_day cleanup");
}

#[tokio::test]
#[ignore = "needs ClickHouse 26.8 with the repository users (METRILARK__CLICKHOUSE__URL)"]
async fn restore_step13_floors_equal_min_partitions() {
    let client = admin();
    let today = today(&client).await;
    let (project, agg_only) = (Uuid::new_v4(), Uuid::new_v4());
    for days in [3, 9, 5] {
        raw(&client, Uuid::new_v4(), project, ago(today, days), "k").await;
    }
    agg_day(&client, project, ago(today, 12)).await;
    agg_day(&client, agg_only, ago(today, 2)).await;
    let floors = actual_floors(&client).await.expect("floors");
    let of = |id: Uuid| floors.iter().find(|floor| floor.project_id == id).copied();
    let mine = of(project).expect("project floors");
    assert_eq!(
        mine.raw_floor_date,
        Some(ago(today, 9)),
        "earliest raw partition"
    );
    assert_eq!(
        mine.agg_floor_date,
        Some(ago(today, 12)),
        "earliest agg_day partition"
    );
    let other = of(agg_only).expect("agg-only floors");
    assert_eq!(other.raw_floor_date, None, "no raw: the stored floor stays");
    clean(&client, &[project, agg_only]).await;
}

#[tokio::test]
#[ignore = "needs ClickHouse 26.8 with the repository users (METRILARK__CLICKHOUSE__URL)"]
async fn staging_floor_unknown_after_restore() {
    let client = admin();
    let before = Utc::now().timestamp() - 1;
    mark_staging_floor_unknown(&client)
        .await
        .expect("unknown row");
    let read = load_staging_floor(&client).await.expect("staging floor");
    let since = read.unknown_since.expect("unknown_since after restore");
    assert!(
        since.timestamp() >= before,
        "the restore's own mark: {since}"
    );
    // The shared CI server keeps no unknown mark of this test.
    client
        .query(CLEAN_UNKNOWN)
        .param("since", u32::try_from(before).expect("epoch seconds"))
        .execute()
        .await
        .expect("cleanup");
}

/// ADR-0007 4-07: a copy taken before a deletion, and a copy where an old
/// deletion's cleanup (fence over 36 days ago) never ran, both come out of
/// the registry pass without the rows, before replay and before reads open.
#[tokio::test]
#[ignore = "needs ClickHouse 26.8 with the repository users (METRILARK__CLICKHOUSE__URL)"]
async fn restore_registry_pass_clears_copy_before_deletion_and_stale_cleanup() {
    let client = admin();
    let today = today(&client).await;
    let (deleted, organization, of_org, keyed) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    raw(&client, Uuid::new_v4(), deleted, ago(today, 1), "k").await;
    raw(&client, organization, of_org, ago(today, 40), "k").await;
    raw(&client, Uuid::new_v4(), keyed, ago(today, 2), "secret").await;
    raw(&client, Uuid::new_v4(), keyed, ago(today, 2), "kept").await;
    let mut registry = RegistrySnapshot::default();
    registry.fence_project(deleted, None);
    registry.organizations.insert(organization);
    registry
        .deleted_keys
        .entry(keyed)
        .or_default()
        .insert("secret".to_owned());
    let limits = PassLimits {
        poll: Duration::from_millis(200),
        wait: Duration::from_secs(120),
        max_rounds: 4,
    };
    let outcome = full_registry_pass(&maint(), &registry, limits)
        .await
        .expect("registry pass");
    assert!(outcome.mutations > 0, "the copy held registry rows");
    let left = project_rows(&maint(), &[deleted, of_org])
        .await
        .expect("rows");
    assert!(left.values().all(|rows| *rows == 0), "{left:?}");
    assert_eq!(key_rows(&client, keyed, "secret").await, 0);
    assert_eq!(project_raw(&client, keyed).await, 2, "rows stay, key gone");
    let again = full_registry_pass(&maint(), &registry, limits)
        .await
        .expect("rerun");
    assert_eq!(again.mutations, 0, "a second pass finds nothing");
    clean(&client, &[keyed]).await;
}

const INSERT_POSITION: &str = "INSERT INTO events_raw (project_id, environment_id, analytic_date, event_id, journal_txid, journal_seq) SELECT {project:UUID}, {environment:UUID}, {day:Date}, toString(generateUUIDv4()), {txid:UInt64}, {seq:Int64}";

/// Steps 5, 7–8 and 14 run their ClickHouse SQL as written. Positions sit
/// at the top of the txid range and of the band, so the scan and the delete
/// see only this test's rows.
#[tokio::test]
#[ignore = "needs ClickHouse 26.8 with the repository users (METRILARK__CLICKHOUSE__URL)"]
async fn restore_lost_tail_rebuild_and_gap_queries_run() {
    use metrilark_metering::restore_position::{ProofCapture, SuffixCoverage, VerifiedCut};
    use metrilark_ops::restore::clickhouse::gaps::environments;
    use metrilark_ops::restore::clickhouse::lost_tail::{
        TailProof, clean_lost_tail, positions_above,
    };
    use metrilark_ops::restore::clickhouse::rebuild::{closed_before_cut, optimize_raw};
    use metrilark_processing::builder::ProjectDay;
    use metrilark_processing::{FrozenCutView, JournalPos, RestoreOrigin};

    let client = admin();
    let today = today(&client).await;
    let (project, environment) = (Uuid::new_v4(), Uuid::new_v4());
    let top = u64::MAX - 1_000;
    // The top of epoch 1's band: the delete matches seq within the band, and
    // no other test writes there.
    let seq = |n: u64| (1_i64 << 40) - 1_000 + i64::try_from(n - top).expect("seq");
    for txid in [top + 10, top + 20, top + 30] {
        client
            .query(INSERT_POSITION)
            .param("project", project)
            .param("environment", environment)
            .param("day", ago(today, 1))
            .param("txid", txid)
            .param("seq", seq(txid))
            .execute()
            .await
            .expect("positioned row");
    }
    let origin = |n| RestoreOrigin {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(n),
    };
    let certified = JournalPos::new(top + 10, seq(top + 10));
    let cut = VerifiedCut::verify(
        FrozenCutView {
            parent: origin(1),
            child: origin(2),
            certified,
            suffix: vec![JournalPos::new(top + 20, seq(top + 20))],
        },
        SuffixCoverage::Complete,
        ProofCapture::Complete {
            body_bytes: 1,
            rows: 1,
        },
    )
    .expect("cut");
    let above = positions_above(&client, "events_raw", 1, certified)
        .await
        .expect("scan");
    assert_eq!(above.len(), 2, "20 and 30 are above C");
    let proof = TailProof {
        highwater: certified,
        origin_verified: true,
        no_pruning: true,
    };
    assert_eq!(
        clean_lost_tail(&client, &cut, &proof, 1)
            .await
            .expect("clean"),
        1
    );
    let left = positions_above(&client, "events_raw", 1, certified)
        .await
        .expect("rescan");
    assert_eq!(
        left,
        vec![JournalPos::new(top + 20, seq(top + 20))],
        "S member kept"
    );
    let day = ProjectDay {
        project_id: project,
        environment_id: environment,
        analytic_date: ago(today, 1),
    };
    optimize_raw(&client, &[day]).await.expect("OPTIMIZE FINAL");
    closed_before_cut(&client, Utc::now())
        .await
        .expect("closed days");
    let pairs = environments(&client).await.expect("environments");
    assert!(pairs.contains(&(project, environment)));
    clean(&client, &[project]).await;
}
