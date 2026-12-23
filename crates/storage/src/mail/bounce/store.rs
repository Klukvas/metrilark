//! Only a completed transaction may move the feed position. The compare and
//! swap also fences a late failure after another API instance has committed.
use super::{Batch, FeedError, Worker};
use chrono::{DateTime, Utc};
use secrecy::{ExposeSecret, SecretString};

pub(super) struct Snapshot {
    pub cursor: SecretString,
    pub polled_at: Option<DateTime<Utc>>,
    pub server_now: DateTime<Utc>,
}

pub(super) trait Store: Sync {
    fn load(&self, provider: &str) -> impl Future<Output = Result<Snapshot, ()>> + Send;
    fn fail(
        &self,
        provider: &str,
        old: &Snapshot,
        error: FeedError,
    ) -> impl Future<Output = Result<(), ()>> + Send;
    fn commit(
        &self,
        provider: &str,
        old: &Snapshot,
        batch: Batch,
    ) -> impl Future<Output = Result<DateTime<Utc>, ()>> + Send;
}

// SMTP detaches its session, so pool size alone cannot enforce the limit.
// Acquire before checkout and release on every return or cancellation. The
// provider runs between store calls, with neither a connection nor a permit.
impl Store for Worker {
    async fn load(&self, provider: &str) -> Result<Snapshot, ()> {
        let _permit = self.gate.acquire().await.map_err(|_| ())?;
        let row = sqlx::query!("/*cp:mail_bounce_load*/ SELECT cursor,polled_at,now() AS server_now FROM public.email_bounce_cursor WHERE provider=$1", provider)
            .fetch_one(&self.pool).await.map_err(|_| ())?;
        Ok(Snapshot {
            cursor: row.cursor.into(),
            polled_at: row.polled_at,
            server_now: row.server_now.ok_or(())?,
        })
    }

    async fn fail(&self, provider: &str, old: &Snapshot, error: FeedError) -> Result<(), ()> {
        let _permit = self.gate.acquire().await.map_err(|_| ())?;
        let result = sqlx::query!("/*cp:mail_bounce_error*/ UPDATE public.email_bounce_cursor SET last_error=$2 WHERE provider=$1 AND cursor=$3 AND polled_at IS NOT DISTINCT FROM $4", provider, error.code(), old.cursor.expose_secret(), old.polled_at)
            .execute(&self.pool).await.map_err(|_| ())?;
        if result.rows_affected() != 1 {
            return Err(());
        }
        Ok(())
    }

    async fn commit(
        &self,
        provider: &str,
        old: &Snapshot,
        batch: Batch,
    ) -> Result<DateTime<Utc>, ()> {
        let _permit = self.gate.acquire().await.map_err(|_| ())?;
        let mut tx = self.pool.begin().await.map_err(|_| ())?;
        let advanced = sqlx::query!("/*cp:mail_bounce_advance*/ UPDATE public.email_bounce_cursor SET cursor=$2,polled_at=now(),last_error=NULL WHERE provider=$1 AND cursor=$3 AND polled_at IS NOT DISTINCT FROM $4 RETURNING polled_at", provider, batch.next.expose_secret(), old.cursor.expose_secret(), old.polled_at)
            .fetch_one(&mut *tx).await.map_err(|_| ())?;
        let at = advanced.polled_at.ok_or(())?;
        // A single write per distinct HMAC, in deterministic lock order.
        for (mac, reason) in batch.writes {
            sqlx::query!("/*cp:mail_bounce_upsert*/ INSERT INTO public.email_suppression (address_hmac,reason) VALUES ($1,$2) ON CONFLICT (address_hmac) DO UPDATE SET created_at=now(),expires_at=now()+interval '13 months',reason=$2", mac.as_slice(), reason.code())
                .execute(&mut *tx).await.map_err(|_| ())?;
        }
        tx.commit().await.map_err(|_| ())?;
        Ok(at)
    }
}
