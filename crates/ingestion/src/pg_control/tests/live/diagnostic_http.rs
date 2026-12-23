//! HTTP + real `PgControl` diagnostic reserve limit (3-06 S4 review minor).
//! Run by the `integration` step (`--ignored ignored-only`).
//!
//! Lookup/admission use the live `ControlCore` record (FakeBudget): a dead
//! journal pool on bare `PgControl` refuses every write with
//! `BudgetSnapshotMissing`. Diagnostic lookup/reserve/outcome still go
//! through the real `PgControl` SQL against `cp_ingest`.
use super::{Live, ManualClock, backend, primary, seed::BACKEND};
use crate::http::tests::support::{Writer, call, ring};
use crate::http::{
    ControlPlane, Credential, DiagnosticLookup, DiagnosticOutcome, DiagnosticReserve, HttpConfig,
    Lookup, Resolved, ingest_router_with_config,
};
use crate::ids::encode_public;
use crate::journal::AuthorizedTenant;
use crate::pg_control::PgControl;
use crate::record::BillClass;
use axum::body::Body;
use axum::http::Request;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::sync::Arc;
use uuid::Uuid;

/// Auth and budget from a warm live record; diagnostic_* from real PgControl.
struct LivePgDiagnostic {
    pg: PgControl,
    record: Resolved,
}

impl ControlPlane for LivePgDiagnostic {
    async fn diagnostic_token_lookup(
        &self,
        digest: [u8; 32],
        tenant: &AuthorizedTenant,
    ) -> DiagnosticLookup {
        self.pg.diagnostic_token_lookup(digest, tenant).await
    }

    async fn diagnostic_token_reserve(
        &self,
        token_id: Uuid,
        tenant: &AuthorizedTenant,
        event_tag: [u8; 8],
    ) -> DiagnosticReserve {
        self.pg
            .diagnostic_token_reserve(token_id, tenant, event_tag)
            .await
    }

    fn diagnostic_token_outcome(
        &self,
        token_id: Uuid,
        project_id: Uuid,
        outcome: DiagnosticOutcome,
    ) {
        self.pg
            .diagnostic_token_outcome(token_id, project_id, outcome);
    }

    async fn lookup(&self, _: &Credential) -> Lookup {
        Lookup::Resolved(self.record.clone())
    }

    async fn refresh(&self, _: &Credential) -> Lookup {
        Lookup::Resolved(self.record.clone())
    }

    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

fn pg_control(pool: sqlx::PgPool) -> PgControl {
    let journal = PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new().port(1));
    PgControl::new(pool, journal, 1).with_local_delta(crate::journal_pg::LocalDelta::default())
}

fn payload(event_id: &str) -> Value {
    json!({
        "schema_version": 1,
        "event_id": event_id,
        "name": "purchase",
        "occurred_at": Utc::now(),
    })
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn ten_diagnostic_events_accept_and_the_eleventh_is_refused() {
    let live = Live::new("UTC").await;
    let token = encode_public("prod", "dt", &[9; 16]).expect("dt");
    let digest = Sha256::digest(token.as_bytes());
    let token_id: Uuid = sqlx::query_scalar(
        "INSERT INTO public.diagnostic_token (
            project_id, environment_id, source_class, token_hash, expires_at, created_by
         ) VALUES ($1, $2, 'trusted_server', $3, now() + interval '15 minutes', $4)
         RETURNING id",
    )
    .bind(live.seed.project)
    .bind(live.seed.production)
    .bind(digest.as_slice())
    .bind(live.seed.user)
    .fetch_one(live.admin())
    .await
    .expect("seed diagnostic_token");

    let record = primary(&live.core(&ManualClock::real()), &backend()).await;
    let control = Arc::new(LivePgDiagnostic {
        pg: pg_control(live.pool.clone()),
        record,
    });
    let writer = Arc::new(Writer::new());
    writer.journal.clocks.set_utc(Utc::now());
    let router = ingest_router_with_config(writer.clone(), control, ring(), HttpConfig::default())
        .expect("router");

    for index in 0..10 {
        let body = payload(&format!("019a0015-0000-7000-8000-{:012x}", index + 1));
        let (status, _, response) = call(&router, token_request(&token, body)).await;
        assert_eq!(status, 202, "event {index}: {response}");
    }
    assert_eq!(writer.calls(), 10);
    assert!(
        writer
            .journal
            .snapshot()
            .records
            .iter()
            .all(|record| record.bill_class == BillClass::Diagnostic)
    );

    let (status, _, body) = call(
        &router,
        token_request(&token, payload("019a0015-0000-7000-8000-00000000000b")),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "diagnostic_token_invalid");
    assert_eq!(writer.calls(), 10, "eleventh must not reach the journal");

    let tags: i32 = sqlx::query_scalar(
        "SELECT cardinality(used_event_tags) FROM public.diagnostic_token WHERE id=$1",
    )
    .bind(token_id)
    .fetch_one(live.admin())
    .await
    .expect("used tags");
    assert_eq!(tags, 10);
}

fn token_request(token: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/v1/events")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {BACKEND}"))
        .header("x-metrilark-diagnostic", token)
        .body(Body::from(body.to_string()))
        .expect("request")
}
