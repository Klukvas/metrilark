//! Manual throughput check of the logging path, not part of the normal run:
//! `cargo test --release -p metrilark-core --lib -- --ignored --nocapture throughput`.
//! It has no threshold: wall-clock limits would be flaky, so it measures and
//! is no regression guard. Ticket 1-14A, this machine, release build:
//! Json 16.6 -> 4.5 us/event, Pretty 15.4 -> 4.2 us/event.

use super::*;
use std::time::Instant;

const EVENTS: u32 = 100_000;
const REQUEST_ID: &str = "550e8400-e29b-41d4-a716-446655440000";
const ROUTES: [&str; 3] = ["/v1/events", "/api/me", "/api/projects/{project_id}"];

/// One typical request: a span with the route template and an event inside.
fn emit_requests() {
    for index in 0..EVENTS {
        let route = ROUTES[index as usize % ROUTES.len()];
        tracing::info_span!(
            "http_request",
            route,
            method = "POST",
            request_id = REQUEST_ID
        )
        .in_scope(|| {
            tracing::info!(
                status = 200_u64,
                duration_ms = 3_u64,
                request_id = REQUEST_ID,
                "request completed"
            );
        });
    }
}

fn nanos_per_event(format: LogFormat) -> u128 {
    let (reader, publisher) = routes::registry();
    publisher.publish(ROUTES).expect("publish");
    let subscriber =
        subscriber_with_routes(format, Some("info"), std::io::sink, reader).expect("subscriber");
    let started = Instant::now();
    tracing::subscriber::with_default(subscriber, emit_requests);
    started.elapsed().as_nanos() / u128::from(EVENTS)
}

#[test]
#[ignore = "manual measurement; run with --release --ignored"]
fn throughput_of_a_request_event_with_a_registered_route() {
    // CI runs ignored tests in a debug build; there the numbers mean nothing
    // and a million events would only slow the integration step down. The
    // test still compiles there, so an API change cannot break it unnoticed.
    if cfg!(debug_assertions) {
        return;
    }
    for format in [LogFormat::Json, LogFormat::Pretty] {
        // Warm up lazily compiled patterns before timing.
        nanos_per_event(format);
        let samples: Vec<u128> = (0..5).map(|_| nanos_per_event(format)).collect();
        let mut sorted = samples.clone();
        sorted.sort_unstable();
        eprintln!(
            "throughput {format:?}: median {} ns/event, samples {samples:?}",
            sorted[sorted.len() / 2]
        );
    }
}
