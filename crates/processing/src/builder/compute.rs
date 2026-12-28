//! Adapter: processing `RawEvent` → shared F in `metrilark-metrics`.
//!
//! Behaviour of day aggregates is owned by `metrilark_metrics::build_day`.
//! This module only converts CH-wired rows to/from the shared types.

use super::plan::SourceCursor;
use super::rows::{Agg15mRow, AggDayRow, AggDimRow, DiagDailyRow, VisitRow};
use crate::mapping::{BillClass, DeviceType, RawEvent, SourceClass};
use chrono::{DateTime, Utc};
use metrilark_metrics::{
    BillClass as MetricBill, DeviceType as MetricDevice, RawEvent as MetricEvent,
    SourceClass as MetricSource, SourceCursor as MetricCursor, build_day as metrics_build_day,
    strip_deleted_keys as metrics_strip_deleted_keys,
};
use std::collections::BTreeSet;

/// Fully computed day tables for one (project, environment, day). Marker-ready.
#[derive(Debug, Clone, PartialEq)]
pub struct DayBuild {
    pub visits: Vec<VisitRow>,
    pub agg_15m: Vec<Agg15mRow>,
    pub agg_dim: Vec<AggDimRow>,
    pub diag: Vec<DiagDailyRow>,
    /// The `agg_day` marker: `None` only for a day without rows (ADR-0006 §6).
    pub agg_day: Option<AggDayRow>,
}

/// Build F for one project-day. `events` must already apply the deletion registry
/// (dropped org/generation, stripped keys) and come from `events_raw FINAL`.
///
/// A day whose rows have no metric population (bots only) still gets a zero
/// marker: the marker is what records the cursor a build covered, and
/// without it the day would stay a dirty candidate and be rebuilt on every
/// run (review 3-07 B1). Its numbers are the zeros raw gives.
pub fn build_day(events: &[RawEvent], source: SourceCursor, built_at: DateTime<Utc>) -> DayBuild {
    let metric_events: Vec<MetricEvent> = events.iter().map(to_metric_event).collect();
    let built = metrics_build_day(&metric_events, to_metric_cursor(source), built_at);
    let agg_day = built
        .agg_day
        .map(from_metric_agg_day)
        .or_else(|| events.first().map(|row| zero_marker(row, source, built_at)));
    DayBuild {
        visits: built.visits.into_iter().map(from_metric_visit).collect(),
        agg_15m: built.agg_15m.into_iter().map(from_metric_agg_15m).collect(),
        agg_dim: built.agg_dim.into_iter().map(from_metric_agg_dim).collect(),
        diag: built.diag.into_iter().map(from_metric_diag).collect(),
        agg_day,
    }
}

/// The marker of a built day without metric population, scoped by its rows.
fn zero_marker(row: &RawEvent, source: SourceCursor, built_at: DateTime<Utc>) -> AggDayRow {
    AggDayRow {
        organization_id: row.organization_id,
        project_id: row.project_id,
        environment_id: row.environment_id,
        generation: row.generation,
        analytic_date: row.analytic_date,
        metrics_v: super::plan::CURRENT_METRICS_V,
        source_epoch: source.epoch,
        source_txid: source.txid,
        source_seq: source.seq,
        built_at,
        visitors: 0,
        visits: 0,
        pageviews: 0,
        events: 0,
        server_events: 0,
        visit_pageviews: 0,
        bounces: 0,
        duration_us: 0,
    }
}

/// Strip deleted property keys from a raw row (ADR-0006 §6 step 3).
pub fn strip_deleted_keys(row: RawEvent, deleted: &BTreeSet<&str>) -> RawEvent {
    from_metric_event(metrics_strip_deleted_keys(to_metric_event(&row), deleted))
}

fn to_metric_source(v: SourceClass) -> MetricSource {
    match v {
        SourceClass::PublicBrowser => MetricSource::PublicBrowser,
        SourceClass::TrustedServer => MetricSource::TrustedServer,
    }
}

fn from_metric_source(v: MetricSource) -> SourceClass {
    match v {
        MetricSource::PublicBrowser => SourceClass::PublicBrowser,
        MetricSource::TrustedServer => SourceClass::TrustedServer,
    }
}

fn to_metric_device(v: DeviceType) -> MetricDevice {
    match v {
        DeviceType::Unknown => MetricDevice::Unknown,
        DeviceType::Desktop => MetricDevice::Desktop,
        DeviceType::Mobile => MetricDevice::Mobile,
        DeviceType::Tablet => MetricDevice::Tablet,
        DeviceType::Bot => MetricDevice::Bot,
    }
}

fn from_metric_device(v: MetricDevice) -> DeviceType {
    match v {
        MetricDevice::Unknown => DeviceType::Unknown,
        MetricDevice::Desktop => DeviceType::Desktop,
        MetricDevice::Mobile => DeviceType::Mobile,
        MetricDevice::Tablet => DeviceType::Tablet,
        MetricDevice::Bot => DeviceType::Bot,
    }
}

fn to_metric_bill(v: BillClass) -> MetricBill {
    match v {
        BillClass::Billable => MetricBill::Billable,
        BillClass::Bot => MetricBill::Bot,
        BillClass::Diagnostic => MetricBill::Diagnostic,
    }
}

fn from_metric_bill(v: MetricBill) -> BillClass {
    match v {
        MetricBill::Billable => BillClass::Billable,
        MetricBill::Bot => BillClass::Bot,
        MetricBill::Diagnostic => BillClass::Diagnostic,
    }
}

fn to_metric_cursor(c: SourceCursor) -> MetricCursor {
    MetricCursor {
        epoch: c.epoch,
        txid: c.txid,
        seq: c.seq,
    }
}

pub(super) fn to_metric_event(e: &RawEvent) -> MetricEvent {
    MetricEvent {
        organization_id: e.organization_id,
        project_id: e.project_id,
        environment_id: e.environment_id,
        generation: e.generation,
        source_class: to_metric_source(e.source_class),
        event_id: e.event_id.clone(),
        accepted_at: e.accepted_at,
        analytic_date: e.analytic_date,
        project_tz: e.project_tz.clone(),
        batch_index: e.batch_index,
        journal_txid: e.journal_txid,
        journal_seq: e.journal_seq,
        ver: e.ver,
        mapping_v: e.mapping_v,
        schema_version: e.schema_version,
        cleaner_version: e.cleaner_version,
        config_version: e.config_version,
        visitor_id: e.visitor_id,
        name: e.name.clone(),
        occurred_at: e.occurred_at,
        t_raw: e.t_raw,
        late: e.late,
        clock_skew: e.clock_skew,
        host: e.host.clone(),
        path: e.path.clone(),
        referrer_host: e.referrer_host.clone(),
        referrer_source: e.referrer_source.clone(),
        utm_source: e.utm_source.clone(),
        utm_medium: e.utm_medium.clone(),
        utm_campaign: e.utm_campaign.clone(),
        utm_term: e.utm_term.clone(),
        utm_content: e.utm_content.clone(),
        r#ref: e.r#ref.clone(),
        browser: e.browser.clone(),
        os: e.os.clone(),
        browser_major: e.browser_major,
        os_major: e.os_major,
        device_type: to_metric_device(e.device_type),
        properties: e.properties.clone(),
        redacted_rules: e.redacted_rules.clone(),
        redacted_keys: e.redacted_keys.clone(),
        removed_keys: e.removed_keys.clone(),
        has_business_key: e.has_business_key,
        bill_class: to_metric_bill(e.bill_class),
        pageview_id: e.pageview_id.clone(),
        engaged_ms: e.engaged_ms,
    }
}

fn from_metric_event(e: MetricEvent) -> RawEvent {
    RawEvent {
        organization_id: e.organization_id,
        project_id: e.project_id,
        environment_id: e.environment_id,
        generation: e.generation,
        source_class: from_metric_source(e.source_class),
        event_id: e.event_id,
        accepted_at: e.accepted_at,
        analytic_date: e.analytic_date,
        project_tz: e.project_tz,
        batch_index: e.batch_index,
        journal_txid: e.journal_txid,
        journal_seq: e.journal_seq,
        ver: e.ver,
        mapping_v: e.mapping_v,
        schema_version: e.schema_version,
        cleaner_version: e.cleaner_version,
        config_version: e.config_version,
        visitor_id: e.visitor_id,
        name: e.name,
        occurred_at: e.occurred_at,
        t_raw: e.t_raw,
        late: e.late,
        clock_skew: e.clock_skew,
        host: e.host,
        path: e.path,
        referrer_host: e.referrer_host,
        referrer_source: e.referrer_source,
        utm_source: e.utm_source,
        utm_medium: e.utm_medium,
        utm_campaign: e.utm_campaign,
        utm_term: e.utm_term,
        utm_content: e.utm_content,
        r#ref: e.r#ref,
        browser: e.browser,
        os: e.os,
        browser_major: e.browser_major,
        os_major: e.os_major,
        device_type: from_metric_device(e.device_type),
        properties: e.properties,
        redacted_rules: e.redacted_rules,
        redacted_keys: e.redacted_keys,
        removed_keys: e.removed_keys,
        has_business_key: e.has_business_key,
        bill_class: from_metric_bill(e.bill_class),
        pageview_id: e.pageview_id,
        engaged_ms: e.engaged_ms,
    }
}

fn from_metric_visit(v: metrilark_metrics::VisitRow) -> VisitRow {
    VisitRow {
        organization_id: v.organization_id,
        project_id: v.project_id,
        environment_id: v.environment_id,
        generation: v.generation,
        analytic_date: v.analytic_date,
        metrics_v: v.metrics_v,
        visitor_id: v.visitor_id,
        visit_no: v.visit_no,
        t_first: v.t_first,
        t_last: v.t_last,
        events: v.events,
        pageviews: v.pageviews,
        is_bounce: v.is_bounce,
        duration_us: v.duration_us,
        entry_path: v.entry_path,
        exit_path: v.exit_path,
        referrer_host: v.referrer_host,
        referrer_source: v.referrer_source,
        utm_source: v.utm_source,
        utm_medium: v.utm_medium,
        utm_campaign: v.utm_campaign,
        utm_term: v.utm_term,
        utm_content: v.utm_content,
        r#ref: v.r#ref,
        browser: v.browser,
        os: v.os,
        device_type: from_metric_device(v.device_type),
        paths: v.paths,
        event_names: v.event_names,
    }
}

fn from_metric_agg_15m(r: metrilark_metrics::Agg15mRow) -> Agg15mRow {
    Agg15mRow {
        organization_id: r.organization_id,
        project_id: r.project_id,
        environment_id: r.environment_id,
        generation: r.generation,
        analytic_date: r.analytic_date,
        metrics_v: r.metrics_v,
        bucket_utc: r.bucket_utc,
        pageviews: r.pageviews,
        events: r.events,
        server_events: r.server_events,
        visits: r.visits,
        visit_pageviews: r.visit_pageviews,
        bounces: r.bounces,
        duration_us: r.duration_us,
    }
}

fn from_metric_agg_dim(r: metrilark_metrics::AggDimRow) -> AggDimRow {
    AggDimRow {
        organization_id: r.organization_id,
        project_id: r.project_id,
        environment_id: r.environment_id,
        generation: r.generation,
        analytic_date: r.analytic_date,
        metrics_v: r.metrics_v,
        dimension: r.dimension,
        source_class: from_metric_source(r.source_class),
        value: r.value,
        events: r.events,
        pageviews: r.pageviews,
        visits: r.visits,
        visit_pageviews: r.visit_pageviews,
        bounces: r.bounces,
        duration_us: r.duration_us,
        visitor_days: r.visitor_days,
        pageview_visitor_days: r.pageview_visitor_days,
        engaged_ms: r.engaged_ms,
        engaged_pageviews: r.engaged_pageviews,
    }
}

fn from_metric_diag(r: metrilark_metrics::DiagDailyRow) -> DiagDailyRow {
    DiagDailyRow {
        organization_id: r.organization_id,
        project_id: r.project_id,
        environment_id: r.environment_id,
        generation: r.generation,
        analytic_date: r.analytic_date,
        kind: r.kind,
        key: r.key,
        value: r.value,
    }
}

fn from_metric_agg_day(r: metrilark_metrics::AggDayRow) -> AggDayRow {
    AggDayRow {
        organization_id: r.organization_id,
        project_id: r.project_id,
        environment_id: r.environment_id,
        generation: r.generation,
        analytic_date: r.analytic_date,
        metrics_v: r.metrics_v,
        source_epoch: r.source_epoch,
        source_txid: r.source_txid,
        source_seq: r.source_seq,
        built_at: r.built_at,
        visitors: r.visitors,
        visits: r.visits,
        pageviews: r.pageviews,
        events: r.events,
        server_events: r.server_events,
        visit_pageviews: r.visit_pageviews,
        bounces: r.bounces,
        duration_us: r.duration_us,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping::{CURRENT_MAPPING_V, EnvKind, JournalEvent, map_journal_event};
    use chrono::{NaiveDate, TimeZone};
    use serde_json::json;
    use uuid::Uuid;

    fn row(device_type: &str) -> RawEvent {
        let payload = serde_json::to_vec(&json!({
            "name": "pageview",
            "occurred_at": 1_893_542_400_000_i64,
            "project_tz": "UTC",
            "day_start": "2030-01-02T00:00:00Z",
            "config_version": 4,
            "visitor_id": 7,
            "url": { "host": "example.com", "path": "/" },
            "properties": {},
            "redacted_rules": {},
            "redacted_keys": {},
            "removed_keys": [],
            "device_type": device_type
        }))
        .expect("payload");
        let journal = JournalEvent {
            organization_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
            environment_id: Uuid::from_u128(3),
            generation: 4,
            source_class: SourceClass::PublicBrowser,
            event_id: "bot-1",
            accepted_at: Utc.with_ymd_and_hms(2030, 1, 2, 12, 0, 0).unwrap(),
            analytic_date: NaiveDate::from_ymd_opt(2030, 1, 2).unwrap(),
            batch_index: 0,
            journal_epoch: 1,
            journal_txid: 10,
            journal_seq: 10,
            schema_version: 1,
            cleaner_version: 2,
            payload_format: 1,
            late: false,
            clock_skew: false,
            has_business_key: false,
            env_kind: EnvKind::Production,
            bill_class: BillClass::Billable,
            payload: &payload,
        };
        map_journal_event(&journal, CURRENT_MAPPING_V, &BTreeSet::new())
            .expect("map")
            .row
    }

    #[test]
    fn a_day_of_bots_gets_a_zero_marker_with_the_build_cursor() {
        let source = SourceCursor {
            epoch: 2,
            txid: 30,
            seq: 31,
        };
        let at = Utc.with_ymd_and_hms(2030, 1, 3, 0, 0, 0).unwrap();
        let bot = row("bot");
        let built = build_day(std::slice::from_ref(&bot), source, at);
        assert!(built.visits.is_empty() && built.agg_15m.is_empty());
        assert_eq!(built.agg_day, Some(zero_marker(&bot, source, at)));
        let marker = built.agg_day.expect("marker");
        assert_eq!(
            (marker.generation, marker.source_txid, marker.events),
            (4, 30, 0)
        );
        assert_eq!(build_day(&[], source, at).agg_day, None);
    }
}
