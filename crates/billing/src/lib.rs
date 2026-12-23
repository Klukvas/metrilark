//! Billing domain of ticket 4-04 (решение 0-29, N-09): pure rules with table
//! tests and the payment provider adapter trait. No SQL here (D-3): the
//! queries live in `metrilark-storage` and call these functions, so every
//! rule exists once.
//!
//! - [`catalog`] — which plans can be bought;
//! - [`checkout`] — which situation a `createCheckout` request is in;
//! - [`state`] — how a provider event changes the stored subscription;
//! - [`plan_change`] — what a `changePlan` request is and what it asks of
//!   the provider;
//! - [`preview`] — what `previewPlanChange` shows of a change;
//! - [`reconcile`] — how a reconciliation with the provider ends and what
//!   it writes;
//! - [`dates`] — `effective_from` of a plan version, `auto_deletion_at`;
//! - [`limits`] — rate limits, checkout lifetime, webhook bounds;
//! - [`outbox`] — which queued provider calls go now and what their result
//!   does to the row;
//! - [`timers`] — what the subscription timer owes an organization:
//!   `unpaid_since`, the day-60 letter, the system auto-deletion;
//! - [`webhook`] — the provider event model;
//! - [`adapter`] — the one entry point to a provider;
//! - `fake` — the adapter of the `fake-provider` test process, only with the
//!   `fake-providers` feature (S5).

pub mod adapter;
pub mod catalog;
pub mod checkout;
pub mod dates;
#[cfg(feature = "fake-providers")]
pub mod fake;
pub mod limits;
pub mod outbox;
pub mod plan_change;
pub mod preview;
pub mod reconcile;
pub mod state;
pub mod timers;
pub mod webhook;
