#![allow(clippy::unwrap_used, clippy::expect_used)]
//! E7 unit coverage for 3-02 S7 (no live services).

use chrono::{Duration, TimeZone, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_processing::{
    AggDayMarker, AggDaySnapshot, CURRENT_METRICS_V, ConsumerCursor, DayTotals, FrozenCutView,
    JournalPos, REPLACE_ORDER, RestoreOrigin, RestorePositionError, SourceCursor, VerifyOutcome,
    builder_paused, compare_day, day_end_exclusive, day_is_closed, dim_hash_from_rows,
    freeze_digest, min_raw_before_normalization, needs_rebuild, night_verify_dates,
    normalize_then_worker_min, rebase_position,
};
use uuid::Uuid;

fn utc_history() -> TimezoneHistory {
    TimezoneHistory::from_switches("UTC".parse::<Tz>().unwrap(), [])
}

fn origin(dataset: u128, activation: u128) -> RestoreOrigin {
    RestoreOrigin {
        dataset_id: Uuid::from_u128(dataset),
        activation_id: Uuid::from_u128(activation),
    }
}

fn cut_c90_s110() -> FrozenCutView {
    FrozenCutView {
        parent: origin(1, 1),
        child: origin(1, 2),
        certified: JournalPos::new(90, 90),
        suffix: vec![JournalPos::new(110, 110)],
    }
}

#[test]
fn e7_restore_min_c90_s110_p150_to_110() {
    let cut = cut_c90_s110();
    let source = ConsumerCursor {
        origin: cut.parent,
        position: Some(JournalPos::new(150, 150)),
        accepted_at_present: true,
    };
    assert_eq!(
        rebase_position(&source, &cut).unwrap().position,
        Some(JournalPos::new(110, 110))
    );
}

#[test]
fn e7_restore_min_p105_to_90() {
    let cut = cut_c90_s110();
    let source = ConsumerCursor {
        origin: cut.parent,
        position: Some(JournalPos::new(105, 105)),
        accepted_at_present: true,
    };
    assert_eq!(
        rebase_position(&source, &cut).unwrap().position,
        Some(JournalPos::new(90, 90))
    );
}

#[test]
fn e7_unbound_origin_closed() {
    let cut = cut_c90_s110();
    let source = ConsumerCursor {
        origin: origin(99, 1),
        position: Some(JournalPos::new(100, 100)),
        accepted_at_present: true,
    };
    assert_eq!(
        rebase_position(&source, &cut),
        Err(RestorePositionError::OriginClosed)
    );
}

#[test]
fn e7_min_before_normalization_negative() {
    let a = ConsumerCursor {
        origin: origin(1, 1),
        position: Some(JournalPos::new(150, 150)),
        accepted_at_present: true,
    };
    assert_eq!(
        min_raw_before_normalization(&a, &a),
        Err(RestorePositionError::MinBeforeNormalization)
    );
}

#[test]
fn e7_worker_min_after_normalize() {
    let cut = cut_c90_s110();
    let ch = ConsumerCursor {
        origin: cut.parent,
        position: Some(JournalPos::new(105, 105)),
        accepted_at_present: true,
    };
    let ledger = ConsumerCursor {
        origin: cut.parent,
        position: Some(JournalPos::new(150, 150)),
        accepted_at_present: true,
    };
    let (_c, _l, worker) = normalize_then_worker_min(&ch, &ledger, &cut).unwrap();
    assert_eq!(worker, Some(JournalPos::new(90, 90)));
}

#[test]
fn e7_known_without_accepted_at_skips_time_pruning() {
    let cut = cut_c90_s110();
    let source = ConsumerCursor {
        origin: cut.parent,
        position: Some(JournalPos::new(80, 80)),
        accepted_at_present: false,
    };
    let got = rebase_position(&source, &cut).unwrap();
    assert!(got.skip_time_pruning);
}

#[test]
fn e7_day_closed_and_dirty_rebuild() {
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
    let history = utc_history();
    let end = day_end_exclusive(day, &history).unwrap();
    assert!(day_is_closed(end, day, &history));
    assert!(!day_is_closed(end - Duration::seconds(1), day, &history));

    let marker = AggDayMarker {
        metrics_v: CURRENT_METRICS_V,
        source: SourceCursor {
            epoch: 1,
            txid: 10,
            seq: 10,
        },
    };
    let dirty = SourceCursor {
        epoch: 1,
        txid: 20,
        seq: 20,
    };
    assert!(needs_rebuild(Some(marker), Some(dirty), false));
    assert!(!needs_rebuild(Some(marker), Some(marker.source), false));
}

#[test]
fn e7_day_closed_utc_to_ny_and_kyiv() {
    let utc = "UTC".parse::<Tz>().unwrap();
    let ny = "America/New_York".parse::<Tz>().unwrap();
    let switch = Utc.with_ymd_and_hms(2026, 11, 12, 0, 0, 0).unwrap();
    let history = TimezoneHistory::from_switches(ny, [(utc, switch)]);
    let d11 = chrono::NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
    let d12 = chrono::NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
    assert!(day_is_closed(switch, d11, &history));
    assert!(!day_is_closed(switch, d12, &history));
    let end12 = Utc.with_ymd_and_hms(2026, 11, 13, 5, 0, 0).unwrap();
    assert!(day_is_closed(end12, d12, &history));

    let kyiv = TimezoneHistory::from_switches("Europe/Kyiv".parse::<Tz>().unwrap(), []);
    let before = Utc.with_ymd_and_hms(2026, 11, 11, 21, 59, 59).unwrap();
    assert!(!day_is_closed(before, d11, &kyiv));
}

#[test]
fn e7_explicit_rebuild_flag() {
    let marker = AggDayMarker {
        metrics_v: CURRENT_METRICS_V,
        source: SourceCursor {
            epoch: 1,
            txid: 10,
            seq: 10,
        },
    };
    assert!(needs_rebuild(Some(marker), Some(marker.source), true));
    assert!(!needs_rebuild(Some(marker), Some(marker.source), false));
}

#[test]
fn e7_maintenance_pause_stops_builder() {
    assert!(builder_paused(["all"]));
    assert!(builder_paused(["deletion_runner"]));
    assert!(!builder_paused(["retention"]));
}

#[test]
fn e7_freeze_writes_digest_shape() {
    let dig = freeze_digest(
        Uuid::from_u128(1),
        Uuid::from_u128(2),
        chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
        CURRENT_METRICS_V,
        DayTotals {
            visitors: 1,
            visits: 2,
            pageviews: 3,
            events: 4,
        },
        dim_hash_from_rows([("path".into(), "/".into(), 3)]),
        Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap(),
    );
    assert_eq!(dig.totals.events, 4);
    assert_eq!(dig.dim_hash.len(), 32);
}

#[test]
fn e7_replace_order_ends_with_agg_day() {
    assert_eq!(*REPLACE_ORDER.last().unwrap(), "agg_day");
    assert_eq!(REPLACE_ORDER[0], "agg_dim_daily");
}

#[test]
fn e7_night_verify_match() {
    let snap = AggDaySnapshot {
        project_id: Uuid::from_u128(1),
        environment_id: Uuid::from_u128(2),
        analytic_date: chrono::NaiveDate::from_ymd_opt(2026, 12, 6).unwrap(),
        metrics_v: 1,
        visitors: 5,
        visits: 9,
        pageviews: 20,
        events: 2,
        server_events: 1,
    };
    assert_eq!(compare_day(Some(&snap), Some(&snap)), VerifyOutcome::Match);
    let (d1, _) = night_verify_dates(chrono::NaiveDate::from_ymd_opt(2026, 12, 7).unwrap());
    assert_eq!(d1, chrono::NaiveDate::from_ymd_opt(2026, 12, 6).unwrap());
}

#[test]
fn e7_smoke_catchup_has_no_eps_claim() {
    // O-7/2-14: local smoke path exists; throughput measurement stays with 5-02.
    // This file must not assert a product EPS floor.
    let src = include_str!("../src/builder/mod.rs");
    assert!(!src.to_ascii_lowercase().contains("eps"));
    assert!(!include_str!("../src/restore_position/mod.rs").contains("2000"));
}
