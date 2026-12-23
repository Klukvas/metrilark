//! The real `ingest` binary on real databases (2-26).
//!
//! Every other HTTP test of 2-02 runs on a fake control plane and a fake
//! journal, so the adapters the binary is built from (`PgControl`,
//! `PgJournalWriter`) were never executed. These tests start the binary under
//! its own logins and follow an event to its row in `journal.event`.
//!
//! Needs the fixture of `scripts/ci/journal_e3.py`: the two-node journal and a
//! migrated control-plane PostgreSQL. Nothing is skipped without it.
//!
//! The budget snapshot comes from the sampler inside the binary (2-30): no
//! test writes it, so a binary without its sampler fails every test here.
mod control_read;
mod durability;
mod epoch;
mod fixture;
mod http;
mod quota_admission;
mod quota_anomaly;
mod quota_mirror;
mod quota_rows;
mod quota_seed;
mod sampler;
mod startup;

use fixture::{
    Ingest, JournalTyped, Tenant, event_id, journal_admin, journal_payloads, journal_typed,
};
use http::{Key, Post, post};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

fn event(id: &str, name: &str) -> Value {
    json!({
        "schema_version": 1,
        "event_id": id,
        "name": name,
        "occurred_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    })
}

async fn send(ingest: &Ingest, key: Key<'_>, body: Value) -> http::Reply {
    post(
        ingest.addr,
        Post {
            key,
            forwarded_for: None,
            body,
        },
    )
    .await
}

/// G2-01 «Среды и доверие»: one UUID is independent across staging/production
/// and public/trusted; typed journal fields come from authorization, not the
/// event name (production-saas-plan «Среды и доверие», ADR-0002 §6–7).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn same_event_id_is_independent_across_environments_and_source_classes() {
    let tenant = Tenant::new().await;
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;
    // Plan/ADR: event_id uniqueness is per (environment, source_class).
    let id = Uuid::new_v4().to_string();
    let body = event(&id, "purchase");
    let scopes = [
        (
            "production public",
            Key::Public(&tenant.public_id),
            tenant.environment,
            1i16, // env_kind: production
            1i16, // source_class: public_browser
        ),
        (
            "production trusted",
            Key::Backend(&tenant.backend_secret),
            tenant.environment,
            1,
            2, // trusted_server
        ),
        (
            "staging public",
            Key::Public(&tenant.staging_public_id),
            tenant.staging_environment,
            2, // staging
            1,
        ),
        (
            "staging trusted",
            Key::Backend(&tenant.staging_backend_secret),
            tenant.staging_environment,
            2,
            2,
        ),
    ];

    for (label, key, _, _, _) in &scopes {
        let accepted = send(&ingest, *key, body.clone()).await;
        assert_eq!(accepted.status, 202, "{label}: {}", accepted.body);
        assert_eq!(accepted.outcome(), "accepted", "{label}");
    }

    let rows = journal_typed(&journal, &id).await;
    assert_eq!(rows.len(), 4, "one journal row per authorized scope");
    for (label, _, environment_id, env_kind, source_class) in &scopes {
        let row = rows
            .iter()
            .find(|row| {
                row.environment_id == *environment_id
                    && row.env_kind == *env_kind
                    && row.source_class == *source_class
            })
            .unwrap_or_else(|| panic!("missing typed row for {label}"));
        // bill_class is enrichment, not derived from the purchase name.
        assert_eq!(row.bill_class, 1, "{label}: billable");
        assert_eq!(row.payload["name"], "purchase", "{label}");
        if *source_class == 1 {
            assert!(
                row.payload["visitor_id"].is_u64(),
                "{label}: public_browser hashes a visitor"
            );
        } else {
            assert_eq!(
                row.payload["visitor_id"],
                Value::Null,
                "{label}: trusted_server has no visitor"
            );
        }
    }

    for (label, key, _, _, _) in &scopes {
        let repeated = send(&ingest, *key, body.clone()).await;
        assert_eq!(repeated.status, 202, "{label} repeat: {}", repeated.body);
        assert_eq!(
            repeated.outcome(),
            "duplicate",
            "{label}: duplicate only inside the same scope"
        );
    }
    assert_eq!(
        journal_typed(&journal, &id).await.len(),
        4,
        "repeats never write a fifth row"
    );
}

/// G2-06 «Доверенные события»: a public tracker purchase stays public_browser
/// and does not enter the trusted counter; a live backend key is trusted_server;
/// after control-plane revocation the same key is refused within cache TTL.
///
/// ADR-0001 §13 / OpenAPI `ingestEvents` + `revokeBackendKey`: positive key
/// cache TTL is 60 s from the CP request; ordinary revocation → 401
/// `unauthorized` no later than 60 s from COMMIT (not 410 — that is the
/// project-deletion path). Writes that land while the cache is still warm are
/// contractually billable; only the post-refusal window must stay empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn public_purchase_stays_public_and_revoked_backend_key_stops_within_ttl() {
    let tenant = Tenant::new().await;
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;

    let public_id = Uuid::new_v4().to_string();
    let public = send(
        &ingest,
        Key::Public(&tenant.public_id),
        event(&public_id, "purchase"),
    )
    .await;
    assert_eq!(public.status, 202, "{}", public.body);
    assert_eq!(public.outcome(), "accepted");
    let public_row = only_typed(&journal, &public_id).await;
    assert_eq!(public_row.env_kind, 1, "production");
    assert_eq!(
        public_row.source_class, 1,
        "public purchase is public_browser, not trusted"
    );
    assert_eq!(public_row.bill_class, 1);
    assert!(public_row.payload["visitor_id"].is_u64());

    // Sampler publishes the trusted counter cell; a public event must not fill it.
    let deadline = Instant::now() + Duration::from_secs(90);
    let counters = loop {
        let counted: (i64, i64) = sqlx::query_as(
            "SELECT COALESCE(sum(q.window_count) FILTER (WHERE q.source_class = 1), 0)::bigint, \
                    COALESCE(sum(q.window_count) FILTER (WHERE q.source_class = 2), 0)::bigint \
             FROM journal.budget_snapshot q \
             JOIN journal.budget_snapshot g ON g.scope = 'global' AND q.written_at = g.written_at \
             WHERE q.scope = 'quota' AND q.organization_id = $1",
        )
        .bind(tenant.organization)
        .fetch_one(&journal)
        .await
        .expect("quota counters by source_class");
        if counted.0 >= 1 {
            break counted;
        }
        assert!(
            Instant::now() < deadline,
            "sampler never counted the public purchase: {counted:?}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    assert_eq!(
        counters.1, 0,
        "public purchase must not enter the trusted_server counter: {counters:?}"
    );

    let trusted_id = Uuid::new_v4().to_string();
    let trusted = send(
        &ingest,
        Key::Backend(&tenant.backend_secret),
        event(&trusted_id, "purchase"),
    )
    .await;
    assert_eq!(trusted.status, 202, "{}", trusted.body);
    assert_eq!(trusted.outcome(), "accepted");
    let trusted_row = only_typed(&journal, &trusted_id).await;
    assert_eq!(trusted_row.source_class, 2, "backend key is trusted_server");
    assert_eq!(trusted_row.payload["visitor_id"], Value::Null);

    tenant.revoke_production_backend_key().await;
    // TTL 60 s (ADR-0001 §13) plus a small wall-clock slack for the loop.
    const KEY_CACHE_TTL: Duration = Duration::from_secs(60);
    const TTL_SLACK: Duration = Duration::from_secs(5);
    let refuse_by = Instant::now() + KEY_CACHE_TTL + TTL_SLACK;
    let refused_id = loop {
        let attempt_id = Uuid::new_v4().to_string();
        let reply = send(
            &ingest,
            Key::Backend(&tenant.backend_secret),
            event(&attempt_id, "purchase"),
        )
        .await;
        // Warm cache may still 202 until TTL; each attempt needs its own
        // event_id so a legal pre-401 write is not mistaken for a post-401 leak.
        if reply.status == 401 && reply.code() == "unauthorized" {
            break attempt_id;
        }
        assert_eq!(
            (reply.status, reply.outcome()),
            (202, "accepted"),
            "before first 401 only a warm-cache accept is legal: status={} code={} body={}",
            reply.status,
            reply.code(),
            reply.body
        );
        assert!(
            Instant::now() < refuse_by,
            "revoked backend key still accepted after cache TTL+slack: status={} code={} body={}",
            reply.status,
            reply.code(),
            reply.body
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert!(
        Instant::now() <= refuse_by,
        "first 401 arrived after TTL+slack"
    );
    assert!(
        journal_payloads(&journal, &refused_id).await.is_empty(),
        "the event that got the first 401 must be absent from journal.event"
    );
    // After the first refuse, further new event_ids must stay out of the journal.
    for _ in 0..3 {
        let later_id = Uuid::new_v4().to_string();
        let later = send(
            &ingest,
            Key::Backend(&tenant.backend_secret),
            event(&later_id, "purchase"),
        )
        .await;
        assert_eq!(later.status, 401, "{}", later.body);
        assert_eq!(later.code(), "unauthorized");
        assert!(
            journal_payloads(&journal, &later_id).await.is_empty(),
            "no write after the first post-revoke 401: {later_id}"
        );
    }
    assert_eq!(
        journal_typed(&journal, &trusted_id).await.len(),
        1,
        "pre-revocation trusted row stays alone"
    );
}

async fn only_typed(journal: &sqlx::PgPool, event_id: &str) -> JournalTyped {
    let rows = journal_typed(journal, event_id).await;
    assert_eq!(rows.len(), 1, "expected one journal row for {event_id}");
    rows.into_iter().next().expect("row")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn backend_event_is_stored_once_then_duplicate_then_conflict() {
    let tenant = Tenant::new().await;
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;
    let id = event_id("backend");

    // A retry resends the very same body; a new `occurred_at` is another event.
    let body = event(&id, "purchase");
    let accepted = send(&ingest, Key::Backend(&tenant.backend_secret), body.clone()).await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    assert_eq!(accepted.outcome(), "accepted");
    let stored = journal_payloads(&journal, &id).await;
    assert_eq!(stored.len(), 1, "one journal row for the accepted event");
    assert_eq!(stored[0]["name"], "purchase");
    // A trusted server has no visitor: no address is hashed for it.
    assert_eq!(stored[0]["visitor_id"], Value::Null);

    let repeated = send(&ingest, Key::Backend(&tenant.backend_secret), body).await;
    assert_eq!(repeated.status, 202, "{}", repeated.body);
    assert_eq!(repeated.outcome(), "duplicate");

    let conflicting = send(
        &ingest,
        Key::Backend(&tenant.backend_secret),
        event(&id, "refund"),
    )
    .await;
    assert_eq!(conflicting.status, 409, "{}", conflicting.body);
    assert_eq!(conflicting.code(), "event_conflict");
    assert_eq!(
        journal_payloads(&journal, &id).await.len(),
        1,
        "neither the repeat nor the conflict writes a second row"
    );
}

async fn visitor(ingest: &Ingest, journal: &sqlx::PgPool, tenant: &Tenant, address: &str) -> Value {
    let id = event_id("visitor");
    let reply = post(
        ingest.addr,
        Post {
            key: Key::Public(&tenant.public_id),
            forwarded_for: Some(address),
            body: event(&id, "page_view"),
        },
    )
    .await;
    assert_eq!(reply.status, 202, "{}", reply.body);
    assert_eq!(reply.outcome(), "accepted");
    let stored = journal_payloads(journal, &id).await;
    assert_eq!(stored.len(), 1);
    stored[0]["visitor_id"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn clients_behind_the_trusted_proxy_get_their_own_visitor_ids() {
    let tenant = Tenant::new().await;
    let journal = journal_admin().await;
    // The test connects from loopback, standing in for Caddy.
    let ingest = Ingest::start(Some(r#"["127.0.0.1"]"#)).await;

    let first = visitor(&ingest, &journal, &tenant, "198.51.100.7").await;
    let second = visitor(&ingest, &journal, &tenant, "198.51.100.8").await;
    let first_again = visitor(&ingest, &journal, &tenant, "198.51.100.7").await;
    assert!(
        first.is_u64(),
        "a browser event carries a visitor id: {first}"
    );
    assert_ne!(first, second, "two client addresses are two visitors");
    assert_eq!(first, first_again, "one client address stays one visitor");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn forwarded_address_of_an_untrusted_peer_is_ignored() {
    let tenant = Tenant::new().await;
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;

    let first = visitor(&ingest, &journal, &tenant, "198.51.100.7").await;
    let second = visitor(&ingest, &journal, &tenant, "198.51.100.8").await;
    assert!(first.is_u64(), "{first}");
    assert_eq!(
        first, second,
        "without a trusted proxy the header is client input and the peer address counts"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn paused_environment_answers_429_and_writes_nothing() {
    let tenant = Tenant::new().await;
    let journal = journal_admin().await;
    tenant.pause().await;
    let ingest = Ingest::start(None).await;

    for key in [
        Key::Backend(&tenant.backend_secret),
        Key::Public(&tenant.public_id),
    ] {
        let id = event_id("paused");
        let reply = send(&ingest, key, event(&id, "purchase")).await;
        assert_eq!(reply.status, 429, "{}", reply.body);
        assert_eq!(reply.code(), "quota_exceeded");
        assert_eq!(reply.retry_after.as_deref(), Some("300"));
        assert!(journal_payloads(&journal, &id).await.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn project_in_deletion_answers_410_for_both_keys() {
    let tenant = Tenant::new().await;
    let journal = journal_admin().await;
    tenant.request_deletion().await;
    let ingest = Ingest::start(None).await;

    for key in [
        Key::Backend(&tenant.backend_secret),
        Key::Public(&tenant.public_id),
    ] {
        let id = event_id("deleting");
        let reply = send(&ingest, key, event(&id, "purchase")).await;
        assert_eq!(reply.status, 410, "{}", reply.body);
        assert_eq!(reply.code(), "project_unavailable");
        assert!(journal_payloads(&journal, &id).await.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn deleted_property_key_never_reaches_the_journal() {
    let tenant = Tenant::new().await;
    let journal = journal_admin().await;
    tenant.delete_property_keys(&["plan"]).await;
    let ingest = Ingest::start(None).await;
    let id = event_id("property");
    let mut body = event(&id, "purchase");
    body["properties"] = json!({"plan": "pro", "tier": "gold"});

    let reply = send(&ingest, Key::Backend(&tenant.backend_secret), body).await;
    assert_eq!(reply.status, 202, "{}", reply.body);
    let stored = journal_payloads(&journal, &id).await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["properties"]["tier"], "gold");
    assert!(
        stored[0]["properties"].get("plan").is_none(),
        "a deleted property key is dropped before the journal"
    );
}
