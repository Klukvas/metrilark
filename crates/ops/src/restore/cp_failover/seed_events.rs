//! The receiver of `SeedProducer::on_event` (2-03 handoff, 4-07 S15): each
//! producer event becomes one `operator_event` row `restore.run` with
//! `details.step = "seed"` and the event code, as it happens. The producer's
//! callback is synchronous; a task writes the rows in order.
use super::FailoverError;
use metrilark_ingestion::budget_sampler::seed::SeedEvent;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::mpsc;
use uuid::Uuid;

/// The writer of one seed run's events; `finish` reports how many were written.
#[derive(Debug)]
pub struct SeedEventLog {
    sender: mpsc::UnboundedSender<SeedEvent>,
    task: tokio::task::JoinHandle<Result<u64, FailoverError>>,
}

impl SeedEventLog {
    pub(super) fn start(pool: PgPool, operation_id: Uuid) -> Self {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut written = 0u64;
            while let Some(event) = receiver.recv().await {
                insert(&pool, &details(operation_id, &event)).await?;
                written += 1;
            }
            Ok(written)
        });
        Self { sender, task }
    }

    /// For `SeedProducer::on_event`. It holds no strong sender, so `finish`
    /// never waits for a producer that is still alive.
    pub fn callback(&self) -> impl FnMut(SeedEvent) + Send + 'static {
        let sender = self.sender.downgrade();
        move |event| {
            // A send fails only after the writer stopped on an error, and
            // `finish` returns that error: the run is not reported clean.
            if let Some(sender) = sender.upgrade() {
                sender.send(event).ok();
            }
        }
    }

    /// Waits until every event sent before this call is written.
    pub async fn finish(self) -> Result<u64, FailoverError> {
        drop(self.sender);
        self.task
            .await
            .map_err(|_| FailoverError("seed_event_writer_panicked"))?
    }
}

/// Closed details: the step, the event code and level, the operation, and a
/// SQLSTATE only when it has the five-character shape.
fn details(operation_id: Uuid, event: &SeedEvent) -> Value {
    let sqlstate = match event {
        SeedEvent::RollbackFailed {
            sqlstate: Some(code),
        } if code.len() == 5
            && code
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) =>
        {
            Value::String(code.clone())
        }
        _ => Value::Null,
    };
    json!({
        "step": "seed",
        "event": event.code(),
        "level": event.level(),
        "operation_id": operation_id,
        "sqlstate": sqlstate,
    })
}

async fn insert(pool: &PgPool, details: &Value) -> Result<(), FailoverError> {
    sqlx::query!(
        "/*cp:restore_seed_event_audit*/ INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','system','restore.run',$1)",
        details
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{SeedEvent, details};
    use uuid::Uuid;

    #[test]
    fn details_hold_codes_only() {
        let operation = Uuid::from_u128(7);
        let wait = details(operation, &SeedEvent::CpWaitingTooLong);
        assert_eq!(wait["step"], "seed");
        assert_eq!(wait["event"], "budget_sampler_seed_cp_waiting_too_long");
        assert_eq!(wait["level"], "error");
        assert_eq!(wait["sqlstate"], serde_json::Value::Null);
        let rollback = SeedEvent::RollbackFailed {
            sqlstate: Some("57P01".into()),
        };
        assert_eq!(details(operation, &rollback)["sqlstate"], "57P01");
        let free_text = SeedEvent::RollbackFailed {
            sqlstate: Some("password=x".into()),
        };
        assert_eq!(
            details(operation, &free_text)["sqlstate"],
            serde_json::Value::Null
        );
    }
}
