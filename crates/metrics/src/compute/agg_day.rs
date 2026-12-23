//! Day and 15-minute totals (`agg_day`, `agg_15m`).

use super::visits::{duration_us, is_bounce, pageviews_in};
use super::{OwnedVisit, Scope};
use crate::cursor::{CURRENT_METRICS_V, SourceCursor};
use crate::rows::{Agg15mRow, AggDayRow};
use crate::types::{RawEvent, SourceClass};
use chrono::{DateTime, Duration, Timelike, Utc};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn floor_15m(ts: DateTime<Utc>) -> DateTime<Utc> {
    let minute = i64::from(ts.minute());
    let floored = minute - (minute % 15);
    ts.with_second(0)
        .and_then(|t| t.with_nanosecond(0))
        .map(|t| t - Duration::minutes(minute - floored))
        .unwrap_or(ts)
}

pub(super) fn build_agg_15m(
    scope: &Scope,
    events: &[&RawEvent],
    visits: &[OwnedVisit<'_>],
) -> Vec<Agg15mRow> {
    #[derive(Default)]
    struct Bucket {
        pageviews: u64,
        events: u64,
        server_events: u64,
        visits: u64,
        visit_pageviews: u64,
        bounces: u64,
        duration_us: u64,
    }
    let mut map: BTreeMap<DateTime<Utc>, Bucket> = BTreeMap::new();

    for e in events {
        let slot = map.entry(floor_15m(e.accepted_at)).or_default();
        match e.source_class {
            SourceClass::PublicBrowser if e.name == "pageview" => slot.pageviews += 1,
            SourceClass::PublicBrowser => slot.events += 1,
            SourceClass::TrustedServer => slot.server_events += 1,
        }
    }
    for visit in visits {
        let slot = map
            .entry(floor_15m(visit.events[0].raw.accepted_at))
            .or_default();
        slot.visits += 1;
        slot.visit_pageviews += u64::from(pageviews_in(visit));
        if is_bounce(visit) {
            slot.bounces += 1;
        }
        slot.duration_us += duration_us(visit);
    }

    map.into_iter()
        .map(|(bucket_utc, s)| Agg15mRow {
            organization_id: scope.organization_id,
            project_id: scope.project_id,
            environment_id: scope.environment_id,
            generation: scope.generation,
            analytic_date: scope.analytic_date,
            metrics_v: CURRENT_METRICS_V,
            bucket_utc,
            pageviews: s.pageviews,
            events: s.events,
            server_events: s.server_events,
            visits: s.visits,
            visit_pageviews: s.visit_pageviews,
            bounces: s.bounces,
            duration_us: s.duration_us,
        })
        .collect()
}

pub(super) fn build_agg_day(
    scope: &Scope,
    events: &[&RawEvent],
    visits: &[OwnedVisit<'_>],
    source: SourceCursor,
    built_at: DateTime<Utc>,
) -> AggDayRow {
    let mut visitors = BTreeSet::new();
    let mut pageviews = 0u64;
    let mut custom = 0u64;
    let mut server = 0u64;
    for e in events {
        match e.source_class {
            SourceClass::PublicBrowser if e.name == "pageview" => pageviews += 1,
            SourceClass::PublicBrowser => custom += 1,
            SourceClass::TrustedServer => server += 1,
        }
        if e.source_class == SourceClass::PublicBrowser
            && let Some(v) = e.visitor_id
        {
            visitors.insert(v);
        }
    }
    let mut visit_pageviews = 0u64;
    let mut bounces = 0u64;
    let mut duration = 0u64;
    for v in visits {
        visit_pageviews += u64::from(pageviews_in(v));
        if is_bounce(v) {
            bounces += 1;
        }
        duration += duration_us(v);
    }
    AggDayRow {
        organization_id: scope.organization_id,
        project_id: scope.project_id,
        environment_id: scope.environment_id,
        generation: scope.generation,
        analytic_date: scope.analytic_date,
        metrics_v: CURRENT_METRICS_V,
        source_epoch: source.epoch,
        source_txid: source.txid,
        source_seq: source.seq,
        built_at,
        visitors: visitors.len() as u64,
        visits: visits.len() as u64,
        pageviews,
        events: custom,
        server_events: server,
        visit_pageviews,
        bounces,
        duration_us: duration,
    }
}
