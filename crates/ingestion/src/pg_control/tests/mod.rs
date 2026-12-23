//! Core tests on fakes and paused tokio time, and `live`: the adapter on a
//! real PostgreSQL (ignored unless `--ignored`).
mod backend_key_limits;
mod bounds;
mod budget;
mod expiry;
mod failures;
pub(super) mod fakes;
mod last_load;
mod live;
mod metrics_docs;
mod negative;
mod pause;
mod plans;
mod public_id_limits;
mod quota;
mod races;
mod rows;
mod slots;
mod snapshot;
mod stale;
mod touch;
mod ttl;
mod unpublished;

use crate::http::{ControlPlane, Credential, KeyChannel, Lookup, Resolved};
use crate::journal::EnvKind;
use fakes::Rig;
use secrecy::SecretString;
use std::time::Duration;

fn public(n: u32) -> Credential {
    credential(KeyChannel::Public, n)
}

fn backend(n: u32) -> Credential {
    credential(KeyChannel::Backend, n)
}

fn credential(channel: KeyChannel, n: u32) -> Credential {
    Credential::new(
        channel,
        EnvKind::Production,
        SecretString::from(format!("credential-{n}")),
    )
}

/// Lets detached tasks (budget reads, background refreshes) run to completion.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

async fn advance(duration: Duration) {
    tokio::time::advance(duration).await;
    settle().await;
}

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn millis(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn resolved(lookup: Lookup) -> Resolved {
    match lookup {
        Lookup::Resolved(resolved) => resolved,
        other => panic!("expected a record, got {other:?}"),
    }
}

async fn served(rig: &Rig, credential: &Credential) -> Resolved {
    resolved(rig.core.lookup(credential).await)
}

async fn is_unavailable(rig: &Rig, credential: &Credential) -> bool {
    matches!(rig.core.lookup(credential).await, Lookup::Unavailable)
}

/// The key was known lately and nothing may be served: the HTTP layer
/// answers with the channel's expiry cause.
async fn is_expired(rig: &Rig, credential: &Credential) -> bool {
    matches!(rig.core.lookup(credential).await, Lookup::Expired)
}

async fn is_unknown(rig: &Rig, credential: &Credential) -> bool {
    matches!(rig.core.lookup(credential).await, Lookup::Unknown)
}
