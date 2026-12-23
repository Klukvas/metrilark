//! The retained receipt writers exist only in a `test-hooks` build, which
//! every drill runner uses. A build without the feature still compiles
//! these tests; a retained case there fails on this refusal.
use metrilark_ingestion::budget_sampler::seed::{Operation, sink_actor::SeedStore};
use metrilark_ops::fencing::node::SshNodes;
use metrilark_ops::restore::cp_failover::{Failover, FailoverError};
use metrilark_ops::restore::services::RetainedActor;
use sqlx::PgPool;

/// Defined in every build so a test expecting a refusal can tell the real
/// one apart from this placeholder.
pub(crate) const ABSENT: FailoverError = FailoverError("test_hooks_absent");

#[cfg(feature = "test-hooks")]
pub(crate) async fn source(
    cp: &Failover,
    store: &SeedStore,
    op: &Operation,
    journal: &PgPool,
) -> Result<(), FailoverError> {
    Box::pin(cp.pin_retained_source(store, op, journal)).await
}

#[cfg(feature = "test-hooks")]
pub(crate) async fn actor(
    cp: &Failover,
    actor: RetainedActor,
    op: &Operation,
    journal: &PgPool,
) -> Result<(), FailoverError> {
    Box::pin(cp.pin_retained_actor(actor, op, journal)).await
}

#[cfg(feature = "test-hooks")]
pub(crate) async fn registered(
    cp: &Failover,
    op: &Operation,
    journal: &PgPool,
) -> Result<(), FailoverError> {
    Box::pin(cp.pin_registered_retained(op, journal)).await
}

#[cfg(feature = "test-hooks")]
pub(crate) async fn remote(
    cp: &Failover,
    nodes: &SshNodes,
    op: &Operation,
    journal: &PgPool,
) -> Result<(), FailoverError> {
    Box::pin(cp.pin_remote_retained(nodes, op, journal)).await
}

#[cfg(not(feature = "test-hooks"))]
pub(crate) async fn source(
    _: &Failover,
    _: &SeedStore,
    _: &Operation,
    _: &PgPool,
) -> Result<(), FailoverError> {
    Err(ABSENT)
}

#[cfg(not(feature = "test-hooks"))]
pub(crate) async fn actor(
    _: &Failover,
    _: RetainedActor,
    _: &Operation,
    _: &PgPool,
) -> Result<(), FailoverError> {
    Err(ABSENT)
}

#[cfg(not(feature = "test-hooks"))]
pub(crate) async fn registered(
    _: &Failover,
    _: &Operation,
    _: &PgPool,
) -> Result<(), FailoverError> {
    Err(ABSENT)
}

#[cfg(not(feature = "test-hooks"))]
pub(crate) async fn remote(
    _: &Failover,
    _: &SshNodes,
    _: &Operation,
    _: &PgPool,
) -> Result<(), FailoverError> {
    Err(ABSENT)
}
