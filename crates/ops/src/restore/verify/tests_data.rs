//! `restore verify` checks 4, 8 and 9 over pure evidence: what each one
//! names, skips and leaves out.
use super::tests::{PROJECT, agg_evidence, code, digest_evidence, registry_evidence};
use super::*;
use crate::restore::cp_restore::{ProjectFloors, StoredDigest};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_processing::builder::VerifyOutcome;
use metrilark_processing::registry::RegistrySnapshot;
use uuid::Uuid;

fn first_problem(outcome: &Outcome) -> serde_json::Value {
    match outcome {
        Outcome::Failed { details, .. } => details["mismatched"][0]["problem"].clone(),
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn restore_verify_frozen_digest_names_what_differs() {
    let mut missing = digest_evidence([7; 32]);
    missing.days[0].recomputed = None;
    assert_eq!(
        first_problem(&frozen_day_digest(&missing)),
        "agg_day_missing"
    );
    let mut totals = digest_evidence([7; 32]);
    if let Some(recomputed) = totals.days[0].recomputed.as_mut() {
        recomputed.totals.events += 1;
    }
    assert_eq!(first_problem(&frozen_day_digest(&totals)), "totals_differ");
    assert_eq!(
        first_problem(&frozen_day_digest(&digest_evidence([8; 32]))),
        "dim_hash_differs"
    );
}

#[test]
fn restore_verify_registry_rows_report_skips_and_the_store() {
    let mut evidence = registry_evidence(0);
    evidence.skipped.push(EntrySkipped {
        target: RegistryTarget::Project(PROJECT),
        store: RowStore::Journal,
        reason: "project_organization_unknown",
    });
    let Outcome::Passed(details) = registry_rows(&evidence) else {
        panic!("zero rows pass");
    };
    assert_eq!(details["skipped"][0]["store"], "journal");
    let Outcome::Failed { details, .. } = registry_rows(&registry_evidence(5)) else {
        panic!("rows left fail");
    };
    assert_eq!(details["remaining"][0]["store"], "clickhouse");
    assert_eq!(details["remaining"][0]["entry"]["kind"], "project");
}

fn digest_row(project: Uuid, day: u32) -> StoredDigest {
    let mut row = digest_evidence([7; 32]).days[0].stored.clone();
    row.project_id = project;
    row.analytic_date = NaiveDate::from_ymd_opt(2026, 11, day).expect("date");
    row
}

#[test]
fn restore_verify_frozen_sample_skips_registry_projects_and_old_days() {
    let deleted = Uuid::from_u128(0x31);
    let in_deleted_org = Uuid::from_u128(0x32);
    let organization = Uuid::from_u128(0x41);
    let mut registry = RegistrySnapshot::default();
    registry.projects.insert(deleted, 1);
    registry.organizations.insert(organization);
    let floors = [ProjectFloors {
        project_id: PROJECT,
        raw: None,
        agg: NaiveDate::from_ymd_opt(2026, 11, 10),
    }];
    let exclusions = FrozenExclusions::new(&registry, &[(in_deleted_org, organization)], &floors);
    let mut sample = FrozenSample::new("seed", &exclusions);
    sample.visit(vec![
        digest_row(deleted, 12),
        digest_row(deleted, 13),
        digest_row(in_deleted_org, 12),
        digest_row(PROJECT, 9),
        digest_row(PROJECT, 11),
    ]);
    let (chosen, skips) = sample.finish();
    assert_eq!(chosen, vec![digest_row(PROJECT, 11)]);
    assert_eq!(skips.below_agg_floor, 1);
    assert_eq!(skips.registry[&deleted], ("project_entry", 2));
    assert_eq!(skips.registry[&in_deleted_org], ("organization_entry", 1));
    let mut evidence = digest_evidence([7; 32]);
    evidence.skips = skips;
    let Outcome::Passed(details) = frozen_day_digest(&evidence) else {
        panic!("the compared day matches");
    };
    assert_eq!(details["skipped"]["below_agg_floor"], 1);
    assert_eq!(details["skipped"]["registry"][0]["reason"], "project_entry");
}

/// A deleted property key removes only its dimension rows: the project's
/// days stay in the sample, totals compared, the dimension hash not.
#[test]
fn restore_verify_frozen_property_key_project_compares_totals_only() {
    let mut registry = RegistrySnapshot::default();
    registry
        .deleted_keys
        .insert(PROJECT, ["plan".to_owned()].into());
    let exclusions = FrozenExclusions::new(&registry, &[], &[]);
    let mut sample = FrozenSample::new("seed", &exclusions);
    sample.visit(vec![digest_row(PROJECT, 12)]);
    let (chosen, skips) = sample.finish();
    assert_eq!(chosen.len(), 1);
    assert!(skips.registry.is_empty());
    let skip = exclusions.dim_hash_skip(PROJECT);
    assert_eq!(skip, Some("skipped_property_key_entry"));
    let mut evidence = digest_evidence([8; 32]);
    evidence.days[0].dim_hash_skip = skip;
    let Outcome::Passed(details) = frozen_day_digest(&evidence) else {
        panic!("another dimension hash passes when it is not compared");
    };
    assert_eq!(
        details["dim_hash_not_compared"][0]["dim_hash"],
        "skipped_property_key_entry"
    );
    if let Some(recomputed) = evidence.days[0].recomputed.as_mut() {
        recomputed.totals.visits += 1;
    }
    assert_eq!(
        first_problem(&frozen_day_digest(&evidence)),
        "totals_differ"
    );
    // A project entry beside the key still leaves the project out entirely.
    registry.projects.insert(PROJECT, 1);
    let exclusions = FrozenExclusions::new(&registry, &[], &[]);
    assert_eq!(exclusions.dim_hash_skip(PROJECT), None);
    assert_eq!(exclusions.registry[&PROJECT], "project_entry");
}

#[test]
fn restore_verify_agg_day_fails_a_day_raw_has_and_agg_day_lacks() {
    let missing = agg_day(&agg_evidence(VerifyOutcome::MissingStored {
        recomputed: super::tests::snapshot(3),
    }));
    assert_eq!(code(&missing), Some("agg_day_mismatch"));
    // Every event filtered out by the registry: nothing to store.
    assert!(agg_day(&agg_evidence(VerifyOutcome::MissingBoth)).passed());
    let none = AggDayEvidence {
        seed: "seed".to_owned(),
        days: Vec::new(),
    };
    let Outcome::Passed(details) = agg_day(&none) else {
        panic!("raw with no eligible day passes");
    };
    assert_eq!(details["checked"], 0);
}

#[test]
fn restore_verify_agg_day_waits_for_the_westernmost_day() {
    let at = |text: &str| {
        DateTime::parse_from_rfc3339(text)
            .expect("time")
            .with_timezone(&Utc)
    };
    // Dec 15 closes in UTC−12 at Dec 16 12:00 UTC; a builder cycle later.
    assert_eq!(
        closed_for_every_project(at("2026-12-17T12:00:00Z")),
        NaiveDate::from_ymd_opt(2026, 12, 15)
    );
    assert_eq!(
        closed_for_every_project(at("2026-12-17T11:59:00Z")),
        NaiveDate::from_ymd_opt(2026, 12, 14)
    );
}
