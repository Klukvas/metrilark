//! Key partition lifecycle and product readback (2-01 S5; ADR-0001 §5
//! «Жизненный цикл партиций», «Readback в продукте», «Доверие inventory и
//! native readback (2-19)», «Retired kid cut»).
//!
//! * Leaves: UTC hourly `[t, t+1h)` of `journal.event` and both keytables in
//!   schema `journal_part`, standalone CREATE + statistics 0 + ATTACH, 72 h
//!   ahead, a signal below 48 h (`journal.lifecycle_create_leaf`).
//! * A round serves the event leaf of hour t and the business leaf of hour
//!   t-72h, both due at `t+1h+96h+5min`: stage, capture (drain proof,
//!   inventory, manifest), DETACH CONCURRENTLY of each leaf in its absolute
//!   11 min window, native pre-DROP check, DROP with identities re-checked
//!   under locks, post-COMMIT fence, primary and standby readbacks with two
//!   independent witnesses, `complete` — or an incident with every proof kept.
//! * Time is the primary's `clock_timestamp()`; budgets never renew.
//! * Events are closed codes (see [`LifecycleEvent`]); a privacy incident
//!   sticks admission closed through [`sql::privacy_close`], except standby
//!   lag, which records the incident and leaves admission open (4-08 rebuilds
//!   the standby).
mod actor;
mod backoff;
pub mod closure;
mod events;
mod hooks;
mod incident;
mod kid;
mod machine;
mod node_actor;
mod readback_step;
mod round;
mod runner;
mod schedule;
mod sql;
mod standby_role;
mod timings;
mod tombstones;
mod witness;

pub use actor::{
    ACTOR_PROGRAM, ActorFuture, ActorOutput, HereFuture, LocalCommandActor, Node, ReadbackActor,
    SocketActor, interpret,
};
pub use events::LifecycleEvent;
#[cfg(feature = "test-hooks")]
pub use hooks::HookFn;
pub use hooks::{HookPoint, Hooks};
pub use kid::{KidCut, Measured, RetiredKidEvidence, latest_allowed};
pub use machine::{LeafState, Missed, Recorded, Step, Stop, View};
pub use node_actor::{
    ActiveSlot, JournalActiveSlot, NodeAwareActor, PeerWorker, RemoteActor, SlotFuture, other_slot,
    slot_of, slot_pgdata, slot_service,
};
pub use round::RoundOutcome;
pub use runner::{
    Catalog, EventSink, FORWARD_PER_TICK, Leaf, Lifecycle, LifecycleError, LifecyclePools, PARENTS,
    TickReport,
};
pub use schedule::{
    BUSINESS_WINDOW_H, Deadlines, EVENT_WINDOW_H, PAIR_OFFSET_H, business_hour, dispatch_late, due,
    floor_hour, healthy_bound, healthy_bound_minutes, is_due, operation_id, privacy_deadline,
    read_threshold, tombstone_overdue,
};
pub use sql::CLIENT_TIMEOUT;
pub use standby_role::Roles;
pub use timings::LifecycleTimings;
#[cfg(feature = "test-hooks")]
pub use timings::SCALE_ENV;
pub use tombstones::TombstoneState;
