//! Lookup C on the real fixture: W±1 µs, strict upper, fresh READ COMMITTED
//! snapshot after the locks, groups/environments, no Cartesian, no kid predicate.
use crate::support::{
    Batch, Business, Event, Outcome, admin, environment, event_id, harness, outcomes, production,
    write_now,
};
use chrono::{DateTime, Duration, Utc};
use metrilark_ingestion::journal_pg::{
    AfterLocks, BusinessGroup, DurabilityBarrier, EventGroup, KeyMatchRows, KeyRequest, TestHooks,
    WriteFailure, WriteRequest,
};
use sqlx::PgPool;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::time::Instant;
use uuid::Uuid;

type Rows = Vec<(Uuid, i16, String, DateTime<Utc>)>;
type BusinessRows = Vec<(Uuid, String, [u8; 16], i16, DateTime<Utc>)>;

async fn insert_event_key(
    admin: &PgPool,
    (environment, source, id, at): &(Uuid, i16, String, DateTime<Utc>),
) {
    sqlx::query("INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) VALUES ($1, $2, $3, $4, $5, $6, 1, 1, 1)")
        .bind(environment).bind(source).bind(id).bind(at).bind(crate::support::ORGANIZATION).bind(vec![0x11_u8; 16])
        .execute(admin).await.expect("stored event key");
}

async fn insert_business_key(
    admin: &PgPool,
    (environment, name, tag, kid, at): &(Uuid, String, [u8; 16], i16, DateTime<Utc>),
) {
    sqlx::query("INSERT INTO journal.dedup_business_key (environment_id, name, bk_tag, kid, accepted_at, organization_id, original_event_id) VALUES ($1, $2, $3, $4, $5, $6, 'e3-stored-original-0001')")
        .bind(environment).bind(name).bind(tag.to_vec()).bind(kid).bind(at).bind(crate::support::ORGANIZATION)
        .execute(admin).await.expect("stored business key");
}

/// Runs one write whose resolver only records the matches and refuses
/// (rollback); `seed` runs after lock_keys, before the lookup snapshot.
async fn lookup_with<S>(keys: KeyRequest, seed: S) -> (KeyMatchRows, DateTime<Utc>)
where
    S: Fn(DateTime<Utc>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static,
{
    let seed: AfterLocks = Arc::new(seed);
    let hooks = TestHooks {
        after_locks: Some(seed),
        ..TestHooks::default()
    };
    let harness = harness(1, production(), hooks).await;
    let seen = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&seen);
    let request = WriteRequest {
        body_completed: Instant::now(),
        origin: harness.origin,
        keys,
        barrier: DurabilityBarrier::Required,
    };
    let result = harness
        .engine
        .write(
            request,
            move |input| -> Result<metrilark_ingestion::journal_pg::InsertPlan<()>, ()> {
                *sink.lock().expect("sink") = Some((input.matches.clone(), input.received_at));
                Err(())
            },
        )
        .await;
    assert!(
        matches!(result, Err(WriteFailure::Refused(()))),
        "resolver refusal rolls back cleanly"
    );
    assert_eq!(
        harness.engine.discarded_connections(),
        0,
        "a clean rollback keeps the connection"
    );
    let taken = seen.lock().expect("seen").take();
    taken.expect("resolver ran")
}

fn bounds(received_at: DateTime<Utc>, hours: i64) -> [DateTime<Utc>; 4] {
    let lower = received_at - Duration::hours(hours);
    let upper = received_at + Duration::hours(1);
    let micro = Duration::microseconds(1);
    [lower, lower - micro, upper - micro, upper]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn event_window_microsecond_bounds_fresh_snapshot() {
    let admin = admin().await;
    let groups = [(environment(), 1_i16), (environment(), 2_i16)];
    let ids: Vec<Vec<String>> = groups
        .iter()
        .map(|_| (0..4).map(|i| event_id(&format!("w{i}"))).collect())
        .collect();
    let (seed_ids, seed_admin) = (ids.clone(), admin.clone());
    let keys = KeyRequest {
        events: groups
            .iter()
            .zip(&ids)
            .map(|((environment, source), ids)| EventGroup {
                environment_id: *environment,
                source_class: *source,
                event_ids: ids.clone(),
            })
            .collect(),
        businesses: vec![],
    };
    let (matches, received_at) = lookup_with(keys, move |received_at| {
        let rows: Rows = groups
            .iter()
            .zip(&seed_ids)
            .flat_map(|((environment, source), ids)| {
                ids.iter()
                    .zip(bounds(received_at, 96))
                    .map(|(id, at)| (*environment, *source, id.clone(), at))
                    .collect::<Vec<_>>()
            })
            .collect();
        let admin = seed_admin.clone();
        Box::pin(async move {
            for row in &rows {
                insert_event_key(&admin, row).await;
            }
        })
    })
    .await;
    let mut found: Vec<(String, DateTime<Utc>)> = matches
        .events
        .iter()
        .map(|key| (key.event_id.clone(), key.accepted_at))
        .collect();
    found.sort();
    let [lower, _, upper_in, _] = bounds(received_at, 96);
    let mut expected: Vec<(String, DateTime<Utc>)> = ids
        .iter()
        .flat_map(|ids| [(ids[0].clone(), lower), (ids[2].clone(), upper_in)])
        .collect();
    expected.sort();
    // Rows committed after lock_keys are visible: the lookup snapshot is fresh.
    assert_eq!(
        found, expected,
        "lower inclusive, lower-1µs excluded, upper-1µs included, upper excluded, both groups"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn business_window_microsecond_bounds_fresh_snapshot() {
    let admin = admin().await;
    let groups = [
        (environment(), "checkout".to_owned()),
        (environment(), "signup".to_owned()),
    ];
    let tags: Vec<[u8; 16]> = (0..4_u8).map(|i| [0xb0 + i; 16]).collect();
    let (seed_groups, seed_tags, seed_admin) = (groups.clone(), tags.clone(), admin.clone());
    let keys = KeyRequest {
        events: vec![EventGroup {
            environment_id: groups[0].0,
            source_class: 2,
            event_ids: vec![event_id("bw")],
        }],
        businesses: groups
            .iter()
            .map(|(environment, name)| BusinessGroup {
                environment_id: *environment,
                name: name.clone(),
                tags: tags.clone(),
            })
            .collect(),
    };
    let (matches, received_at) = lookup_with(keys, move |received_at| {
        let rows: BusinessRows = seed_groups
            .iter()
            .flat_map(|(environment, name)| {
                seed_tags
                    .iter()
                    .zip(bounds(received_at, 168))
                    .map(|(tag, at)| (*environment, name.clone(), *tag, 1_i16, at))
                    .collect::<Vec<_>>()
            })
            .collect();
        let admin = seed_admin.clone();
        Box::pin(async move {
            for row in &rows {
                insert_business_key(&admin, row).await;
            }
        })
    })
    .await;
    let mut found: Vec<(String, Vec<u8>, DateTime<Utc>)> = matches
        .businesses
        .iter()
        .map(|key| (key.name.clone(), key.bk_tag.clone(), key.accepted_at))
        .collect();
    found.sort();
    let [lower, _, upper_in, _] = bounds(received_at, 168);
    let mut expected: Vec<(String, Vec<u8>, DateTime<Utc>)> = groups
        .iter()
        .flat_map(|(_, name)| {
            [
                (name.clone(), tags[0].to_vec(), lower),
                (name.clone(), tags[2].to_vec(), upper_in),
            ]
        })
        .collect();
    expected.sort();
    assert_eq!(found, expected, "168 h window, both groups");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn lookup_groups_environments_without_cartesian_or_kid_predicate() {
    let admin = admin().await;
    let (env_a, env_b) = (environment(), environment());
    let (x, y) = (event_id("x"), event_id("y"));
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&admin)
        .await
        .expect("now");
    for row in [
        (env_a, 2, x.clone(), now),
        (env_b, 1, x.clone(), now),
        (env_a, 1, y.clone(), now),
    ] {
        insert_event_key(&admin, &row).await;
    }
    let (t1, t2) = ([0xc1_u8; 16], [0xc2_u8; 16]);
    for row in [
        (env_a, "name_a".to_owned(), t2, 1, now),
        (env_a, "name_b".to_owned(), t1, 1, now),
        (env_a, "name_a".to_owned(), t1, 9, now),
        (env_b, "name_a".to_owned(), t1, 1, now),
    ] {
        insert_business_key(&admin, &row).await;
    }
    let keys = KeyRequest {
        events: vec![EventGroup {
            environment_id: env_a,
            source_class: 1,
            event_ids: vec![x, y.clone()],
        }],
        businesses: vec![
            BusinessGroup {
                environment_id: env_a,
                name: "name_a".into(),
                tags: vec![t1],
            },
            BusinessGroup {
                environment_id: env_a,
                name: "name_b".into(),
                tags: vec![t2],
            },
        ],
    };
    let (matches, _) = lookup_with(keys, |_| Box::pin(async {})).await;
    let events: Vec<_> = matches
        .events
        .iter()
        .map(|key| (key.environment_id, key.source_class, key.event_id.clone()))
        .collect();
    assert_eq!(
        events,
        vec![(env_a, 1, y)],
        "other source_class/environment never match"
    );
    let businesses: Vec<_> = matches
        .businesses
        .iter()
        .map(|key| {
            (
                key.environment_id,
                key.name.clone(),
                key.bk_tag.clone(),
                key.kid,
            )
        })
        .collect();
    // (name_a,t2) and (name_b,t1) would match a Cartesian name=ANY AND tag=ANY;
    // the stored kid 9 matches because kid is never a predicate.
    assert_eq!(
        businesses,
        vec![(env_a, "name_a".to_owned(), t1.to_vec(), 9)]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn business_kid_b_matches_stored_kid_a() {
    let admin = admin().await;
    let harness = harness(2, production(), TestHooks::default()).await;
    let env = environment();
    let (tag_a, tag_b) = ([0xa1_u8; 16], [0xa2_u8; 16]);
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&admin)
        .await
        .expect("now");
    insert_business_key(&admin, &(env, "purchase".to_owned(), tag_a, 1, now)).await;
    let business = |tags: Vec<(i16, [u8; 16])>| {
        Some(Business {
            name: "purchase".into(),
            tags,
        })
    };
    // X under kid B: the request carries the tags of both live kids, A and B.
    let both = Event {
        business: business(vec![(1, tag_a), (2, tag_b)]),
        ..Event::new(&event_id("kidb"))
    };
    let (result, _) = outcomes(write_now(&harness, &Batch::new(env, vec![both.clone()])).await);
    assert_eq!(
        result,
        vec![Outcome::Duplicate {
            accepted_at: now,
            business: true
        }]
    );
    assert_eq!(crate::support::count_events(&admin, &both.id).await, 0);
    // A request that only knew kid B's tag would miss the stored kid A row.
    let only_b = Event {
        business: business(vec![(2, tag_b)]),
        ..Event::new(&event_id("onlyb"))
    };
    let (result, _) = outcomes(write_now(&harness, &Batch::new(env, vec![only_b])).await);
    assert_eq!(result, vec![Outcome::Accepted]);
    // A new business key is stored under the current kid B (the reference
    // resolver stores every tag); a later request finds it by kid B's tag.
    let (tag_c, tag_d) = ([0xa3_u8; 16], [0xa4_u8; 16]);
    let fresh = Event {
        business: business(vec![(1, tag_c), (2, tag_d)]),
        ..Event::new(&event_id("fresh"))
    };
    let (result, accepted_at) = outcomes(write_now(&harness, &Batch::new(env, vec![fresh])).await);
    assert_eq!(result, vec![Outcome::Accepted]);
    let later = Event {
        business: business(vec![(2, tag_d)]),
        ..Event::new(&event_id("later"))
    };
    let (result, _) = outcomes(write_now(&harness, &Batch::new(env, vec![later])).await);
    assert_eq!(
        result,
        vec![Outcome::Duplicate {
            accepted_at,
            business: true
        }]
    );
}
