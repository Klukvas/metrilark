//! Point-to-point readback between a confirmed actor and the comparison
//! service. The operator stream never carries these frames.
use super::{
    Closed, Inventory, LedgerSnapshot, LiveCheckpoint, Part, Sections, SeedStore, position,
};
use crate::restore::services::frame;
use metrilark_ingestion::budget_sampler::seed::sink_actor::verification::PairReplay;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

impl LiveCheckpoint {
    pub(crate) async fn relay(
        &self,
        store: &SeedStore,
        out: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), Closed> {
        let env = &self.pair().envelope;
        let mut body = store
            .verification_body(&env.binding, env.cursor)?
            .ok_or(Closed::Partial)?;
        if body.receipt() != self.pair() {
            return Err(Closed::Conflict);
        }
        while let Some(page) = body.next_page()? {
            for part in page {
                frame::write(out, &part).await?;
            }
        }
        out.shutdown().await.map_err(|_| Closed::Session)
    }

    pub(crate) async fn receive(
        &self,
        inventory: Inventory,
        input: &mut (impl AsyncRead + Unpin),
    ) -> Result<LedgerSnapshot, Closed> {
        let env = &self.pair().envelope;
        let through = env.cursor.position.map(position);
        let (binding, cut) = inventory.challenge(through)?;
        if env.binding != binding || env.cursor != cut {
            return Err(Closed::Conflict);
        }
        let mut replay = PairReplay::new(env)?;
        let mut sections = Sections::default();
        for _ in 0..env.row_count - 2 {
            let part: Part = frame::read(input).await?;
            replay.push(&part)?;
            sections.push(part, &binding, cut)?;
        }
        frame::end(input).await?;
        replay.finish()?;
        sections.finish(inventory, through)
    }
}
