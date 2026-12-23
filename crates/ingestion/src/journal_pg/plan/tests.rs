use super::{PreparedRequest, expect_rows};
use crate::journal_pg::types::{
    BusinessGroup, BusinessKeyInsert, EventGroup, EventKeyInsert, InsertPlan, KeyMatchRows,
    KeyRequest, PayloadFormat, RecordInsert, StoredBusinessKey, StoredEventKey,
};
use crate::journal_pg::{EngineError, business_lock_hash, event_lock_hash};
use chrono::{NaiveDate, TimeZone, Utc};
use uuid::Uuid;

const ENV: Uuid = Uuid::from_u128(0x9000_0000_0000_4000_8000_0000_0000_0001);
const ORG: Uuid = Uuid::from_u128(0x7000_0000_0000_4000_8000_0000_0000_000a);

fn request() -> KeyRequest {
    KeyRequest {
        events: vec![
            EventGroup {
                environment_id: ENV,
                source_class: 1,
                event_ids: vec!["event-a-0000000001".into(), "event-b-0000000001".into()],
            },
            EventGroup {
                environment_id: ENV,
                source_class: 1,
                event_ids: vec!["event-a-0000000001".into()],
            },
        ],
        businesses: vec![BusinessGroup {
            environment_id: ENV,
            name: "purchase".into(),
            tags: vec![[1; 16], [2; 16]],
        }],
    }
}

fn record(event_id: &str, business: bool) -> RecordInsert {
    RecordInsert {
        organization_id: ORG,
        project_id: ORG,
        environment_id: ENV,
        env_kind: 1,
        source_class: 1,
        bill_class: 1,
        event_id: event_id.into(),
        generation: 1,
        analytic_date: NaiveDate::from_ymd_opt(2026, 11, 17).expect("date"),
        tariff_rules_version: 1,
        schema_version: 1,
        cleaner_version: 1,
        payload_format: PayloadFormat::V1,
        batch_index: 0,
        late: false,
        clock_skew: false,
        has_business_key: business,
        payload: b"{}".to_vec(),
    }
}

fn event_key(event_id: &str) -> EventKeyInsert {
    EventKeyInsert {
        environment_id: ENV,
        source_class: 1,
        event_id: event_id.into(),
        organization_id: ORG,
        fp_tag: [9; 16],
        kid: 1,
        fp_v: 1,
        cleaner_version: 1,
    }
}

fn business_key(tag: u8, kid: i16) -> BusinessKeyInsert {
    BusinessKeyInsert {
        environment_id: ENV,
        name: "purchase".into(),
        bk_tag: [tag; 16],
        kid,
        organization_id: ORG,
        original_event_id: "event-a-0000000001".into(),
    }
}

fn plan() -> InsertPlan<()> {
    InsertPlan {
        output: (),
        event_keys: vec![event_key("event-a-0000000001")],
        business_keys: vec![business_key(1, 1), business_key(2, 2)],
        records: vec![record("event-a-0000000001", true)],
    }
}

#[test]
fn request_is_deduplicated_and_lock_hashes_cover_every_key() {
    let prepared = PreparedRequest::new(request()).expect("valid");
    assert_eq!(prepared.keys.events.len(), 1);
    assert_eq!(prepared.keys.events[0].event_ids.len(), 2);
    let mut expected = vec![
        event_lock_hash(ENV, 1, "event-a-0000000001"),
        event_lock_hash(ENV, 1, "event-b-0000000001"),
        business_lock_hash(ENV, "purchase", &[1; 16]),
        business_lock_hash(ENV, "purchase", &[2; 16]),
    ];
    expected.sort_unstable();
    assert_eq!(prepared.lock_hashes, expected);
    assert!(prepared.has_business_keys);
}

#[test]
fn empty_or_oversized_requests_are_refused_before_begin() {
    assert!(matches!(
        PreparedRequest::new(KeyRequest::default()),
        Err(EngineError::InvalidRequest(_))
    ));
    let ids = (0..101).map(|i| format!("event-{i:012}")).collect();
    let big = KeyRequest {
        events: vec![EventGroup {
            environment_id: ENV,
            source_class: 1,
            event_ids: ids,
        }],
        businesses: vec![],
    };
    assert!(matches!(
        PreparedRequest::new(big),
        Err(EngineError::InvalidRequest(_))
    ));
}

#[test]
fn bound_insert_if_absent_plan_passes() {
    let prepared = PreparedRequest::new(request()).expect("valid");
    prepared
        .check_plan(&plan(), &KeyMatchRows::default())
        .expect("bound plan");
}

#[test]
fn foreign_present_or_unbound_rows_are_refused() {
    let prepared = PreparedRequest::new(request()).expect("valid");
    let mut foreign = plan();
    foreign.event_keys[0].source_class = 2;
    foreign.records[0].source_class = 2;
    assert!(
        prepared
            .check_plan(&foreign, &KeyMatchRows::default())
            .is_err(),
        "other source_class is outside the lock domain"
    );
    let mut other_tag = plan();
    other_tag.business_keys[1].bk_tag = [3; 16];
    assert!(
        prepared
            .check_plan(&other_tag, &KeyMatchRows::default())
            .is_err(),
        "tag not locked"
    );
    let at = Utc
        .with_ymd_and_hms(2026, 11, 17, 0, 0, 0)
        .single()
        .expect("time");
    let present = KeyMatchRows {
        events: vec![StoredEventKey {
            environment_id: ENV,
            source_class: 1,
            event_id: "event-a-0000000001".into(),
            accepted_at: at,
            organization_id: ORG,
            fp_tag: vec![9; 16],
            kid: 1,
            fp_v: 1,
            cleaner_version: 1,
        }],
        businesses: vec![],
    };
    assert!(
        prepared.check_plan(&plan(), &present).is_err(),
        "insert-if-absent"
    );
    // Stored X/kidA with tag 2 (any stored kid) blocks inserting tag 2 again.
    let stored_business = KeyMatchRows {
        events: vec![],
        businesses: vec![StoredBusinessKey {
            environment_id: ENV,
            name: "purchase".into(),
            bk_tag: vec![2; 16],
            kid: 7,
            accepted_at: at,
            organization_id: ORG,
            original_event_id: "older-event-00000001".into(),
        }],
    };
    assert!(prepared.check_plan(&plan(), &stored_business).is_err());
    let mut orphan = plan();
    orphan.records.clear();
    assert!(
        prepared
            .check_plan(&orphan, &KeyMatchRows::default())
            .is_err(),
        "key without record"
    );
    let mut no_flag = plan();
    no_flag.records[0].has_business_key = false;
    assert!(
        prepared
            .check_plan(&no_flag, &KeyMatchRows::default())
            .is_err(),
        "business key needs a business record"
    );
    let mut duplicate = plan();
    duplicate.business_keys.push(business_key(1, 1));
    assert!(
        prepared
            .check_plan(&duplicate, &KeyMatchRows::default())
            .is_err()
    );
}

#[test]
fn business_records_need_keys_and_organizations_must_match() {
    let prepared = PreparedRequest::new(request()).expect("valid");
    let mut uncovered = plan();
    uncovered.business_keys.clear();
    assert_eq!(
        prepared.check_plan(&uncovered, &KeyMatchRows::default()),
        Err(EngineError::InvalidPlan(
            "business record without a planned business key"
        ))
    );
    let mut event_org = plan();
    event_org.event_keys[0].organization_id = Uuid::nil();
    assert_eq!(
        prepared.check_plan(&event_org, &KeyMatchRows::default()),
        Err(EngineError::InvalidPlan(
            "event key organization differs from its record"
        ))
    );
    let mut business_org = plan();
    business_org.business_keys[0].organization_id = Uuid::nil();
    assert_eq!(
        prepared.check_plan(&business_org, &KeyMatchRows::default()),
        Err(EngineError::InvalidPlan(
            "business key organization differs from its record"
        ))
    );
}

#[test]
fn inserted_row_counts_must_equal_the_plan() {
    assert_eq!(expect_rows(3, 3), Ok(()));
    for inserted in [0, 2, 4] {
        assert_eq!(
            expect_rows(3, inserted),
            Err(EngineError::InvalidPlan(
                "inserted rows differ from the plan"
            ))
        );
    }
}
