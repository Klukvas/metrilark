//! Scope both node sessions to one CP transaction. Never hold them over
//! a worker exchange that must acquire the same host locks.
use super::{CLOSED, FailoverError, Locked, Recheck};
use crate::host::{
    cut_store::{Stored, selection::wire::StepHold},
    recovery::Endpoint,
};
use std::future::Future;

#[derive(Clone, Copy)]
pub(super) struct Source<'a> {
    pub stored: &'a Stored<'a>,
    pub endpoint: Endpoint<'a>,
    pub journal: Option<&'a Recheck>,
}

pub(super) async fn step_transaction<T>(
    stored: &Stored<'_>,
    endpoint: Endpoint<'_>,
    journal: Option<&Recheck>,
    work: impl Future<Output = Result<(Locked, T), FailoverError>>,
) -> Result<T, FailoverError> {
    protected(
        Some(Source {
            stored,
            endpoint,
            journal,
        }),
        async |_| work.await,
    )
    .await
}

// Drain both clients on refusal before a fresh retry. Only the original
// transaction may commit. A lost final acknowledgement is not success.
pub(super) async fn protected<T>(
    source: Option<Source<'_>>,
    work: impl AsyncFnOnce(Option<&mut StepHold>) -> Result<(Locked, T), FailoverError>,
) -> Result<T, FailoverError> {
    let Some(source) = source else {
        let (state, result) = work(None).await?;
        if state.live_volume.is_some() {
            return Err(super::REFUSED);
        }
        state.tx.commit().await?;
        return Ok(result);
    };
    let locks = Box::pin(source.stored.lock_step(source.endpoint))
        .await
        .map_err(|_| CLOSED)?;
    held(locks, source.journal, work).await
}

pub(super) async fn held<T>(
    locks: StepHold,
    journal: Option<&Recheck>,
    work: impl AsyncFnOnce(Option<&mut StepHold>) -> Result<(Locked, T), FailoverError>,
) -> Result<T, FailoverError> {
    held_transaction(locks, journal, async |locks| {
        let (state, value) = work(Some(locks)).await?;
        Ok((state.tx, value))
    })
    .await
}

/// A later read-only check can use the same lock protocol without
/// acquiring a step 9 mutation handle after billing has resumed.
pub(super) async fn held_transaction<T>(
    mut locks: StepHold,
    journal: Option<&Recheck>,
    work: impl AsyncFnOnce(
        &mut StepHold,
    )
        -> Result<(sqlx::Transaction<'static, sqlx::Postgres>, T), FailoverError>,
) -> Result<T, FailoverError> {
    let result = async {
        let (tx, result) = work(&mut locks).await?;
        locks.before_commit().await.map_err(|_| CLOSED)?;
        if let Some(check) = journal {
            check.confirm().await.map_err(|_| CLOSED)?;
        }
        tx.commit().await?;
        Ok(result)
    }
    .await;
    match result {
        Err(err) => {
            locks.cancel().await;
            Err(err)
        }
        Ok(value) => {
            locks.committed().await.map_err(|_| CLOSED)?;
            Ok(value)
        }
    }
}
