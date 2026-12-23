//! Rows planted the way a leak would leave them, one place at a time, by the
//! migration admin: each check of the list must see its own row.
use chrono::NaiveDate;
use clickhouse::Client;
use uuid::Uuid;

const ANALYTIC_ROW: &str = "INSERT INTO {table:Identifier} (organization_id, project_id, analytic_date) SELECT {project:UUID}, {project:UUID}, {day:Date}";
const DIRTY_DAY: &str = "INSERT INTO dirty_days (project_id, analytic_date, inserted_at) SELECT {project:UUID}, {day:Date}, now()";
const QUARANTINE: &str = "INSERT INTO quarantine (organization_id, project_id, event_id, accepted_at, analytic_date, payload) SELECT {project:UUID}, {project:UUID}, generateUUIDv4(), toDateTime64({day:Date}, 6), {day:Date}, {payload:String}";
const KEY_PROPERTY: &str = "INSERT INTO {table:Identifier} (project_id, analytic_date, event_id, properties) SELECT {project:UUID}, {day:Date}, generateUUIDv4(), map({key:String}, {value:String}, {kept:String}, {value:String})";
const KEY_REDACTED: &str = "INSERT INTO events_raw (project_id, analytic_date, event_id, redacted_keys) SELECT {project:UUID}, {day:Date}, generateUUIDv4(), map({key:String}, 1)";
const KEY_REMOVED: &str = "INSERT INTO events_raw (project_id, analytic_date, event_id, removed_keys) SELECT {project:UUID}, {day:Date}, generateUUIDv4(), [{key:String}]";
const KEY_DIMENSION: &str = "INSERT INTO agg_dim_daily (organization_id, project_id, analytic_date, dimension) SELECT {project:UUID}, {project:UUID}, {day:Date}, {dimension:String}";
const KEY_DIAG: &str = "INSERT INTO diag_daily (organization_id, project_id, analytic_date, key) SELECT {project:UUID}, {project:UUID}, {day:Date}, {key:String}";
const DETACH: &str = "ALTER TABLE visits DETACH PARTITION {day:Date}";
const DROP_DETACHED: &str = "ALTER TABLE visits DROP DETACHED PARTITION {day:Date}";
const DROP_RAW_DAY: &str = "ALTER TABLE events_raw DROP PARTITION {day:Date}";

pub fn admin() -> Client {
    Client::default()
        .with_url(std::env::var("METRILARK__CLICKHOUSE__URL").expect("url"))
        .with_user(
            std::env::var("METRILARK__CLICKHOUSE__USER").unwrap_or_else(|_| "metrilark".into()),
        )
        .with_password(std::env::var("METRILARK__CLICKHOUSE__PASSWORD").expect("admin password"))
        .with_database("metrilark")
}

/// One row of the project in a table of the deletion list.
pub async fn row(table: &str, project: Uuid, day: NaiveDate) {
    let query = match table {
        "dirty_days" => admin().query(DIRTY_DAY),
        "quarantine" => admin().query(QUARANTINE).param("payload", "{}"),
        _ => admin().query(ANALYTIC_ROW).param("table", table),
    };
    query
        .param("project", project)
        .param("day", day)
        .execute()
        .await
        .expect("planted row");
}

/// Where a property key can survive (ADR-0007 п. 12).
#[derive(Debug, Clone, Copy)]
pub enum KeyPlace {
    RawProperties,
    StagingProperties,
    RawRedacted,
    RawRemoved,
    Dimension,
    Diag,
    Quarantine,
}

pub async fn key(place: KeyPlace, project: Uuid, day: NaiveDate, key: &str) {
    let admin = admin();
    let query = match place {
        KeyPlace::RawProperties => admin.query(KEY_PROPERTY).param("table", "events_raw"),
        KeyPlace::StagingProperties => admin
            .query(KEY_PROPERTY)
            .param("table", "events_raw_staging"),
        KeyPlace::RawRedacted => admin.query(KEY_REDACTED),
        KeyPlace::RawRemoved => admin.query(KEY_REMOVED),
        KeyPlace::Dimension => admin
            .query(KEY_DIMENSION)
            .param("dimension", format!("prop:{key}")),
        KeyPlace::Diag => admin.query(KEY_DIAG),
        KeyPlace::Quarantine => admin.query(QUARANTINE).param(
            "payload",
            format!(r#"{{"properties":{{"{key}":"a@b.c"}}}}"#),
        ),
    };
    query
        .param("project", project)
        .param("day", day)
        .param("key", key)
        .param("kept", "plan")
        .param("value", "v")
        .execute()
        .await
        .expect("planted key");
}

/// A broken part set aside by the server, as `DETACH` leaves it.
pub async fn detach_visits(day: NaiveDate) {
    admin()
        .query(DETACH)
        .param("day", day)
        .execute()
        .await
        .expect("detach");
}

/// Removes the detached part again: no other test meets it.
pub async fn drop_detached_visits(day: NaiveDate) {
    admin()
        .with_setting("allow_drop_detached", "1")
        .query(DROP_DETACHED)
        .param("day", day)
        .execute()
        .await
        .expect("drop detached");
}

/// Removes a zombie's day without a mutation naming the project.
pub async fn drop_raw_day(day: NaiveDate) {
    admin()
        .query(DROP_RAW_DAY)
        .param("day", day)
        .execute()
        .await
        .expect("drop day");
}
