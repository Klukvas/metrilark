//! Provider events (`receiveBillingWebhook`). The envelope is the D-5 form
//! `{id, type, created, data}` of `FakeBillingWebhook`: a real adapter maps
//! its own body onto the same [`WebhookEvent`]. Events carry only provider
//! references, plan ids, states and dates — no personal data, no prices.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use thiserror::Error;

const REF_MAX: usize = 128;
const PLAN_ID_MAX: usize = 64;
const TYPE_PART_MAX: usize = 32;

/// An opaque provider reference (`FakeProviderRef`): `[A-Za-z0-9_-]{1,128}`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct ProviderRef(String);

/// A provider event id, the inbox key with the provider name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct EventId(String);

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
#[error("provider reference must be 1..=128 of [A-Za-z0-9_-]")]
pub struct InvalidRef;

fn checked_ref(value: String) -> Result<String, InvalidRef> {
    let valid = (1..=REF_MAX).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid { Ok(value) } else { Err(InvalidRef) }
}

impl TryFrom<String> for ProviderRef {
    type Error = InvalidRef;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        checked_ref(value).map(Self)
    }
}

impl TryFrom<String> for EventId {
    type Error = InvalidRef;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        checked_ref(value).map(Self)
    }
}

impl ProviderRef {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl EventId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Subscription state at the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderState {
    Active,
    PastDue,
    Canceled,
}

/// `Checkout.error_code`: the closed list of a failed checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutError {
    PaymentFailed,
    ProviderError,
}

impl CheckoutError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PaymentFailed => "payment_failed",
            Self::ProviderError => "provider_error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    CheckoutCompleted {
        checkout_ref: ProviderRef,
        subscription_ref: ProviderRef,
        plan_id: String,
        current_period_end: DateTime<Utc>,
    },
    CheckoutFailed {
        checkout_ref: ProviderRef,
        error_code: CheckoutError,
    },
    CheckoutExpired {
        checkout_ref: ProviderRef,
    },
    SubscriptionUpdated {
        subscription_ref: ProviderRef,
        state: ProviderState,
        plan_id: String,
        current_period_end: DateTime<Utc>,
        cancel_at_period_end: bool,
    },
    SubscriptionResumed {
        subscription_ref: ProviderRef,
        current_period_end: DateTime<Utc>,
    },
    SubscriptionCancelScheduled {
        subscription_ref: ProviderRef,
        current_period_end: DateTime<Utc>,
    },
    SubscriptionCanceled {
        subscription_ref: ProviderRef,
        canceled_at: DateTime<Utc>,
    },
    /// A well-formed type outside the list: 200 and an inbox row, no action
    /// (находка 4-12 Q-28). Its fields are not read.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookEvent {
    pub id: EventId,
    /// Moment of the event at the provider; staleness is judged by it, not
    /// by delivery time.
    pub created: DateTime<Utc>,
    pub kind: EventKind,
}

/// A signed body that is not a valid event. The reason is a static code;
/// the body never appears in it.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
#[error("malformed provider event: {0}")]
pub struct MalformedEvent(pub &'static str);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    id: EventId,
    #[serde(rename = "type")]
    event_type: String,
    created: i64,
    data: serde_json::Value,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Data {
    checkout_ref: Option<ProviderRef>,
    subscription_ref: Option<ProviderRef>,
    plan_id: Option<String>,
    state: Option<ProviderState>,
    current_period_end: Option<DateTime<Utc>>,
    cancel_at_period_end: Option<bool>,
    canceled_at: Option<DateTime<Utc>>,
    error_code: Option<CheckoutError>,
}

impl WebhookEvent {
    /// Parses a body whose signature the adapter has already checked.
    pub fn parse(body: &[u8]) -> Result<Self, MalformedEvent> {
        let envelope: Envelope =
            serde_json::from_slice(body).map_err(|_| MalformedEvent("envelope"))?;
        if !valid_type(&envelope.event_type) {
            return Err(MalformedEvent("type"));
        }
        let created = (envelope.created >= 0)
            .then(|| DateTime::from_timestamp(envelope.created, 0))
            .flatten()
            .ok_or(MalformedEvent("created"))?;
        let kind = decode(&envelope.event_type, envelope.data)?;
        Ok(Self {
            id: envelope.id,
            created,
            kind,
        })
    }
}

fn valid_type(raw: &str) -> bool {
    let part = |p: &str| {
        (1..=TYPE_PART_MAX).contains(&p.len())
            && p.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    };
    raw.split_once('.')
        .is_some_and(|(group, name)| part(group) && part(name))
}

fn decode(event_type: &str, data: serde_json::Value) -> Result<EventKind, MalformedEvent> {
    let known = [
        "checkout.completed",
        "checkout.failed",
        "checkout.expired",
        "subscription.updated",
        "subscription.resumed",
        "subscription.cancel_scheduled",
        "subscription.canceled",
    ];
    if !known.contains(&event_type) {
        return Ok(EventKind::Unknown);
    }
    let data: Data = serde_json::from_value(data).map_err(|_| MalformedEvent("data"))?;
    if data
        .plan_id
        .as_ref()
        .is_some_and(|id| id.is_empty() || id.len() > PLAN_ID_MAX)
    {
        return Err(MalformedEvent("data.plan_id"));
    }
    let need = |field: &'static str| MalformedEvent(field);
    Ok(match event_type {
        "checkout.completed" => EventKind::CheckoutCompleted {
            checkout_ref: data.checkout_ref.ok_or(need("data.checkout_ref"))?,
            subscription_ref: data.subscription_ref.ok_or(need("data.subscription_ref"))?,
            plan_id: data.plan_id.ok_or(need("data.plan_id"))?,
            current_period_end: data
                .current_period_end
                .ok_or(need("data.current_period_end"))?,
        },
        "checkout.failed" => EventKind::CheckoutFailed {
            checkout_ref: data.checkout_ref.ok_or(need("data.checkout_ref"))?,
            error_code: data.error_code.ok_or(need("data.error_code"))?,
        },
        "checkout.expired" => EventKind::CheckoutExpired {
            checkout_ref: data.checkout_ref.ok_or(need("data.checkout_ref"))?,
        },
        "subscription.updated" => EventKind::SubscriptionUpdated {
            subscription_ref: data.subscription_ref.ok_or(need("data.subscription_ref"))?,
            state: data.state.ok_or(need("data.state"))?,
            plan_id: data.plan_id.ok_or(need("data.plan_id"))?,
            current_period_end: data
                .current_period_end
                .ok_or(need("data.current_period_end"))?,
            cancel_at_period_end: data
                .cancel_at_period_end
                .ok_or(need("data.cancel_at_period_end"))?,
        },
        "subscription.resumed" => EventKind::SubscriptionResumed {
            subscription_ref: data.subscription_ref.ok_or(need("data.subscription_ref"))?,
            current_period_end: data
                .current_period_end
                .ok_or(need("data.current_period_end"))?,
        },
        "subscription.cancel_scheduled" => EventKind::SubscriptionCancelScheduled {
            subscription_ref: data.subscription_ref.ok_or(need("data.subscription_ref"))?,
            current_period_end: data
                .current_period_end
                .ok_or(need("data.current_period_end"))?,
        },
        _ => EventKind::SubscriptionCanceled {
            subscription_ref: data.subscription_ref.ok_or(need("data.subscription_ref"))?,
            canceled_at: data.canceled_at.ok_or(need("data.canceled_at"))?,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<WebhookEvent, MalformedEvent> {
        WebhookEvent::parse(json.as_bytes())
    }

    #[test]
    fn checkout_completed_is_read_whole() {
        let event = parse(
            r#"{"id":"evt_1","type":"checkout.completed","created":1796000000,
               "data":{"checkout_ref":"cs_1","subscription_ref":"sub_1","plan_id":"paid_1m",
                       "current_period_end":"2027-01-10T00:00:00Z"}}"#,
        )
        .expect("valid event");
        assert_eq!(event.id.as_str(), "evt_1");
        assert_eq!(event.created.timestamp(), 1_796_000_000);
        let EventKind::CheckoutCompleted {
            subscription_ref,
            plan_id,
            ..
        } = event.kind
        else {
            panic!("wrong kind: {:?}", event.kind);
        };
        assert_eq!(subscription_ref.as_str(), "sub_1");
        assert_eq!(plan_id, "paid_1m");
    }

    #[test]
    fn unknown_type_is_kept_without_reading_its_fields() {
        let event =
            parse(r#"{"id":"evt_2","type":"invoice.paid","created":1,"data":{"amount":5}}"#)
                .expect("unknown type is valid");
        assert_eq!(event.kind, EventKind::Unknown);
    }

    #[test]
    fn malformed_bodies_name_a_static_reason() {
        let rows = [
            ("not json", "envelope"),
            (
                r#"{"id":"e","type":"x.y","created":1,"data":{},"extra":1}"#,
                "envelope",
            ),
            (
                r#"{"id":"bad id","type":"x.y","created":1,"data":{}}"#,
                "envelope",
            ),
            (
                r#"{"id":"e","type":"Checkout.Completed","created":1,"data":{}}"#,
                "type",
            ),
            (
                r#"{"id":"e","type":"x.y","created":-1,"data":{}}"#,
                "created",
            ),
            (
                r#"{"id":"e","type":"checkout.expired","created":1,"data":{}}"#,
                "data.checkout_ref",
            ),
            (
                r#"{"id":"e","type":"checkout.failed","created":1,"data":{"checkout_ref":"c","error_code":"card_declined"}}"#,
                "data",
            ),
            (
                r#"{"id":"e","type":"subscription.canceled","created":1,"data":{"subscription_ref":"s","email":"x"}}"#,
                "data",
            ),
        ];
        for (body, reason) in rows {
            assert_eq!(parse(body), Err(MalformedEvent(reason)), "{body}");
        }
    }

    #[test]
    fn provider_refs_follow_the_contract_pattern() {
        assert!(ProviderRef::try_from("a".repeat(128)).is_ok());
        assert!(ProviderRef::try_from("a".repeat(129)).is_err());
        assert!(ProviderRef::try_from(String::new()).is_err());
        assert!(ProviderRef::try_from("sub/1".to_owned()).is_err());
    }
}
