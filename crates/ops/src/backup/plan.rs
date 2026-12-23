//! `metrilark restore plan` (ADR-0008 п. 14 step 2, 4-07 S22): the newest
//! finished copy of each store at or before the chosen moment, by the
//! `.done.json` manifests. A `.start.json` alone never counts, nor does an
//! expired copy. `restore run` and `restore verify` check the cursors and
//! the objects of the chosen copies; this only selects and shows them.
use super::manifest::{Store, done_key, usable_backups};
use chrono::{DateTime, Utc};
use metrilark_storage::backup_store::{ManifestHistory, ManifestSink};
use serde::{Deserialize, Serialize};

/// What a done manifest says about its copy's place in time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanPoint {
    pub backup_id: String,
    pub store: Store,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// The chosen copy per store; `None` when the store has none usable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub at: DateTime<Utc>,
    pub pg: Option<PlanPoint>,
    pub ch: Option<PlanPoint>,
    pub ledger: Option<PlanPoint>,
}

/// The newest copy of each store finished at or before `at` that has not
/// expired by `now`.
pub fn choose(points: &[PlanPoint], at: DateTime<Utc>, now: DateTime<Utc>) -> Plan {
    let newest = |store: Store| {
        points
            .iter()
            .filter(|point| {
                point.store == store && point.finished_at <= at && point.expires_at > now
            })
            .max_by_key(|point| (point.finished_at, point.backup_id.clone()))
            .cloned()
    };
    Plan {
        at,
        pg: newest(Store::Pg),
        ch: newest(Store::Ch),
        ledger: newest(Store::Ledger),
    }
}

/// Every finished copy of one store. A manifest that does not parse, or
/// names another store or id, is refused rather than skipped.
pub async fn read_points(
    sink: &(impl ManifestSink + ManifestHistory),
    store: Store,
) -> Result<Vec<PlanPoint>, &'static str> {
    let prefix = format!("manifests/{}/", store.as_str());
    let keys = sink
        .list(&prefix)
        .await
        .map_err(|_| "manifest_list_failed")?;
    if store == Store::Ledger {
        super::ledger::catalog::check(sink, &keys).await?;
    }
    let mut points = Vec::new();
    for id in usable_backups(store, &keys) {
        let key = done_key(store, &id);
        let first = sink
            .first_version(&key)
            .await
            .map_err(|_| "manifest_history_failed")?
            .ok_or("manifest_history_failed")?;
        let body = sink
            .current(&key)
            .await
            .map_err(|_| "manifest_read_failed")?
            .ok_or("manifest_read_failed")?;
        if body != first {
            return Err("manifest_changed");
        }
        let point: PlanPoint = serde_json::from_slice(&body).map_err(|_| "manifest_invalid")?;
        if !body.trim_ascii_start().starts_with(b"{")
            || point.store != store
            || point.backup_id != id
            || point.finished_at < point.started_at
            || point.expires_at <= point.finished_at
        {
            return Err("manifest_invalid");
        }
        points.push(point);
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("time")
            .with_timezone(&Utc)
    }

    fn point(store: Store, id: &str, finished: &str, expires: &str) -> PlanPoint {
        PlanPoint {
            backup_id: id.to_owned(),
            store,
            started_at: time(finished) - chrono::Duration::minutes(5),
            finished_at: time(finished),
            expires_at: time(expires),
        }
    }

    #[test]
    fn restore_plan_picks_the_newest_finished_unexpired_copy_per_store() {
        let points = [
            point(
                Store::Pg,
                "pg-1",
                "2026-12-10T00:00:00Z",
                "2027-01-01T00:00:00Z",
            ),
            point(
                Store::Pg,
                "pg-2",
                "2026-12-12T00:00:00Z",
                "2027-01-01T00:00:00Z",
            ),
            point(
                Store::Pg,
                "pg-3",
                "2026-12-14T00:00:00Z",
                "2027-01-01T00:00:00Z",
            ),
            point(
                Store::Ch,
                "ch-1",
                "2026-12-11T00:00:00Z",
                "2026-12-15T00:00:00Z",
            ),
            point(
                Store::Ch,
                "ch-2",
                "2026-12-12T06:00:00Z",
                "2027-01-01T00:00:00Z",
            ),
        ];
        let plan = choose(
            &points,
            time("2026-12-13T00:00:00Z"),
            time("2026-12-16T00:00:00Z"),
        );
        assert_eq!(plan.pg.map(|p| p.backup_id).as_deref(), Some("pg-2"));
        assert_eq!(plan.ch.map(|p| p.backup_id).as_deref(), Some("ch-2"));
        assert_eq!(plan.ledger, None);
        let early = choose(
            &points,
            time("2026-12-11T12:00:00Z"),
            time("2026-12-16T00:00:00Z"),
        );
        assert_eq!(early.ch, None, "ch-1 expired before now");
    }

    #[test]
    fn a_done_manifest_reads_as_a_plan_point() {
        let body = br#"{"backup_id":"pg-2","store":"pg","tool":"pgbackrest","tool_version":"2","app_git_sha":"abc","started_at":"2026-12-12T00:00:00Z","finished_at":"2026-12-12T00:10:00Z","expires_at":"2027-01-03T00:10:00Z","details":{},"cursors":{},"objects":[],"salt_excluded":true}"#;
        let point: PlanPoint = serde_json::from_slice(body).expect("point");
        assert_eq!(point.store, Store::Pg);
        assert_eq!(point.backup_id, "pg-2");
    }
}
