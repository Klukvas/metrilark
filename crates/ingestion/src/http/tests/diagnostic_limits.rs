//! Failure budgets from real token input to HTTP headers and reason metrics.
use super::{
    super::{DiagnosticBindingMismatch, DiagnosticLookup, DiagnosticTokenStatus, EVENTS_PATH},
    limits::scripted,
    recorder::CounterLog,
    support::*,
};
use crate::{SourceClass, retry::FixedJitter};
use axum::{body::Body, extract::ConnectInfo, http::Request};
use std::{net::SocketAddr, sync::atomic::Ordering};

pub(super) const TOKEN_ID: uuid::Uuid = uuid::Uuid::from_u128(42);
pub(super) const KNOWN: DiagnosticLookup = DiagnosticLookup::Found {
    token_id: TOKEN_ID,
    status: DiagnosticTokenStatus::Ok,
};
pub(super) const ENVIRONMENT_MISMATCH: DiagnosticLookup = DiagnosticLookup::Found {
    token_id: TOKEN_ID,
    status: DiagnosticTokenStatus::BindingMismatch(DiagnosticBindingMismatch::Environment),
};

pub(super) const SOURCE_CLASS_MISMATCH: DiagnosticLookup = DiagnosticLookup::Found {
    token_id: TOKEN_ID,
    status: DiagnosticTokenStatus::BindingMismatch(DiagnosticBindingMismatch::SourceClass),
};

pub(super) fn token_request(token: &str, address: &str, body: Body) -> Request<Body> {
    let mut req = request(SourceClass::TrustedServer, body);
    req.headers_mut()
        .insert("x-metrilark-diagnostic", token.parse().unwrap());
    req.extensions_mut()
        .insert(ConnectInfo(address.parse::<SocketAddr>().unwrap()));
    req
}
#[tokio::test(start_paused = true)]
async fn format_crc_and_negative_cache_hits_share_the_prefix_failure_budget() {
    let token = crate::ids::encode_public("prod", "dt", &[7; 16]).unwrap();
    let mut crc = token.clone();
    crc.pop();
    crc.push(if token.ends_with('0') { '1' } else { '0' });
    for bad in ["any", &crc, &token] {
        let h = Harness::new(SourceClass::TrustedServer);
        h.control.set_diagnostic_lookup(DiagnosticLookup::Unknown);
        for _ in 0..2 {
            assert_eq!(
                call(&h.router, token_request(bad, "192.0.2.1:12", Body::empty()))
                    .await
                    .0,
                400
            );
        }
        let (body, polls) = scripted(vec![], true);
        let (status, headers, body) =
            call(&h.router, token_request(bad, "192.0.2.9:12", body)).await;
        assert_eq!(status, 429);
        assert_eq!(body["code"], "rate_limited");
        assert_eq!(body["scope"], "ip_prefix");
        assert_eq!(headers["retry-after"], "82");
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        assert_eq!(h.writer.calls(), 0);
        // 120s generic prefix idle expiry must not forgive this hour-rate debt.
        tokio::time::advance(std::time::Duration::from_secs(121)).await;
        h.update(super::super::Resolved {
            fetched_at: tokio::time::Instant::now(),
            ..h.resolved.clone()
        });
        // The fractional burst leaves 0.75 unused tokens: one failure can
        // refill in 121s, but resetting a 120s cache would allow two.
        assert_eq!(
            call(&h.router, token_request(bad, "192.0.2.1:12", Body::empty()))
                .await
                .0,
            400
        );
        assert_eq!(
            call(&h.router, token_request(bad, "192.0.2.1:12", Body::empty()))
                .await
                .0,
            429
        );
        assert_eq!(h.send(event()).await.0, 202);
    }
}
#[tokio::test(start_paused = true)]
async fn service_failure_budget_affects_diagnostics_only_with_transient_retry_and_metric() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    for (jitter, retry) in [
        (FixedJitter::Lowest, "4"),
        (FixedJitter::Center, "5"),
        (FixedJitter::Highest, "6"),
    ] {
        let h = Harness::with_jitter(resolved(SourceClass::TrustedServer), jitter);
        for index in 0..55 {
            let address = format!("192.0.{index}.1:12");
            assert_eq!(
                call(&h.router, token_request("invalid", &address, Body::empty()))
                    .await
                    .0,
                400
            );
        }
        let (body, polls) = scripted(vec![], true);
        let (status, headers, body) =
            call(&h.router, token_request("invalid", "203.0.113.1:12", body)).await;
        assert_eq!(status, 503);
        assert_eq!(body["code"], "temporarily_unavailable");
        assert!(body.get("scope").is_none());
        assert_eq!(headers["retry-after"], retry);
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        assert_eq!(h.send(event()).await.0, 202);
    }
    assert_eq!(
        recorder.total(
            "ingest_responses_total",
            &[("status", "503"), ("reason", "failed_lookup_limit")]
        ),
        3
    );
}

#[tokio::test(start_paused = true)]
async fn stub_and_unusable_tokens_neither_populate_negative_cache_nor_spend_failure_budget() {
    let token = crate::ids::encode_public("prod", "dt", &[3; 16]).unwrap();
    for result in [
        DiagnosticLookup::NotImplemented,
        DiagnosticLookup::Found {
            token_id: TOKEN_ID,
            status: DiagnosticTokenStatus::Expired,
        },
        DiagnosticLookup::Found {
            token_id: TOKEN_ID,
            status: DiagnosticTokenStatus::Replaced,
        },
        DiagnosticLookup::Found {
            token_id: TOKEN_ID,
            status: DiagnosticTokenStatus::Exhausted,
        },
    ] {
        let h = Harness::new(SourceClass::TrustedServer);
        h.control.set_diagnostic_lookup(result);
        for _ in 0..10 {
            assert_eq!(
                call(
                    &h.router,
                    token_request(&token, "192.0.2.1:12", Body::empty())
                )
                .await
                .0,
                400
            );
        }
        assert_eq!(h.control.diagnostic_lookups(), 10);
        for _ in 0..2 {
            assert_eq!(
                call(
                    &h.router,
                    token_request("invalid", "192.0.2.1:12", Body::empty())
                )
                .await
                .0,
                400
            );
        }
        assert_eq!(
            call(
                &h.router,
                token_request(&token, "192.0.2.1:12", Body::empty())
            )
            .await
            .0,
            429
        );
        assert_eq!(
            h.control.diagnostic_lookups(),
            10,
            "refuse before primary lookup"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn trusted_misses_are_cached_but_binding_mismatches_are_not() {
    let token = crate::ids::encode_public("prod", "dt", &[4; 16]).unwrap();
    for result in [
        DiagnosticLookup::Unknown,
        ENVIRONMENT_MISMATCH,
        SOURCE_CLASS_MISMATCH,
    ] {
        let h = Harness::new(SourceClass::TrustedServer);
        h.control.set_diagnostic_lookup(result);
        for _ in 0..2 {
            assert_eq!(
                call(
                    &h.router,
                    token_request(&token, "192.0.2.1:12", Body::empty())
                )
                .await
                .0,
                400
            );
        }
        let lookups = if result == DiagnosticLookup::Unknown {
            1
        } else {
            2
        };
        assert_eq!(h.control.diagnostic_lookups(), lookups);
        assert_eq!(
            call(
                &h.router,
                token_request(&token, "192.0.2.1:12", Body::empty())
            )
            .await
            .0,
            429
        );
        assert_eq!(h.control.diagnostic_lookups(), lookups);
        let mut other = h.resolved.clone();
        other.tenant.project_id = uuid::Uuid::from_u128(22);
        h.update(other);
        h.control.set_diagnostic_lookup(KNOWN);
        assert_eq!(
            call(
                &h.router,
                token_request(&token, "203.0.113.1:12", Body::empty())
            )
            .await
            .0,
            400
        );
        assert_eq!(
            h.control.diagnostic_lookups(),
            lookups + 1,
            "foreign miss never poisons owner"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn normalized_browser_query_tokens_hit_the_same_cache_and_prefix_gate() {
    let h = Harness::new(SourceClass::PublicBrowser);
    h.control.set_diagnostic_lookup(DiagnosticLookup::Unknown);
    let token = crate::ids::encode_public("prod", "dt", &[5; 16]).unwrap();
    for (index, token) in [token.clone(), token.to_ascii_uppercase(), token]
        .iter()
        .enumerate()
    {
        let req = Request::builder()
            .method("POST")
            .uri(format!("{EVENTS_PATH}?pid={PUBLIC}&dt={token}"))
            .header("content-type", "text/plain")
            .body(Body::empty())
            .unwrap();
        let (status, headers, body) = call(&h.router, req).await;
        assert_eq!(status, if index < 2 { 400 } else { 429 });
        if index == 2 {
            assert_eq!(body["scope"], "ip_prefix");
            assert_eq!(headers["retry-after"], "82");
        }
    }
    assert_eq!(h.control.diagnostic_lookups(), 1);
}

#[tokio::test(start_paused = true)]
async fn token_transport_must_match_the_authorized_channel_before_live_lookup() {
    let token = crate::ids::encode_public("prod", "dt", &[6; 16]).unwrap();
    for source in [SourceClass::TrustedServer, SourceClass::PublicBrowser] {
        let h = Harness::new(source);
        for index in 0..120 {
            let mut req = request(source, Body::empty());
            if source == SourceClass::TrustedServer {
                *req.uri_mut() = format!("{EVENTS_PATH}?dt={token}").parse().unwrap();
                if index % 2 == 1 {
                    req.headers_mut()
                        .insert("x-metrilark-diagnostic", token.parse().unwrap());
                }
            } else {
                req.headers_mut()
                    .insert("x-metrilark-diagnostic", token.parse().unwrap());
                if index % 2 == 1 {
                    *req.uri_mut() = format!("{EVENTS_PATH}?dt={token}").parse().unwrap();
                }
            }
            assert_eq!(call(&h.router, req).await.0, 400);
        }
        assert_eq!(h.control.diagnostic_lookups(), 0);
        // Both failure budgets remain available in the permitted channel.
        for index in 0..58 {
            let prefix = if index < 3 { 0 } else { index - 2 };
            let mut req = request(source, Body::empty());
            if source == SourceClass::TrustedServer {
                req.headers_mut()
                    .insert("x-metrilark-diagnostic", "invalid".parse().unwrap());
            } else {
                *req.uri_mut() = format!("{EVENTS_PATH}?dt=invalid").parse().unwrap();
            }
            req.extensions_mut().insert(ConnectInfo(
                format!("192.0.{prefix}.1:12")
                    .parse::<SocketAddr>()
                    .unwrap(),
            ));
            assert_eq!(
                call(&h.router, req).await.0,
                if index == 2 {
                    429
                } else if index >= 56 {
                    503
                } else {
                    400
                }
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn token_of_another_environment_is_looked_up_once_and_spends_failure_budget() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.control.set_diagnostic_lookup(ENVIRONMENT_MISMATCH);
    let token = crate::ids::encode_public("stg", "dt", &[6; 16]).unwrap();
    for expected in [400, 400, 429] {
        assert_eq!(
            call(
                &h.router,
                token_request(&token, "192.0.2.1:12", Body::empty())
            )
            .await
            .0,
            expected
        );
    }
    // Each failed attempt is one primary search returning the owned token_id
    // and binding_mismatch for 3-06; the third is refused before searching.
    assert_eq!(h.control.diagnostic_lookups(), 2);
}

#[tokio::test(start_paused = true)]
async fn prefix_and_overflow_retry_after_cover_the_actual_refill_interval() {
    for with_peer in [false, true] {
        let h = Harness::new(SourceClass::TrustedServer);
        let req = || {
            let mut req = request(SourceClass::TrustedServer, Body::empty());
            req.headers_mut()
                .insert("x-metrilark-diagnostic", "invalid".parse().unwrap());
            if with_peer {
                req.extensions_mut()
                    .insert(ConnectInfo("192.0.2.1:12".parse::<SocketAddr>().unwrap()));
            }
            req
        };
        for _ in 0..2 {
            assert_eq!(call(&h.router, req()).await.0, 400);
        }
        let (status, headers, _) = call(&h.router, req()).await;
        assert_eq!(status, 429);
        assert_eq!(headers["retry-after"], "82");
        tokio::time::advance(std::time::Duration::from_secs(81)).await;
        h.update(super::super::Resolved {
            fetched_at: tokio::time::Instant::now(),
            ..h.resolved.clone()
        });
        let (status, headers, _) = call(&h.router, req()).await;
        assert_eq!(status, 429);
        assert_eq!(
            headers["retry-after"], "1",
            "one second remains before refill"
        );
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        assert_eq!(call(&h.router, req()).await.0, 400);
        let (status, headers, _) = call(&h.router, req()).await;
        assert_eq!(status, 429);
        assert_eq!(headers["retry-after"], "180", "diagnostic ceiling");
    }
}

#[tokio::test(start_paused = true)]
async fn one_lookup_retains_owned_token_id_and_each_status() {
    use super::super::{
        diagnostic::{TokenOutcome, check},
        *,
    };
    use std::sync::Arc;
    let h = Harness::new(SourceClass::TrustedServer);
    let state = HttpState {
        writer: h.writer.clone(),
        control: h.control.clone(),
        keyring: ring(),
        validator: crate::validation::EventValidator::new().unwrap(),
        bodies: h.bodies.clone(),
        config: HttpConfig::default(),
        ua: crate::ua::UaParser::new().unwrap(),
        rates: Arc::new(crate::admission::RateLimits::default()),
    };
    let token = crate::ids::encode_public("prod", "dt", &[11; 16]).unwrap();
    for (index, status) in [
        DiagnosticTokenStatus::Ok,
        DiagnosticTokenStatus::Expired,
        DiagnosticTokenStatus::Replaced,
        DiagnosticTokenStatus::Exhausted,
        DiagnosticTokenStatus::BindingMismatch(DiagnosticBindingMismatch::Environment),
        DiagnosticTokenStatus::BindingMismatch(DiagnosticBindingMismatch::SourceClass),
    ]
    .into_iter()
    .enumerate()
    {
        let lookup = DiagnosticLookup::Found {
            token_id: TOKEN_ID,
            status,
        };
        h.control.set_diagnostic_lookup(lookup);
        let value = crate::ids::encode_public("prod", "dt", &[index as u8; 16]).unwrap();
        let before = h.control.diagnostic_lookups();
        assert_eq!(
            check(
                &state,
                Ok(Some(value)),
                &h.resolved,
                Some(format!("192.0.{index}.1").parse().unwrap())
            )
            .await
            .unwrap(),
            TokenOutcome::Lookup(lookup),
            "preserve ID and status from the single primary search"
        );
        assert_eq!(h.control.diagnostic_lookups(), before + 1);
    }
    for (index, lookup) in [DiagnosticLookup::Unknown, DiagnosticLookup::NotImplemented]
        .into_iter()
        .enumerate()
    {
        h.control.set_diagnostic_lookup(lookup);
        let value = crate::ids::encode_public("prod", "dt", &[100 + index as u8; 16]).unwrap();
        let before = h.control.diagnostic_lookups();
        assert_eq!(
            check(&state, Ok(Some(value)), &h.resolved, None)
                .await
                .unwrap(),
            TokenOutcome::Lookup(lookup)
        );
        assert_eq!(h.control.diagnostic_lookups(), before + 1);
    }
    h.control.set_diagnostic_lookup(KNOWN);
    let mut crc = token.clone();
    crc.pop();
    crc.push(if token.ends_with('0') { '1' } else { '0' });
    let before = h.control.diagnostic_lookups();
    assert_eq!(
        check(
            &state,
            Ok(Some(crc)),
            &h.resolved,
            Some("192.0.2.1".parse().unwrap())
        )
        .await
        .unwrap(),
        TokenOutcome::InvalidToken
    );
    assert_eq!(
        h.control.diagnostic_lookups(),
        before,
        "CRC rejection precedes primary confirmation"
    );
}
