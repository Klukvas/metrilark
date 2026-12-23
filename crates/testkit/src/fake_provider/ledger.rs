//! What the fake provider remembers: checkout sessions and subscriptions,
//! and the events each change produces (the D-5 body `FakeBillingWebhook`).
//! Pure: the caller passes the clock and fresh references, so the rules are
//! table-testable without HTTP.

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

/// A provider session lives this long (the API caps a checkout at 24 h too).
pub const SESSION_TTL: TimeDelta = TimeDelta::hours(24);
/// A paid period of the fake.
pub const PERIOD: TimeDelta = TimeDelta::days(30);
const PLAN_ID_MAX: usize = 64;

/// Why a call is refused; each maps to one status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No such session or subscription: 404.
    Unknown,
    /// The object is in a state that does not allow the call: 409.
    Conflict,
    /// The request itself is invalid: 422.
    Invalid,
}

/// One provider event, before signing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub id: String,
    pub event_type: &'static str,
    pub created: DateTime<Utc>,
    pub data: Value,
}

impl Event {
    /// The raw webhook body; the signature covers exactly these bytes.
    pub fn body(&self) -> String {
        json!({
            "id": self.id,
            "type": self.event_type,
            "created": self.created.timestamp(),
            "data": self.data,
        })
        .to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionState {
    Open,
    Paid,
    Declined,
    Revoked,
}

#[derive(Debug, Clone)]
struct Session {
    checkout_id: Uuid,
    plan_id: String,
    state: SessionState,
    expires_at: DateTime<Utc>,
    /// The subscription a paid session opened.
    subscription_ref: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionState {
    Active,
    PastDue,
    Canceled,
}

/// `GET /subscriptions/{ref}`: the provider's own view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Subscription {
    pub subscription_ref: String,
    pub state: SubscriptionState,
    pub plan_id: String,
    pub current_period_end: DateTime<Utc>,
    pub cancel_at_period_end: bool,
    pub canceled_at: Option<DateTime<Utc>>,
    pub scheduled_plan_id: Option<String>,
}

/// `GET /checkouts/{ref}`: where a session ended, for an API that lost the
/// webhook. A completed one names its subscription as `checkout.completed`
/// does; a declined one is `failed`, a revoked or lapsed one `expired`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckoutView {
    pub checkout_ref: String,
    pub state: &'static str,
    pub plan_id: String,
    pub subscription_ref: Option<String>,
    pub current_period_end: Option<DateTime<Utc>>,
    pub error_code: Option<&'static str>,
}

/// A session as `POST /checkouts` returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Created {
    pub checkout_ref: String,
    pub expires_at: DateTime<Utc>,
}

/// Fresh opaque references and event ids; random, so a restarted process
/// never repeats an inbox key `(fake, id)` of an earlier run.
pub fn fresh_ref(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Any catalog id the API sells, as long as the checkout page can show it
/// unescaped: lowercase ASCII, digits, `_` and `-`.
pub fn valid_plan_id(plan_id: &str) -> bool {
    (1..=PLAN_ID_MAX).contains(&plan_id.len())
        && plan_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

#[derive(Debug, Default)]
pub struct Ledger {
    sessions: HashMap<String, Session>,
    subscriptions: HashMap<String, Subscription>,
}

impl Ledger {
    /// A new session, or the same one again for a retried `checkout_id`.
    pub fn create_checkout(
        &mut self,
        checkout_id: Uuid,
        plan_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Created, Refusal> {
        if !valid_plan_id(plan_id) {
            return Err(Refusal::Invalid);
        }
        if let Some((checkout_ref, session)) = self
            .sessions
            .iter()
            .find(|(_, session)| session.checkout_id == checkout_id)
        {
            return if session.plan_id == plan_id {
                Ok(Created {
                    checkout_ref: checkout_ref.clone(),
                    expires_at: session.expires_at,
                })
            } else {
                Err(Refusal::Conflict)
            };
        }
        let checkout_ref = fresh_ref("cs");
        let expires_at = now + SESSION_TTL;
        self.sessions.insert(
            checkout_ref.clone(),
            Session {
                checkout_id,
                plan_id: plan_id.to_owned(),
                state: SessionState::Open,
                expires_at,
                subscription_ref: None,
            },
        );
        Ok(Created {
            checkout_ref,
            expires_at,
        })
    }

    /// Plan of a session the payer may still pay or decline.
    pub fn open_session_plan(&self, checkout_ref: &str, now: DateTime<Utc>) -> Option<&str> {
        self.sessions
            .get(checkout_ref)
            .filter(|session| session.state == SessionState::Open && now < session.expires_at)
            .map(|session| session.plan_id.as_str())
    }

    /// The session's present state; `None` for an unknown reference.
    pub fn checkout(&self, checkout_ref: &str, now: DateTime<Utc>) -> Option<CheckoutView> {
        let session = self.sessions.get(checkout_ref)?;
        let subscription = session
            .subscription_ref
            .as_deref()
            .and_then(|reference| self.subscriptions.get(reference));
        let state = match session.state {
            SessionState::Open if now < session.expires_at => "open",
            SessionState::Paid => "completed",
            SessionState::Declined => "failed",
            SessionState::Open | SessionState::Revoked => "expired",
        };
        Some(CheckoutView {
            checkout_ref: checkout_ref.to_owned(),
            state,
            plan_id: session.plan_id.clone(),
            subscription_ref: session.subscription_ref.clone(),
            current_period_end: subscription.map(|s| s.current_period_end),
            error_code: (session.state == SessionState::Declined).then_some("payment_failed"),
        })
    }

    /// Closes an unpaid session; a closed one stays closed.
    pub fn revoke_checkout(&mut self, checkout_ref: &str) -> Result<(), Refusal> {
        let session = self
            .sessions
            .get_mut(checkout_ref)
            .ok_or(Refusal::Unknown)?;
        match session.state {
            SessionState::Paid => Err(Refusal::Conflict),
            SessionState::Open => {
                session.state = SessionState::Revoked;
                Ok(())
            }
            SessionState::Declined | SessionState::Revoked => Ok(()),
        }
    }

    /// «Оплатить»: a new active subscription, then `checkout.completed` and
    /// `subscription.updated`, in that order.
    pub fn pay(&mut self, checkout_ref: &str, now: DateTime<Utc>) -> Result<Vec<Event>, Refusal> {
        let plan_id = self.close_open(checkout_ref, SessionState::Paid, now)?;
        let subscription = Subscription {
            subscription_ref: fresh_ref("sub"),
            state: SubscriptionState::Active,
            plan_id: plan_id.clone(),
            current_period_end: now + PERIOD,
            cancel_at_period_end: false,
            canceled_at: None,
            scheduled_plan_id: None,
        };
        let completed = event(
            "checkout.completed",
            now,
            json!({
                "checkout_ref": checkout_ref,
                "subscription_ref": subscription.subscription_ref,
                "plan_id": plan_id,
                "current_period_end": rfc3339(subscription.current_period_end),
            }),
        );
        let updated = updated_event(&subscription, now);
        if let Some(session) = self.sessions.get_mut(checkout_ref) {
            session.subscription_ref = Some(subscription.subscription_ref.clone());
        }
        self.subscriptions
            .insert(subscription.subscription_ref.clone(), subscription);
        Ok(vec![completed, updated])
    }

    /// «Отклонить»: `checkout.failed` with `payment_failed`.
    pub fn decline(
        &mut self,
        checkout_ref: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<Event>, Refusal> {
        self.close_open(checkout_ref, SessionState::Declined, now)?;
        Ok(vec![event(
            "checkout.failed",
            now,
            json!({ "checkout_ref": checkout_ref, "error_code": "payment_failed" }),
        )])
    }

    fn close_open(
        &mut self,
        checkout_ref: &str,
        to: SessionState,
        now: DateTime<Utc>,
    ) -> Result<String, Refusal> {
        let session = self
            .sessions
            .get_mut(checkout_ref)
            .ok_or(Refusal::Unknown)?;
        if session.state != SessionState::Open || now >= session.expires_at {
            return Err(Refusal::Conflict);
        }
        session.state = to;
        Ok(session.plan_id.clone())
    }

    pub fn subscription(&self, subscription_ref: &str) -> Option<&Subscription> {
        self.subscriptions.get(subscription_ref)
    }

    /// Now: the plan changes at once. At a date: the plan is scheduled and
    /// the current one stays. Either way one `subscription.updated`.
    pub fn change_plan(
        &mut self,
        subscription_ref: &str,
        plan_id: &str,
        effective_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<Vec<Event>, Refusal> {
        if !valid_plan_id(plan_id) {
            return Err(Refusal::Invalid);
        }
        let subscription = self.live_mut(subscription_ref)?;
        match effective_at {
            None => {
                subscription.plan_id = plan_id.to_owned();
                subscription.scheduled_plan_id = None;
            }
            Some(_) => subscription.scheduled_plan_id = Some(plan_id.to_owned()),
        }
        Ok(vec![updated_event(subscription, now)])
    }

    pub fn cancel_at_period_end(
        &mut self,
        subscription_ref: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<Event>, Refusal> {
        let subscription = self.live_mut(subscription_ref)?;
        if subscription.cancel_at_period_end {
            return Ok(Vec::new());
        }
        subscription.cancel_at_period_end = true;
        Ok(vec![period_event(
            "subscription.cancel_scheduled",
            subscription,
            now,
        )])
    }

    pub fn resume(
        &mut self,
        subscription_ref: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<Event>, Refusal> {
        let subscription = self.live_mut(subscription_ref)?;
        if !subscription.cancel_at_period_end {
            return Ok(Vec::new());
        }
        subscription.cancel_at_period_end = false;
        Ok(vec![period_event(
            "subscription.resumed",
            subscription,
            now,
        )])
    }

    /// Immediate cancellation; a canceled subscription stays as it is.
    pub fn cancel_now(
        &mut self,
        subscription_ref: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<Event>, Refusal> {
        let subscription = self
            .subscriptions
            .get_mut(subscription_ref)
            .ok_or(Refusal::Unknown)?;
        if subscription.state == SubscriptionState::Canceled {
            return Ok(Vec::new());
        }
        subscription.state = SubscriptionState::Canceled;
        subscription.cancel_at_period_end = false;
        subscription.canceled_at = Some(now);
        Ok(vec![event(
            "subscription.canceled",
            now,
            json!({
                "subscription_ref": subscription_ref,
                "canceled_at": rfc3339(now),
            }),
        )])
    }

    fn live_mut(&mut self, subscription_ref: &str) -> Result<&mut Subscription, Refusal> {
        let subscription = self
            .subscriptions
            .get_mut(subscription_ref)
            .ok_or(Refusal::Unknown)?;
        if subscription.state == SubscriptionState::Canceled {
            return Err(Refusal::Conflict);
        }
        Ok(subscription)
    }
}

fn event(event_type: &'static str, created: DateTime<Utc>, data: Value) -> Event {
    Event {
        id: fresh_ref("evt"),
        event_type,
        created,
        data,
    }
}

fn updated_event(subscription: &Subscription, now: DateTime<Utc>) -> Event {
    event(
        "subscription.updated",
        now,
        json!({
            "subscription_ref": subscription.subscription_ref,
            "state": subscription.state,
            "plan_id": subscription.plan_id,
            "current_period_end": rfc3339(subscription.current_period_end),
            "cancel_at_period_end": subscription.cancel_at_period_end,
        }),
    )
}

fn period_event(
    event_type: &'static str,
    subscription: &Subscription,
    now: DateTime<Utc>,
) -> Event {
    event(
        event_type,
        now,
        json!({
            "subscription_ref": subscription.subscription_ref,
            "current_period_end": rfc3339(subscription.current_period_end),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_billing::webhook::{EventKind, WebhookEvent};

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_796_000_000 + seconds, 0).expect("test timestamp")
    }

    fn parsed(event: &Event) -> EventKind {
        WebhookEvent::parse(event.body().as_bytes())
            .expect("the API reads every fake event")
            .kind
    }

    fn paid(ledger: &mut Ledger) -> (String, String) {
        let created = ledger
            .create_checkout(Uuid::new_v4(), "paid_1m", at(0))
            .expect("checkout");
        let events = ledger.pay(&created.checkout_ref, at(1)).expect("pay");
        let EventKind::CheckoutCompleted {
            subscription_ref, ..
        } = parsed(&events[0])
        else {
            panic!("first event is checkout.completed: {events:?}");
        };
        (created.checkout_ref, subscription_ref.as_str().to_owned())
    }

    #[test]
    fn a_session_reports_where_it_ended() {
        let mut ledger = Ledger::default();
        let open = ledger
            .create_checkout(Uuid::new_v4(), "paid_1m", at(0))
            .expect("checkout")
            .checkout_ref;
        let view = ledger.checkout(&open, at(1)).expect("open");
        assert_eq!((view.state, view.subscription_ref), ("open", None));
        assert_eq!(
            ledger
                .checkout(&open, at(0) + SESSION_TTL)
                .expect("lapsed")
                .state,
            "expired"
        );
        let (paid, subscription) = paid(&mut ledger);
        let view = ledger.checkout(&paid, at(2)).expect("paid");
        assert_eq!(view.state, "completed");
        assert_eq!(
            view.subscription_ref.as_deref(),
            Some(subscription.as_str())
        );
        assert_eq!(view.current_period_end, Some(at(1) + PERIOD));
        let declined = ledger
            .create_checkout(Uuid::new_v4(), "paid_1m", at(0))
            .expect("checkout")
            .checkout_ref;
        ledger.decline(&declined, at(1)).expect("decline");
        let view = ledger.checkout(&declined, at(2)).expect("declined");
        assert_eq!(
            (view.state, view.error_code),
            ("failed", Some("payment_failed"))
        );
        let revoked = ledger
            .create_checkout(Uuid::new_v4(), "paid_1m", at(0))
            .expect("checkout")
            .checkout_ref;
        ledger.revoke_checkout(&revoked).expect("revoke");
        assert_eq!(
            ledger.checkout(&revoked, at(1)).expect("revoked").state,
            "expired"
        );
        assert!(ledger.checkout("cs_unknown", at(1)).is_none());
    }

    #[test]
    fn create_checkout_is_idempotent_by_checkout_id() {
        let mut ledger = Ledger::default();
        let id = Uuid::new_v4();
        let first = ledger.create_checkout(id, "paid_1m", at(0)).expect("new");
        assert_eq!(first.expires_at, at(0) + SESSION_TTL);
        let again = ledger.create_checkout(id, "paid_1m", at(5)).expect("retry");
        assert_eq!(again, first);
        assert_eq!(
            ledger.create_checkout(id, "paid_5m", at(5)),
            Err(Refusal::Conflict)
        );
        assert_eq!(
            ledger.create_checkout(Uuid::new_v4(), "Paid 1m", at(0)),
            Err(Refusal::Invalid)
        );
    }

    /// Catalog ids with a hyphen (the test plans `billing-priced`,
    /// `q235-paid`, … that suites seed into a shared database) are plans the
    /// API sells, so the fake must open a session for them; characters that
    /// would need escaping on the checkout page stay refused.
    #[test]
    fn plan_ids_with_a_hyphen_are_accepted_page_unsafe_ones_are_not() {
        let mut ledger = Ledger::default();
        for plan in ["billing-priced", "q235-paid", "paid_1m"] {
            assert!(
                ledger.create_checkout(Uuid::new_v4(), plan, at(0)).is_ok(),
                "{plan}"
            );
        }
        let long = "p".repeat(PLAN_ID_MAX + 1);
        for plan in ["", "Paid 1m", "<b>", "a&b", "a\"b", long.as_str()] {
            assert_eq!(
                ledger.create_checkout(Uuid::new_v4(), plan, at(0)),
                Err(Refusal::Invalid),
                "{plan}"
            );
        }
    }

    #[test]
    fn pay_produces_completed_then_active_updated() {
        let mut ledger = Ledger::default();
        let created = ledger
            .create_checkout(Uuid::new_v4(), "paid_1m", at(0))
            .expect("checkout");
        let events = ledger.pay(&created.checkout_ref, at(1)).expect("pay");
        let kinds: Vec<_> = events.iter().map(|e| e.event_type).collect();
        assert_eq!(kinds, ["checkout.completed", "subscription.updated"]);
        assert!(events.iter().all(|e| e.created == at(1)));
        let EventKind::SubscriptionUpdated { state, plan_id, .. } = parsed(&events[1]) else {
            panic!("subscription.updated expected");
        };
        assert_eq!(plan_id, "paid_1m");
        assert_eq!(state, metrilark_billing::webhook::ProviderState::Active);
        assert_ne!(events[0].id, events[1].id);
        assert_eq!(
            ledger.pay(&created.checkout_ref, at(2)),
            Err(Refusal::Conflict)
        );
        assert_eq!(
            ledger.revoke_checkout(&created.checkout_ref),
            Err(Refusal::Conflict)
        );
    }

    #[test]
    fn closed_or_expired_sessions_cannot_be_paid() {
        let mut ledger = Ledger::default();
        let declined = ledger
            .create_checkout(Uuid::new_v4(), "paid_1m", at(0))
            .expect("checkout");
        let events = ledger
            .decline(&declined.checkout_ref, at(1))
            .expect("decline");
        assert!(matches!(
            parsed(&events[0]),
            EventKind::CheckoutFailed { .. }
        ));
        assert_eq!(
            ledger.pay(&declined.checkout_ref, at(2)),
            Err(Refusal::Conflict)
        );

        let revoked = ledger
            .create_checkout(Uuid::new_v4(), "paid_1m", at(0))
            .expect("checkout");
        ledger
            .revoke_checkout(&revoked.checkout_ref)
            .expect("revoke");
        ledger
            .revoke_checkout(&revoked.checkout_ref)
            .expect("revoke again");
        assert_eq!(ledger.open_session_plan(&revoked.checkout_ref, at(1)), None);
        assert_eq!(
            ledger.pay(&revoked.checkout_ref, at(1)),
            Err(Refusal::Conflict)
        );

        let stale = ledger
            .create_checkout(Uuid::new_v4(), "paid_1m", at(0))
            .expect("checkout");
        let after = at(0) + SESSION_TTL;
        assert_eq!(
            ledger.pay(&stale.checkout_ref, after),
            Err(Refusal::Conflict)
        );
        assert_eq!(ledger.pay("cs_missing", at(1)), Err(Refusal::Unknown));
    }

    #[test]
    fn subscription_mutations_emit_one_event_per_real_change() {
        let mut ledger = Ledger::default();
        let (_, sub) = paid(&mut ledger);
        let scheduled = ledger
            .change_plan(&sub, "paid_100k", Some(at(3_600)), at(2))
            .expect("downgrade");
        assert_eq!(scheduled.len(), 1);
        let view = ledger.subscription(&sub).expect("subscription");
        assert_eq!(view.plan_id, "paid_1m");
        assert_eq!(view.scheduled_plan_id.as_deref(), Some("paid_100k"));
        ledger
            .change_plan(&sub, "paid_5m", None, at(3))
            .expect("upgrade");
        let view = ledger.subscription(&sub).expect("subscription");
        assert_eq!(
            (view.plan_id.as_str(), view.scheduled_plan_id.as_deref()),
            ("paid_5m", None)
        );

        let cancel = ledger.cancel_at_period_end(&sub, at(4)).expect("cancel");
        assert!(matches!(
            parsed(&cancel[0]),
            EventKind::SubscriptionCancelScheduled { .. }
        ));
        assert!(
            ledger
                .cancel_at_period_end(&sub, at(5))
                .expect("again")
                .is_empty()
        );
        let resumed = ledger.resume(&sub, at(6)).expect("resume");
        assert!(matches!(
            parsed(&resumed[0]),
            EventKind::SubscriptionResumed { .. }
        ));
        assert!(ledger.resume(&sub, at(7)).expect("again").is_empty());

        let canceled = ledger.cancel_now(&sub, at(8)).expect("cancel now");
        assert!(matches!(
            parsed(&canceled[0]),
            EventKind::SubscriptionCanceled { .. }
        ));
        assert!(ledger.cancel_now(&sub, at(9)).expect("again").is_empty());
        assert_eq!(ledger.resume(&sub, at(10)), Err(Refusal::Conflict));
        assert_eq!(
            ledger.change_plan(&sub, "paid_1m", None, at(10)),
            Err(Refusal::Conflict)
        );
        assert_eq!(
            ledger.cancel_now("sub_missing", at(10)),
            Err(Refusal::Unknown)
        );
    }
}
