//! Per-process abuse budgets. Raw network addresses and email never enter cache keys.
mod google;

use crate::{EmailForms, TokenError, keys::mac};
use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use moka::sync::Cache;
use rand::{RngCore, rngs::OsRng};
use std::{
    collections::VecDeque,
    net::IpAddr,
    num::NonZeroU32,
    sync::Mutex,
    time::{Duration, Instant},
};

const IN_FLIGHT_TTL: Duration = Duration::from_secs(30);
const HOUR: Duration = Duration::from_secs(3600);
// Equals the key rotation interval: a pair cannot outlive the key that derived it.
const KNOWN_PAIR_TTL: Duration = Duration::from_secs(86400);
const KNOWN_PAIR_CAPACITY: u64 = 50_000;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    pub retry_after: Duration,
    pub global: bool,
}
#[derive(Debug, Clone, Default)]
struct Counters {
    attempts: VecDeque<Duration>,
    in_flight: VecDeque<Reservation>,
    failures: u32,
    last_failure: Duration,
    blocked_until: Duration,
}
#[derive(Debug, Clone)]
struct Reservation {
    id: u64,
    at: Duration,
}
struct State {
    key: [u8; 32],
    rotated: Duration,
    global_blocked_until: Duration,
    entries: Cache<[u8; 32], Counters>,
    // Pairs (account, network prefix) that completed a login recently.
    known: Cache<[u8; 32], ()>,
    next_attempt_id: u64,
}
/// Who is asking: a fresh password login, or a step-up for a session already validated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    Login,
    StepUp,
}
impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RateState([redacted])")
    }
}
#[derive(Debug)]
pub struct AuthRateLimiter {
    origin: Instant,
    state: Mutex<State>,
    global: DefaultDirectRateLimiter,
    refused_grants: google::RefusedGrants,
}
#[derive(Debug)]
#[must_use = "keep the attempt alive until login completes"]
pub struct LoginAttempt<'a> {
    limiter: &'a AuthRateLimiter,
    address: [u8; 32],
    id: u64,
    closure: Option<RateLimit>,
}
impl LoginAttempt<'_> {
    /// Set when this attempt was admitted through the global closure as a known pair.
    /// A failed password must then answer like the closure itself, so that the status
    /// never tells a same-prefix sender whether the pair is known.
    pub fn closure(&self) -> Option<RateLimit> {
        self.closure
    }
}
impl Drop for LoginAttempt<'_> {
    fn drop(&mut self) {
        // Cancellation must release this reservation even during unwinding.
        let state = self
            .limiter
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(mut entry) = state.entries.get(&self.address) {
            entry.in_flight.retain(|attempt| attempt.id != self.id);
            state.entries.insert(self.address, entry);
        }
    }
}
impl AuthRateLimiter {
    pub fn new() -> Result<Self, TokenError> {
        let mut key = [0; 32];
        OsRng.try_fill_bytes(&mut key).map_err(|_| TokenError)?;
        let entries = Cache::builder()
            .max_capacity(100_000)
            .time_to_idle(HOUR)
            .build();
        Ok(Self {
            origin: Instant::now(),
            state: Mutex::new(State {
                key,
                rotated: Duration::ZERO,
                global_blocked_until: Duration::ZERO,
                entries,
                known: Cache::builder()
                    .max_capacity(KNOWN_PAIR_CAPACITY)
                    .time_to_live(KNOWN_PAIR_TTL)
                    .build(),
                next_attempt_id: 0,
            }),
            global: RateLimiter::direct(Quota::per_second(
                NonZeroU32::new(15).expect("positive rate"),
            )),
            refused_grants: google::RefusedGrants::default(),
        })
    }
    pub fn check_login(
        &self,
        ip: IpAddr,
        email: &EmailForms,
    ) -> Result<LoginAttempt<'_>, RateLimit> {
        self.login_at(ip, email, self.origin.elapsed())
    }
    /// Step-up for an already validated session: the global closure protects the
    /// password-hash queue from anonymous guessing, which this caller is not.
    pub fn check_step_up(
        &self,
        ip: IpAddr,
        email: &EmailForms,
    ) -> Result<LoginAttempt<'_>, RateLimit> {
        self.admit(ip, email, self.origin.elapsed(), Lane::StepUp)
    }
    fn login_at(
        &self,
        ip: IpAddr,
        email: &EmailForms,
        now: Duration,
    ) -> Result<LoginAttempt<'_>, RateLimit> {
        self.admit(ip, email, now, Lane::Login)
    }
    fn admit(
        &self,
        ip: IpAddr,
        email: &EmailForms,
        now: Duration,
        lane: Lane,
    ) -> Result<LoginAttempt<'_>, RateLimit> {
        let mut state = self.state.lock().expect("rate limiter lock");
        rotate(&mut state, now)?;
        let closure = global_gate(&state, ip, email, now, lane)?;
        let address = cache_key(&state.key, b"address", email.canonical().as_bytes());
        let mut entry = state.entries.get(&address).unwrap_or_default();
        if entry.blocked_until > now {
            return Err(local(entry.blocked_until - now));
        }
        if now.saturating_sub(entry.last_failure) >= HOUR {
            entry.failures = 0;
        }
        entry
            .in_flight
            .retain(|attempt| now.saturating_sub(attempt.at) < IN_FLIGHT_TTL);
        // After a backoff expires, admit one probe to preserve exponential delays.
        let available = 3u32.saturating_sub(entry.failures).max(1) as usize;
        if entry.in_flight.len() >= available {
            return Err(local(entry.in_flight[0].at + IN_FLIGHT_TTL - now));
        }
        // IDs outlive cache entries and key rotations, so stale guards cannot release new work.
        let id = state.next_attempt_id.checked_add(1).ok_or(RateLimit {
            retry_after: Duration::from_secs(1),
            global: true,
        })?;
        let key = cache_key(&state.key, b"login", &prefix(ip));
        take_window(&state.entries, key, now, 10, 50)?;
        state.next_attempt_id = id;
        entry.in_flight.push_back(Reservation { id, at: now });
        state.entries.insert(address, entry);
        Ok(LoginAttempt {
            limiter: self,
            address,
            id,
            closure,
        })
    }
    pub fn check_mail(&self, ip: IpAddr) -> Result<(), RateLimit> {
        self.mail_at(ip, self.origin.elapsed())
    }
    fn mail_at(&self, ip: IpAddr, now: Duration) -> Result<(), RateLimit> {
        let mut state = self.state.lock().expect("rate limiter lock");
        rotate(&mut state, now)?;
        let key = cache_key(&state.key, b"mail", &prefix(ip));
        take_window(&state.entries, key, now, usize::MAX, 5)
    }
    pub fn record_failure(&self, email: &EmailForms) -> Result<(), RateLimit> {
        // The caller records real verification failures; delayed requests never call this.
        let global = self.global.check().is_err();
        self.failure_at(email, self.origin.elapsed())?;
        if global {
            let mut state = self.state.lock().expect("rate limiter lock");
            state.global_blocked_until = self.origin.elapsed() + Duration::from_secs(1);
            Err(RateLimit {
                retry_after: Duration::from_secs(1),
                global: true,
            })
        } else {
            Ok(())
        }
    }
    fn failure_at(&self, email: &EmailForms, now: Duration) -> Result<(), RateLimit> {
        let mut state = self.state.lock().expect("rate limiter lock");
        rotate(&mut state, now)?;
        let key = cache_key(&state.key, b"address", email.canonical().as_bytes());
        let mut entry = state.entries.get(&key).unwrap_or_default();
        if entry.blocked_until > now {
            let retry = entry.blocked_until - now;
            state.entries.insert(key, entry);
            return Err(local(retry));
        }
        if now.saturating_sub(entry.last_failure) >= HOUR {
            entry.failures = 0;
        }
        entry.failures = entry.failures.saturating_add(1);
        entry.last_failure = now;
        if entry.failures >= 3 {
            let minutes = match entry.failures {
                3 => 1,
                4 => 2,
                5 => 4,
                6 => 8,
                _ => 15,
            };
            entry.blocked_until = now + Duration::from_secs(minutes * 60);
        }
        state.entries.insert(key, entry);
        Ok(())
    }
    pub fn record_success(&self, ip: IpAddr, email: &EmailForms) {
        let state = self.state.lock().expect("rate limiter lock");
        state.known.insert(known_key(&state.key, ip, email), ());
        let key = cache_key(&state.key, b"address", email.canonical().as_bytes());
        let mut entry = state.entries.get(&key).unwrap_or_default();
        // A successful request clears failures, but cannot release other in-flight work.
        entry.failures = 0;
        entry.last_failure = Duration::ZERO;
        entry.blocked_until = Duration::ZERO;
        state.entries.insert(key, entry);
    }
    #[cfg(feature = "test-hooks")]
    pub fn check_login_at(
        &self,
        ip: IpAddr,
        email: &EmailForms,
        elapsed: Duration,
    ) -> Result<LoginAttempt<'_>, RateLimit> {
        self.login_at(ip, email, elapsed)
    }
    #[cfg(feature = "test-hooks")]
    pub fn record_failure_at(
        &self,
        email: &EmailForms,
        elapsed: Duration,
    ) -> Result<(), RateLimit> {
        self.failure_at(email, elapsed)
    }
}
fn rotate(state: &mut State, now: Duration) -> Result<(), RateLimit> {
    if now.saturating_sub(state.rotated) >= Duration::from_secs(86400) {
        let mut key = [0; 32];
        OsRng.try_fill_bytes(&mut key).map_err(|_| RateLimit {
            retry_after: Duration::from_secs(1),
            global: true,
        })?;
        state.key = key;
        state.rotated = now;
        state.entries.invalidate_all();
        state.known.invalidate_all();
    }
    Ok(())
}
/// Applies the global closure. The known-pair lookup runs only while the closure is set,
/// and a known pair skips this check alone: backoff, in-flight and prefix windows still apply.
/// `Ok(Some(_))` carries the closure a known pair was admitted through.
fn global_gate(
    state: &State,
    ip: IpAddr,
    email: &EmailForms,
    now: Duration,
    lane: Lane,
) -> Result<Option<RateLimit>, RateLimit> {
    if state.global_blocked_until <= now || lane == Lane::StepUp {
        return Ok(None);
    }
    let closure = RateLimit {
        retry_after: state.global_blocked_until - now,
        global: true,
    };
    if state.known.contains_key(&known_key(&state.key, ip, email)) {
        return Ok(Some(closure));
    }
    Err(closure)
}
fn known_key(key: &[u8; 32], ip: IpAddr, email: &EmailForms) -> [u8; 32] {
    let mut value = email.canonical().as_bytes().to_vec();
    value.push(0);
    value.extend_from_slice(&prefix(ip));
    cache_key(key, b"known", &value)
}
fn local(retry_after: Duration) -> RateLimit {
    RateLimit {
        retry_after,
        global: false,
    }
}
fn take_window(
    cache: &Cache<[u8; 32], Counters>,
    key: [u8; 32],
    now: Duration,
    ten_min: usize,
    hour: usize,
) -> Result<(), RateLimit> {
    let mut entry = cache.get(&key).unwrap_or_default();
    entry.attempts.retain(|at| now.saturating_sub(*at) < HOUR);
    let short: Vec<_> = entry
        .attempts
        .iter()
        .filter(|at| now.saturating_sub(**at) < Duration::from_secs(600))
        .copied()
        .collect();
    let retry_hour = (entry.attempts.len() >= hour)
        .then(|| entry.attempts[entry.attempts.len() - hour] + HOUR - now);
    let retry_short = (short.len() >= ten_min)
        .then(|| short[short.len() - ten_min] + Duration::from_secs(600) - now);
    if let Some(retry) = retry_hour.into_iter().chain(retry_short).max() {
        return Err(local(retry));
    }
    entry.attempts.push_back(now);
    cache.insert(key, entry);
    Ok(())
}
fn cache_key(key: &[u8; 32], purpose: &[u8], value: &[u8]) -> [u8; 32] {
    let mut message = purpose.to_vec();
    message.push(0);
    message.extend_from_slice(value);
    mac(key, &message)
}
fn prefix(ip: IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(ip) => {
            let mut p = vec![4];
            p.extend_from_slice(&ip.octets()[..3]);
            p
        }
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return prefix(IpAddr::V4(v4));
            }
            let mut p = vec![6];
            p.extend_from_slice(&ip.octets()[..6]);
            p
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn email() -> EmailForms {
        EmailForms::parse("person@example.com").expect("email")
    }
    #[test]
    fn reservation_is_released_on_service_unavailable_503() {
        let limits = AuthRateLimiter::new().expect("rng");
        let ip = "192.0.2.1".parse().expect("ip");
        for _ in 0..3 {
            let attempt = limits.check_login(ip, &email()).expect("reserve");
            drop(attempt);
        }
        let _attempt = limits.check_login(ip, &email()).expect("503 freed reserve");
    }

    #[test]
    fn reservation_is_released_on_request_cancellation() {
        use std::{future::Future, task::Context};

        let limits = AuthRateLimiter::new().expect("rng");
        let ip = "192.0.2.1".parse().expect("ip");
        let email = email();
        for _ in 0..2 {
            limits.record_failure(&email).expect("failure");
        }
        let mut request = Box::pin(async {
            let _attempt = limits.check_login(ip, &email).expect("reserve");
            std::future::pending::<()>().await;
        });
        fn assert_send(_: &impl Send) {}
        assert_send(&request);
        let mut context = Context::from_waker(std::task::Waker::noop());
        assert!(request.as_mut().poll(&mut context).is_pending());
        assert!(limits.check_login(ip, &email).is_err());
        drop(request);
        let _attempt = limits
            .check_login(ip, &email)
            .expect("cancel freed reserve");
    }

    #[test]
    fn in_flight_attempts_reserve_the_remaining_failure_budget() {
        for failures in [0, 2] {
            let limits = AuthRateLimiter::new().expect("rng");
            let ip = "192.0.2.1".parse().expect("ip");
            for _ in 0..failures {
                limits
                    .failure_at(&email(), Duration::ZERO)
                    .expect("failure");
            }
            let admitted: Vec<_> = (0..20)
                .filter_map(|_| limits.login_at(ip, &email(), Duration::ZERO).ok())
                .collect();
            assert_eq!(admitted.len(), 3 - failures);
            assert!(
                limits
                    .login_at(ip, &email(), IN_FLIGHT_TTL - Duration::from_nanos(1))
                    .is_err()
            );
            assert!(limits.login_at(ip, &email(), IN_FLIGHT_TTL).is_ok());
        }
    }

    #[test]
    fn recording_results_does_not_release_reservations() {
        let limits = AuthRateLimiter::new().expect("rng");
        let ip = "192.0.2.1".parse().expect("ip");
        let mut attempts: Vec<_> = (0..3)
            .map(|_| limits.check_login(ip, &email()).expect("reserve"))
            .collect();
        limits.record_success(ip, &email());
        assert!(limits.check_login(ip, &email()).is_err());
        limits.record_failure(&email()).expect("record");
        assert!(limits.check_login(ip, &email()).is_err());
        attempts.clear();
        let _attempt = limits.check_login(ip, &email()).expect("guards released");
    }

    #[test]
    fn dropping_an_attempt_releases_only_its_own_reservation() {
        let limits = AuthRateLimiter::new().expect("rng");
        let ip = "192.0.2.1".parse().expect("ip");
        let first = limits
            .login_at(ip, &email(), Duration::ZERO)
            .expect("first");
        let later = Duration::from_secs(1);
        let second = limits.login_at(ip, &email(), later).expect("second");
        let _third = limits.login_at(ip, &email(), later).expect("third");
        drop(second);
        let _replacement = limits.login_at(ip, &email(), later).expect("second freed");
        // Only the first attempt has expired; its late Drop must not remove a newer one.
        let _next = limits
            .login_at(ip, &email(), IN_FLIGHT_TTL)
            .expect("first expired");
        drop(first);
        assert!(limits.login_at(ip, &email(), IN_FLIGHT_TTL).is_err());
    }

    #[test]
    fn prefix_windows_and_mail_are_separate() {
        let limits = AuthRateLimiter::new().expect("rng");
        let ip = "192.0.2.3".parse().expect("ip");
        let near = "192.0.2.250".parse().expect("ip");
        for _ in 0..10 {
            let _attempt = limits
                .login_at(ip, &email(), Duration::ZERO)
                .expect("attempt");
            limits.record_success(ip, &email());
        }
        assert_eq!(
            limits
                .login_at(near, &email(), Duration::ZERO)
                .expect_err("prefix limit")
                .retry_after,
            Duration::from_secs(600)
        );
        assert!(
            limits
                .login_at(ip, &email(), Duration::from_secs(600))
                .is_ok()
        );
        for _ in 0..5 {
            assert!(limits.mail_at(ip, Duration::ZERO).is_ok());
        }
        assert!(limits.mail_at(near, Duration::ZERO).is_err());
    }
    #[test]
    fn delay_does_not_extend_when_requests_are_rejected() {
        let limits = AuthRateLimiter::new().expect("rng");
        let email = email();
        let ip = "192.0.2.1".parse().expect("ip");
        for _ in 0..3 {
            limits.failure_at(&email, Duration::ZERO).expect("failure");
        }
        assert_eq!(
            limits
                .login_at(ip, &email, Duration::from_secs(59))
                .expect_err("delay")
                .retry_after,
            Duration::from_secs(1)
        );
        assert!(limits.failure_at(&email, Duration::from_secs(59)).is_err());
        assert!(limits.login_at(ip, &email, Duration::from_secs(60)).is_ok());
        limits
            .failure_at(&email, Duration::from_secs(60))
            .expect("fourth");
        assert_eq!(
            limits
                .login_at(ip, &email, Duration::from_secs(60))
                .expect_err("delay")
                .retry_after,
            Duration::from_secs(120)
        );
        limits.record_success(ip, &email);
        assert!(limits.login_at(ip, &email, Duration::from_secs(61)).is_ok());
    }
    #[test]
    fn hour_window_and_exponential_backoff_boundaries() {
        let limits = AuthRateLimiter::new().expect("rng");
        let ip = "192.0.2.1".parse().expect("ip");
        for minute in [0, 10, 20, 30, 40] {
            for _ in 0..10 {
                let _attempt = limits
                    .login_at(ip, &email(), Duration::from_secs(minute * 60))
                    .expect("attempt");
                limits.record_success(ip, &email());
            }
        }
        assert_eq!(
            limits
                .login_at(ip, &email(), Duration::from_secs(3000))
                .expect_err("hour limit")
                .retry_after,
            Duration::from_secs(600)
        );
        assert!(
            limits
                .login_at(ip, &email(), Duration::from_secs(3600))
                .is_ok()
        );
        let limits = AuthRateLimiter::new().expect("rng");
        for _ in 0..2 {
            limits
                .failure_at(&email(), Duration::ZERO)
                .expect("first failures");
        }
        let mut at = Duration::ZERO;
        for delay in [60, 120, 240, 480, 900, 900] {
            limits.failure_at(&email(), at).expect("next failure");
            assert_eq!(
                limits
                    .login_at(ip, &email(), at)
                    .expect_err("delay")
                    .retry_after,
                Duration::from_secs(delay)
            );
            at += Duration::from_secs(delay);
        }
        assert!(limits.login_at(ip, &email(), at).is_ok());
    }
    #[test]
    fn global_failure_bucket_blocks_next_verification() {
        let limits = AuthRateLimiter::new().expect("rng");
        for index in 0..15 {
            let email = EmailForms::parse(&format!("person{index}@example.com")).expect("email");
            limits.record_failure(&email).expect("failure budget");
        }
        assert!(
            limits
                .record_failure(&email())
                .expect_err("global limit")
                .global
        );
        assert!(
            limits
                .check_login("192.0.2.1".parse().expect("ip"), &email())
                .expect_err("global precheck")
                .global
        );
    }
    fn close_globally(limits: &AuthRateLimiter, until: Duration) {
        limits
            .state
            .lock()
            .expect("rate limiter lock")
            .global_blocked_until = until;
    }
    fn ip() -> IpAddr {
        "192.0.2.1".parse().expect("ip")
    }
    #[test]
    fn global_closure_admits_pair_with_recent_success() {
        let limits = AuthRateLimiter::new().expect("rng");
        limits.record_success(ip(), &email());
        close_globally(&limits, Duration::from_secs(10));
        // Same /24, different host: the pair is keyed by prefix, not by address.
        let near = "192.0.2.77".parse().expect("ip");
        assert!(
            limits
                .login_at(near, &email(), Duration::from_secs(1))
                .is_ok()
        );
        assert!(
            limits
                .login_at(ip(), &email(), Duration::from_secs(9))
                .is_ok()
        );
    }
    #[test]
    fn global_closure_refuses_same_email_other_prefix_and_other_email_same_prefix() {
        let limits = AuthRateLimiter::new().expect("rng");
        limits.record_success(ip(), &email());
        close_globally(&limits, Duration::from_secs(10));
        let now = Duration::from_secs(1);
        let other_prefix = "198.51.100.1".parse().expect("ip");
        let other_email = EmailForms::parse("other@example.com").expect("email");
        assert!(
            limits
                .login_at(other_prefix, &email(), now)
                .expect_err("prefix")
                .global
        );
        assert!(
            limits
                .login_at(ip(), &other_email, now)
                .expect_err("email")
                .global
        );
    }
    #[test]
    fn known_pair_still_obeys_address_backoff() {
        let limits = AuthRateLimiter::new().expect("rng");
        limits.record_success(ip(), &email());
        for _ in 0..3 {
            limits
                .failure_at(&email(), Duration::ZERO)
                .expect("failure");
        }
        close_globally(&limits, Duration::from_secs(10));
        let refused = limits
            .login_at(ip(), &email(), Duration::from_secs(1))
            .expect_err("backoff");
        assert!(!refused.global);
        assert_eq!(refused.retry_after, Duration::from_secs(59));
    }
    #[test]
    fn known_pair_forgotten_after_rotation() {
        let limits = AuthRateLimiter::new().expect("rng");
        limits.record_success(ip(), &email());
        let day = Duration::from_secs(86400);
        close_globally(&limits, day + Duration::from_secs(10));
        let refused = limits
            .login_at(ip(), &email(), day + Duration::from_secs(1))
            .expect_err("forgotten");
        assert!(refused.global);
    }
    #[test]
    fn step_up_lane_ignores_global_closure() {
        let limits = AuthRateLimiter::new().expect("rng");
        close_globally(&limits, Duration::from_secs(10));
        let now = Duration::from_secs(1);
        assert!(limits.login_at(ip(), &email(), now).is_err());
        assert!(limits.admit(ip(), &email(), now, Lane::StepUp).is_ok());
        // The per-address backoff still applies to the step-up lane.
        for _ in 0..3 {
            limits.failure_at(&email(), now).expect("failure");
        }
        let refused = limits
            .admit(ip(), &email(), now, Lane::StepUp)
            .expect_err("backoff");
        assert!(!refused.global);
    }
    #[test]
    fn prefix_window_binds_known_pair_and_step_up_during_closure() {
        let now = Duration::from_secs(1);
        for lane in [Lane::Login, Lane::StepUp] {
            let limits = AuthRateLimiter::new().expect("rng");
            limits.record_success(ip(), &email());
            close_globally(&limits, Duration::from_secs(10));
            for _ in 0..10 {
                drop(
                    limits
                        .admit(ip(), &email(), now, lane)
                        .expect("within window"),
                );
            }
            let refused = limits
                .admit(ip(), &email(), now, lane)
                .expect_err("prefix window");
            assert!(!refused.global);
            assert_eq!(refused.retry_after, Duration::from_secs(600));
        }
    }
    #[test]
    fn known_pair_failure_during_closure_rearms_it() {
        // The governor runs on the real clock and cannot take the fake one, so a stalled
        // machine may refill a token mid-test; such an attempt is repeated with a fresh pair.
        for attempt in 0..5 {
            let limits = AuthRateLimiter::new().expect("rng");
            let known = EmailForms::parse(&format!("known{attempt}@example.com")).expect("email");
            limits.record_success(ip(), &known);
            let tripped = (0..100).any(|index| {
                let other =
                    EmailForms::parse(&format!("person{index}@example.com")).expect("email");
                limits.record_failure(&other).is_err()
            });
            assert!(tripped, "the budget runs out");
            let now = limits.origin.elapsed();
            let Ok(admitted) = limits.admit(ip(), &known, now, Lane::Login) else {
                continue;
            };
            if admitted.closure().is_none() {
                continue;
            }
            // Pull the closure's end back so that a re-arm is visible.
            close_globally(&limits, now + Duration::from_millis(10));
            if !limits
                .record_failure(&known)
                .is_err_and(|error| error.global)
            {
                continue;
            }
            let end = limits.state.lock().expect("lock").global_blocked_until;
            assert!(end >= now + Duration::from_secs(1));
            return;
        }
        panic!("the machine stalled in every attempt");
    }
    #[test]
    fn attempt_admitted_through_closure_is_marked_for_the_caller() {
        let limits = AuthRateLimiter::new().expect("rng");
        let now = Duration::from_secs(1);
        assert!(
            limits
                .login_at(ip(), &email(), now)
                .expect("open")
                .closure()
                .is_none()
        );
        limits.record_success(ip(), &email());
        close_globally(&limits, Duration::from_secs(10));
        let closure = limits
            .login_at(ip(), &email(), now)
            .expect("known pair")
            .closure()
            .expect("marked");
        assert!(closure.global);
        assert_eq!(closure.retry_after, Duration::from_secs(9));
        let step_up = limits
            .admit(ip(), &email(), now, Lane::StepUp)
            .expect("step-up");
        assert!(step_up.closure().is_none());
    }
    #[test]
    fn known_pair_key_uses_the_network_prefix() {
        let key = [7; 32];
        let pair = |ip: &str| known_key(&key, ip.parse().expect("ip"), &email());
        assert_eq!(pair("2001:db8:1234:abcd::1"), pair("2001:db8:1234:ffff::9"));
        assert_ne!(pair("2001:db8:1234:abcd::1"), pair("2001:db8:1235:abcd::1"));
        assert_eq!(pair("::ffff:192.0.2.9"), pair("192.0.2.77"));
        assert_ne!(pair("192.0.2.77"), pair("192.0.3.77"));
    }
    #[test]
    fn rotation_forgets_counters_and_never_stores_plain_keys() {
        let limits = AuthRateLimiter::new().expect("rng");
        for _ in 0..3 {
            limits
                .failure_at(&email(), Duration::ZERO)
                .expect("failure");
        }
        assert!(
            limits
                .login_at(
                    "::1".parse().expect("ip"),
                    &email(),
                    Duration::from_secs(86400)
                )
                .is_ok()
        );
        assert_eq!(
            prefix("2001:db8:1234:abcd::1".parse().expect("ip")),
            prefix("2001:db8:1234:ffff::1".parse().expect("ip"))
        );
    }
}
