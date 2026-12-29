//! What only the product writer (`PgJournalWriter`) can get wrong, in both
//! runs: the key request it builds for the lookup windows and the columns of
//! the record it inserts. The engine-level scenarios of `windows` and
//! `payload` use their own resolver and would stay green.
use crate::support::adapter;
use crate::support::{
    Batch, Business, Event, Harness, ORGANIZATION, Outcome, PROJECT, admin, environment, event_id,
    harness, outcomes, production,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use metrilark_ingestion::journal_pg::{AfterLocks, TestHooks};
use sqlx::{PgPool, Row};
use std::sync::Arc;
use tokio::time::Instant;
use uuid::Uuid;

/// Stored at the edges of a window of `hours`: the first instant inside, one
/// microsecond before it, the last instant inside and the first one after.
fn edges(received_at: DateTime<Utc>, hours: i64) -> [DateTime<Utc>; 4] {
    let lower = received_at - Duration::hours(hours);
    let upper = received_at + Duration::hours(1);
    let micro = Duration::microseconds(1);
    [lower, lower - micro, upper - micro, upper]
}

/// An engine whose `seed` runs after the locks, before the lookup snapshot.
async fn seeded(seed: AfterLocks) -> Harness {
    let hooks = TestHooks {
        after_locks: Some(seed),
        ..TestHooks::default()
    };
    harness(1, production(), hooks).await
}

const CLEANER: i16 = metrilark_ingestion::pii::CLEANER_VERSION.cast_signed();

async fn store_event_key(admin: &PgPool, environment: Uuid, id: &str, at: DateTime<Utc>) {
    sqlx::query("INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) VALUES ($1, 1, $2, $3, $4, $5, 1, 1, $6)")
        .bind(environment)
        .bind(id)
        .bind(at)
        .bind(ORGANIZATION)
        .bind(Event::new(id).fp.to_vec())
        .bind(CLEANER)
        .execute(admin)
        .await
        .expect("stored event key");
}

async fn store_business_key(admin: &PgPool, environment: Uuid, tag: [u8; 16], at: DateTime<Utc>) {
    sqlx::query("INSERT INTO journal.dedup_business_key (environment_id, name, bk_tag, kid, accepted_at, organization_id, original_event_id) VALUES ($1, 'checkout', $2, 1, $3, $4, 'e3-stored-original-0001')")
        .bind(environment)
        .bind(tag.to_vec())
        .bind(at)
        .bind(ORGANIZATION)
        .execute(admin)
        .await
        .expect("stored business key");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn product_writer_decides_on_the_event_window_edges() {
    let admin = admin().await;
    let environment = environment();
    let ids: Vec<String> = (0..4).map(|edge| event_id(&format!("pw{edge}"))).collect();
    let (seed_admin, seed_ids) = (admin.clone(), ids.clone());
    let writer = seeded(Arc::new(move |received_at| {
        let (admin, ids) = (seed_admin.clone(), seed_ids.clone());
        Box::pin(async move {
            for (id, at) in ids.iter().zip(edges(received_at, 96)) {
                store_event_key(&admin, environment, id, at).await;
            }
        })
    }))
    .await;
    let batch = Batch::new(environment, ids.iter().map(|id| Event::new(id)).collect());
    let (decided, received_at) = outcomes(adapter::write(&writer, &batch, Instant::now()).await);
    let [lower, _, last_inside, _] = edges(received_at, 96);
    assert_eq!(
        decided,
        vec![
            Outcome::Duplicate {
                accepted_at: lower,
                business: false
            },
            Outcome::Accepted,
            Outcome::Duplicate {
                accepted_at: last_inside,
                business: false
            },
            Outcome::Accepted,
        ],
        "96 h back inclusive and one hour ahead exclusive, as the lookup"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn product_writer_decides_on_the_business_window_edges() {
    let admin = admin().await;
    let environment = environment();
    let tags: Vec<[u8; 16]> = (0..4_u8).map(|edge| [0xc0 + edge; 16]).collect();
    let (seed_admin, seed_tags) = (admin.clone(), tags.clone());
    let writer = seeded(Arc::new(move |received_at| {
        let (admin, tags) = (seed_admin.clone(), seed_tags.clone());
        Box::pin(async move {
            for (tag, at) in tags.iter().zip(edges(received_at, 168)) {
                store_business_key(&admin, environment, *tag, at).await;
            }
        })
    }))
    .await;
    let events = tags
        .iter()
        .map(|tag| Event {
            business: Some(Business {
                name: "checkout".into(),
                tags: vec![(1, *tag)],
            }),
            ..Event::new(&event_id("pb"))
        })
        .collect();
    let (decided, received_at) =
        outcomes(adapter::write(&writer, &Batch::new(environment, events), Instant::now()).await);
    let [lower, _, last_inside, _] = edges(received_at, 168);
    assert_eq!(
        decided,
        vec![
            Outcome::Duplicate {
                accepted_at: lower,
                business: true
            },
            Outcome::Accepted,
            Outcome::Duplicate {
                accepted_at: last_inside,
                business: true
            },
            Outcome::Accepted,
        ],
        "168 h back inclusive and one hour ahead exclusive, as the lookup"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn product_writer_stores_the_record_and_its_keys_column_by_column() {
    let admin = admin().await;
    let environment = environment();
    let writer = harness(1, production(), TestHooks::default()).await;
    let id = event_id("columns");
    let tag = [0xd1_u8; 16];
    let event = Event {
        business: Some(Business {
            name: "purchase".into(),
            tags: vec![(1, tag)],
        }),
        ..Event::new(&id)
    };
    let fingerprint = event.fp;
    let batch = Batch::new(environment, vec![event]);
    let (decided, received_at) = outcomes(adapter::write(&writer, &batch, Instant::now()).await);
    assert_eq!(decided, vec![Outcome::Accepted]);

    let row = sqlx::query("SELECT accepted_at, organization_id, project_id, environment_id, env_kind, source_class, bill_class, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version, payload_format, batch_index, record_bytes, late, clock_skew, has_business_key, payload FROM journal.event WHERE event_id = $1")
        .bind(&id)
        .fetch_one(&admin)
        .await
        .expect("stored record");
    assert_eq!(row.get::<DateTime<Utc>, _>("accepted_at"), received_at);
    assert_eq!(
        (
            row.get::<Uuid, _>("organization_id"),
            row.get::<Uuid, _>("project_id"),
            row.get::<Uuid, _>("environment_id"),
        ),
        (ORGANIZATION, PROJECT, environment)
    );
    // Production, trusted_server (it carries a business key), billable.
    assert_eq!(
        (
            row.get::<i16, _>("env_kind"),
            row.get::<i16, _>("source_class"),
            row.get::<i16, _>("bill_class"),
        ),
        (1, 2, 1)
    );
    assert_eq!(
        (
            row.get::<i64, _>("generation"),
            row.get::<NaiveDate, _>("analytic_date"),
            row.get::<i32, _>("tariff_rules_version"),
        ),
        (1, received_at.date_naive(), 1)
    );
    assert_eq!(
        (
            row.get::<i16, _>("schema_version"),
            row.get::<i16, _>("cleaner_version"),
            row.get::<i16, _>("payload_format"),
            row.get::<i16, _>("batch_index"),
        ),
        (1, CLEANER, 1, 0)
    );
    assert_eq!(
        (
            row.get::<bool, _>("late"),
            row.get::<bool, _>("clock_skew"),
            row.get::<bool, _>("has_business_key"),
        ),
        (false, false, true)
    );
    let payload: Vec<u8> = row.get("payload");
    assert_eq!(
        i64::from(row.get::<i32, _>("record_bytes")),
        i64::try_from(payload.len()).expect("length") + 120
    );
    let stored: serde_json::Value = serde_json::from_slice(&payload).expect("payload JSON");
    assert_eq!(
        (
            &stored["name"],
            &stored["project_tz"],
            &stored["config_version"]
        ),
        (
            &serde_json::json!("purchase"),
            &serde_json::json!("UTC"),
            &serde_json::json!(1)
        )
    );
    assert!(
        stored["visitor_id"].is_null(),
        "a trusted server has no visitor"
    );

    let key = sqlx::query("SELECT source_class, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version FROM journal.dedup_event_key WHERE environment_id = $1 AND event_id = $2")
        .bind(environment)
        .bind(&id)
        .fetch_one(&admin)
        .await
        .expect("stored event key");
    assert_eq!(
        (
            key.get::<i16, _>("source_class"),
            key.get::<DateTime<Utc>, _>("accepted_at"),
            key.get::<Uuid, _>("organization_id"),
            key.get::<Vec<u8>, _>("fp_tag"),
        ),
        (2, received_at, ORGANIZATION, fingerprint.to_vec())
    );
    assert_eq!(
        (
            key.get::<i16, _>("kid"),
            key.get::<i16, _>("fp_v"),
            key.get::<i16, _>("cleaner_version"),
        ),
        (1, 1, CLEANER)
    );
    let business = sqlx::query("SELECT name, bk_tag, kid, accepted_at, organization_id FROM journal.dedup_business_key WHERE environment_id = $1 AND original_event_id = $2")
        .bind(environment)
        .bind(&id)
        .fetch_all(&admin)
        .await
        .expect("stored business key");
    assert_eq!(business.len(), 1, "one key, under the current kid");
    assert_eq!(
        (
            business[0].get::<String, _>("name"),
            business[0].get::<Vec<u8>, _>("bk_tag"),
            business[0].get::<i16, _>("kid"),
            business[0].get::<DateTime<Utc>, _>("accepted_at"),
            business[0].get::<Uuid, _>("organization_id"),
        ),
        (
            "purchase".to_owned(),
            tag.to_vec(),
            1,
            received_at,
            ORGANIZATION
        )
    );
}
