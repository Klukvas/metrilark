use super::confirm::{applied_max, decide, events_to_apply, registry_floor};
use super::read::{lifecycle_event, read_copy, registry_entry};
use super::void::{message, verified_void, void_key};
use super::{CopyEvent, CopyState, Decision, Mode, PROMOTE_MIN_AGE, VoidKey, VoidRecord};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Duration, TimeZone, Utc};
use metrilark_storage::lifecycle_copy::{
    CopyError, CopyHistory, FirstObject, HistoryFuture, HistoryPrefix, RegistryEntry,
};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::collections::BTreeSet;
use uuid::Uuid;

const SEED: [u8; 32] = [7; 32];

fn day(day: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, day, 4, 0, 0).unwrap()
}

fn test_key() -> (Ed25519KeyPair, VoidKey) {
    let pair = Ed25519KeyPair::from_seed_unchecked(&SEED).expect("seed");
    let public: [u8; 32] = pair.public_key().as_ref().try_into().expect("32 bytes");
    (pair, VoidKey::new(public))
}

fn entry(seq: i64, kind: &str, project: Uuid) -> RegistryEntry {
    RegistryEntry {
        registry_seq: seq,
        id: Uuid::from_u128(1000 + seq as u128),
        kind: kind.to_owned(),
        organization_id: Some(Uuid::from_u128(1)),
        project_id: (kind != "organization").then_some(project),
        user_id: None,
        up_to_generation: None,
        key_name: (kind == "property_key").then(|| "plan".to_owned()),
        fenced_at: day(10),
    }
}

fn object(key: String, body: Vec<u8>, stored: u32) -> FirstObject {
    FirstObject {
        key,
        last_modified: day(stored),
        body,
    }
}

fn copy_entry(entry: &RegistryEntry, stored: u32) -> super::CopyEntry {
    registry_entry(&object(entry.key(), entry.body(), stored)).expect("entry")
}

fn scheduled(entry: &RegistryEntry, stored: u32) -> CopyEvent {
    CopyEvent {
        lifecycle_seq: 40,
        deletion_job_id: Some(entry.id),
        target_kind: entry.kind.clone(),
        target_id: entry.project_id.expect("project"),
        event: "scheduled".to_owned(),
        at: day(stored),
        stored_at: day(stored),
    }
}

fn signed_void(pair: &Ed25519KeyPair, seq: i64, id: Uuid) -> FirstObject {
    let signature = STANDARD.encode(pair.sign(message(seq, id).as_bytes()).as_ref());
    let body = serde_json::json!({"registry_seq": seq, "id": id, "signature": signature});
    object(void_key(seq), body.to_string().into_bytes(), 12)
}

#[test]
fn reconcile_confirm_and_registry_void() {
    let project = Uuid::from_u128(2);
    let fenced = entry(5, "project", project);
    let copy = copy_entry(&fenced, 20);
    let old_enough = [scheduled(&fenced, 13)];
    let too_recent = [scheduled(&fenced, 14)];
    let decide_with = |events: &[CopyEvent], voids: &[VoidRecord], mode, confirm| {
        decide(&copy, events, voids, mode, confirm, false)
    };
    // Promote: a scheduled object ≥ 7 days older applies; one day short holds.
    assert_eq!(PROMOTE_MIN_AGE, Duration::days(7));
    assert_eq!(
        decide_with(&old_enough, &[], Mode::Promote, false),
        Decision::Apply
    );
    assert_eq!(
        decide_with(&too_recent, &[], Mode::Promote, false),
        Decision::Hold
    );
    // PITR: nothing without --confirm, everything with it.
    assert_eq!(
        decide_with(&old_enough, &[], Mode::Pitr, false),
        Decision::Hold
    );
    assert_eq!(decide_with(&[], &[], Mode::Pitr, true), Decision::Apply);
    // A verified void of this entry beats any confirmation; another id does not.
    let (pair, key) = test_key();
    let void = verified_void(&signed_void(&pair, 5, fenced.id), &key).expect("void");
    assert_eq!(
        decide_with(&old_enough, &[void], Mode::Promote, true),
        Decision::Void
    );
    let other = VoidRecord {
        id: Uuid::nil(),
        ..void
    };
    assert_eq!(
        decide_with(&[], &[other], Mode::Pitr, true),
        Decision::Apply
    );
    // Present stays present.
    assert_eq!(
        decide(&copy, &[], &[], Mode::Pitr, true, true),
        Decision::Present
    );
}

/// `restore verify` check 5: a voided newest entry, or one still held, is
/// not a number the control plane had to spend.
#[test]
fn applied_max_leaves_out_voided_and_held_entries() {
    let project = Uuid::from_u128(2);
    let applied = entry(5, "project", project);
    let held = entry(6, "project", project);
    let voided = entry(7, "project", project);
    let (pair, key) = test_key();
    let mut copy = CopyState {
        registry: [&applied, &held, &voided]
            .map(|entry| copy_entry(entry, 20))
            .to_vec(),
        ..CopyState::default()
    };
    assert_eq!(applied_max(&copy, &BTreeSet::new()), Some(7));
    copy.voids
        .push(verified_void(&signed_void(&pair, 7, voided.id), &key).expect("void"));
    assert_eq!(applied_max(&copy, &BTreeSet::new()), Some(6));
    assert_eq!(applied_max(&copy, &BTreeSet::from([6])), Some(5));
    assert_eq!(applied_max(&copy, &BTreeSet::from([5, 6])), None);
}

#[test]
fn promote_rule_never_applies_a_property_key() {
    let project = Uuid::from_u128(2);
    let key_entry = entry(6, "property_key", project);
    let key_copy = copy_entry(&key_entry, 20);
    let events = [scheduled(&key_entry, 1)];
    assert_eq!(
        decide(&key_copy, &events, &[], Mode::Promote, false, false),
        Decision::Hold
    );
}

#[test]
fn void_signature_binds_number_id_and_key() {
    let (pair, key) = test_key();
    let id = Uuid::from_u128(9);
    assert!(verified_void(&signed_void(&pair, 3, id), &key).is_some());
    // Wrong key: the compiled development key has no private half.
    assert!(verified_void(&signed_void(&pair, 3, id), &VoidKey::compiled()).is_none());
    // The object under another number, or a signature over another id.
    let mut moved = signed_void(&pair, 3, id);
    moved.key = void_key(4);
    assert!(verified_void(&moved, &key).is_none());
    let forged = signed_void(&pair, 3, Uuid::from_u128(10));
    let mut body: serde_json::Value = serde_json::from_slice(&forged.body).expect("json");
    body["id"] = serde_json::json!(id);
    let tampered = object(void_key(3), body.to_string().into_bytes(), 12);
    assert!(verified_void(&tampered, &key).is_none());
}

#[test]
fn copy_objects_must_match_their_keys() {
    let fenced = entry(5, "project", Uuid::from_u128(2));
    assert!(registry_entry(&object(fenced.key(), fenced.body(), 1)).is_some());
    let renamed = object("registry/6-project-x.json".to_owned(), fenced.body(), 1);
    assert!(registry_entry(&renamed).is_none());
    let job = Uuid::from_u128(77);
    let body = serde_json::json!({"lifecycle_seq": 8, "deletion_job_id": job,
        "target": {"kind": "project", "id": Uuid::from_u128(2)}, "event": "scheduled", "at": day(3)});
    let key = format!("lifecycle/8-{job}-scheduled.json");
    let event =
        lifecycle_event(&object(key.clone(), body.to_string().into_bytes(), 3)).expect("event");
    assert_eq!((event.lifecycle_seq, event.deletion_job_id), (8, Some(job)));
    let cancelled = format!("lifecycle/8-{job}-cancelled.json");
    assert!(lifecycle_event(&object(cancelled, body.to_string().into_bytes(), 3)).is_none());
}

#[test]
fn reconcile_applies_copy_and_rebuilds_hold() {
    // Step 2's selection: every event the control plane lacks, plus the
    // newest event of each job even when present (its 72 hours and letter).
    let job = |n| Some(Uuid::from_u128(n));
    let event = |seq, deletion_job_id, kind: &str| CopyEvent {
        lifecycle_seq: seq,
        deletion_job_id,
        target_kind: "project".to_owned(),
        target_id: Uuid::from_u128(2),
        event: kind.to_owned(),
        at: day(1),
        stored_at: day(1),
    };
    let events = [
        event(1, job(1), "scheduled"),
        event(2, job(1), "cancelled"),
        event(3, job(2), "scheduled"),
        event(4, None, "deleted"),
        event(5, job(1), "scheduled"),
    ];
    let present: BTreeSet<i64> = [1, 2, 3, 4].into();
    let chosen: Vec<i64> = events_to_apply(&events, &present)
        .iter()
        .map(|event| event.lifecycle_seq)
        .collect();
    assert_eq!(chosen, [3, 5]);
    let none_present: Vec<i64> = events_to_apply(&events, &BTreeSet::new())
        .iter()
        .map(|event| event.lifecycle_seq)
        .collect();
    assert_eq!(none_present, [1, 2, 3, 4, 5]);
}

#[derive(Debug)]
struct Store(Vec<FirstObject>);

impl CopyHistory for Store {
    fn read_first(&self, prefix: HistoryPrefix) -> HistoryFuture<'_> {
        let objects = self
            .0
            .iter()
            .filter(|object| prefix.holds(&object.key))
            .cloned()
            .collect();
        Box::pin(async move { Ok::<_, CopyError>(objects) })
    }
}

#[tokio::test]
async fn read_copy_skips_what_does_not_verify_and_reports_the_maximum() {
    let (pair, key) = test_key();
    let fenced = entry(12, "project", Uuid::from_u128(2));
    let store = Store(vec![
        object(fenced.key(), fenced.body(), 20),
        object("registry/13-user-x.json".to_owned(), b"{}".to_vec(), 20),
        signed_void(&pair, 12, fenced.id),
        object(void_key(99), b"{\"registry_seq\":99}".to_vec(), 20),
    ]);
    let state = read_copy(&store, &key).await.expect("copy");
    assert_eq!(state.registry.len(), 1);
    assert_eq!(state.voids.len(), 1);
    assert_eq!(state.skipped, 2);
    assert_eq!(state.max_seq(), 12);
}

#[test]
fn registry_floor_covers_journal_and_voids_without_entries() {
    let project = Uuid::from_u128(2);
    let held = copy_entry(&entry(41, "property_key", project), 11);
    let copy = CopyState {
        registry: vec![held],
        ..CopyState::default()
    };
    // lower_bound = max(copy 41, journal 90) + 1: the next number is 91.
    assert_eq!(registry_floor(&copy, 91), 90);
    let voided = CopyState {
        voids: vec![VoidRecord {
            registry_seq: 120,
            id: Uuid::from_u128(9),
        }],
        ..copy
    };
    assert_eq!(registry_floor(&voided, 91), 120);
    assert_eq!(registry_floor(&CopyState::default(), 1), 0);
}

#[test]
fn lower_bound_refuses_overflow_instead_of_wrapping() {
    use super::{ReconcileError, lower_bound};
    assert_eq!(lower_bound(41, 90), Ok(91));
    assert_eq!(lower_bound(0, 0), Ok(1));
    let out_of_range = Err(ReconcileError("registry_seq_out_of_range"));
    assert_eq!(lower_bound(i64::MAX, 0), out_of_range);
    assert_eq!(lower_bound(5, i64::MAX), out_of_range);
}

#[tokio::test]
async fn read_copy_skips_numbers_above_the_sanity_bound() {
    use super::MAX_COPY_SEQ;
    let (pair, key) = test_key();
    let project = Uuid::from_u128(2);
    let highest = entry(MAX_COPY_SEQ, "project", project);
    let forged = entry(MAX_COPY_SEQ + 1, "project", project);
    let near_max = entry(i64::MAX, "project", project);
    let job = Uuid::from_u128(77);
    let event = |seq: i64| {
        let body = serde_json::json!({"lifecycle_seq": seq, "deletion_job_id": job,
            "target": {"kind": "project", "id": project}, "event": "scheduled", "at": day(3)});
        object(
            format!("lifecycle/{seq}-{job}-scheduled.json"),
            body.to_string().into_bytes(),
            3,
        )
    };
    let store = Store(vec![
        object(highest.key(), highest.body(), 20),
        object(forged.key(), forged.body(), 20),
        object(near_max.key(), near_max.body(), 20),
        event(MAX_COPY_SEQ + 1),
        event(i64::MAX),
        signed_void(&pair, MAX_COPY_SEQ + 1, forged.id),
    ]);
    let state = read_copy(&store, &key).await.expect("copy");
    assert_eq!(state.registry.len(), 1);
    assert!(state.lifecycle.is_empty());
    assert!(state.voids.is_empty());
    assert_eq!(state.skipped, 5);
    assert_eq!(state.max_seq(), MAX_COPY_SEQ);
}

/// The `job IN (...)` set that follows `marker` in `source`, unquoted.
fn pause_jobs(source: &str, marker: &str) -> BTreeSet<String> {
    let after = &source[source.find(marker).expect("marker") + marker.len()..];
    let list = &after[after.find("job IN (").expect("job IN") + "job IN (".len()..];
    let list = &list[..list.find(')').expect("closing paren")];
    list.split(',')
        .map(|job| job.trim().trim_matches('\'').to_owned())
        .collect()
}

#[test]
fn owner_trigger_and_reconcile_share_the_runner_pause_set() {
    let reconcile = pause_jobs(include_str!("mod.rs"), "/*cp:reconcile_runner_paused*/");
    let trigger = pause_jobs(
        include_str!(
            "../../../../../../migrations/postgres/202612190003_restore_owner_alert.up.sql"
        ),
        "runner_paused := false;",
    );
    let expected: BTreeSet<String> = ["all", "deletion_runner"].map(String::from).into();
    assert_eq!(reconcile, expected);
    assert_eq!(trigger, reconcile);
}
