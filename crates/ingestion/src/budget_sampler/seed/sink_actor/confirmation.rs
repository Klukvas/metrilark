//! A fresh journal process checks the committed hold for a generation
//! switch or the exact unseeded sampler cursor for live bootstrap.
use super::super::{
    ArtifactKind, Closed, LiveBaseline, Operation, Receipt, source_mode::SourceMode, sql, status,
};
use super::{
    Expected, SeedStore,
    server::SESSION_LIMIT,
    verification::pin,
    wire::{read_frame, write_frame},
};
use sqlx::postgres::PgConnectOptions;
use std::future::Future;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::UnixStream,
};

/// Budget sampler service only. Never acquire the writer lock here.
pub async fn send(
    stream: UnixStream,
    options: &PgConnectOptions,
    op: &Operation,
    source: &Receipt,
) -> Result<(), Closed> {
    let mode = op.source_mode()?;
    if source.envelope.binding != op.binding(ArtifactKind::SeedSource)
        || source.envelope.cursor.origin != op.source.cp_cursor.origin
        || source.envelope.cursor.position > op.source.frozen_cut.position
        || source.receipt_id.is_nil()
        || source.envelope.sha256 == [0; 32]
    {
        return Err(Closed::Provenance);
    }
    let baseline = if mode == SourceMode::Live {
        op.confirm_live_source(source, status::observe(options).await?)?
    } else {
        let mut connection = super::super::super::leader::connect(options)
            .await
            .map_err(|_| Closed::Session)?;
        sql::begin_read(&mut connection).await?;
        let state = sql::state_matching(&mut connection, Some((op, source))).await?;
        if !state.active
            || state.meta != state.cursor.origin
            || state.meta.epoch != 1
            || state.seeded_epoch.is_some()
            || state.operation_id == Some(op.operation_id)
            || state.marker.is_some()
        {
            return Err(Closed::Provenance);
        }
        super::super::super::sql::commit(&mut connection)
            .await
            .map_err(|_| Closed::Database)?;
        None
    };
    let mut stream = stream;
    write_frame(&mut stream, source).await?;
    if let Some(status) = baseline {
        write_frame(&mut stream, &status.checkpoint()?).await?;
    }
    stream.shutdown().await.map_err(|_| Closed::Session)
}

// Do not publish even a valid status until the authenticated session
// terminates cleanly. The legacy receipt-only exchange remains unchanged
// for a generation switch or a sampler behind the cut.
async fn reply(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    op: &Operation,
    source: &Receipt,
) -> Result<Option<LiveBaseline>, Closed> {
    if read_frame::<_, Receipt>(reader, 8192).await?.as_ref() != Some(source) {
        return Err(Closed::Conflict);
    }
    let baseline = if let Some(pin) = op.live_window_reference(source.envelope.cursor)? {
        let bytes = read_frame::<_, String>(reader, 8192)
            .await?
            .ok_or(Closed::Partial)?;
        let baseline = LiveBaseline::resume(bytes.as_bytes(), op.operation_id, op.target, pin)?;
        if !baseline.first_generation_at(source.envelope.cursor) {
            return Err(Closed::Conflict);
        }
        Some(baseline)
    } else {
        None
    };
    if read_frame::<_, Receipt>(reader, 8192).await?.is_some() {
        return Err(Closed::Conflict);
    }
    Ok(baseline)
}

impl SeedStore {
    pub async fn confirm_held<F>(
        &self,
        op: &Operation,
        source: &Receipt,
        launch: impl FnOnce(Receipt) -> F,
    ) -> Result<(), Closed>
    where
        F: Future<Output = Result<(Expected, UnixStream), Closed>>,
    {
        let b = op.binding(ArtifactKind::SeedSource);
        let (held, _) = self.read_certified(op)?;
        if held.source != *source {
            return Err(Closed::Conflict);
        }
        tokio::time::timeout(SESSION_LIMIT, async {
            let peer = launch(source.clone()).await?;
            pin(&peer, &b, self.recovery_roles()?.journal)?;
            let mut reader = BufReader::new(peer.1);
            if let Some(baseline) = reply(&mut reader, op, source).await? {
                self.pin_live(op.operation_id, op.target, &baseline)?;
            }
            Ok(())
        })
        .await
        .map_err(|_| Closed::Session)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget_sampler::seed::{Envelope, tests::operation};
    use uuid::Uuid;

    #[tokio::test]
    async fn exact_reply_requires_a_canonical_checkpoint_and_clean_eof() {
        let mut op = operation();
        op.target = op.source.cp_cursor.origin;
        let cut = op.source.frozen_cut;
        let mut source = Receipt {
            receipt_id: Uuid::new_v4(),
            envelope: Envelope {
                binding: op.binding(ArtifactKind::SeedSource),
                cursor: cut,
                byte_count: 600,
                row_count: 2,
                sha256: [3; 32],
            },
        };
        let mut frame = Vec::new();
        write_frame(&mut frame, &source).await.unwrap();
        let checkpoint = |id| serde_json::json!([id, cut, null, null]);
        let canonical = serde_json::to_string(&(op.operation_id, cut, (), ())).unwrap();
        let mut ok = frame.clone();
        write_frame(&mut ok, &canonical).await.unwrap();
        let baseline = reply(&mut ok.as_slice(), &op, &source)
            .await
            .unwrap()
            .unwrap();
        assert!(baseline.first_generation_at(cut));
        assert!(reply(&mut frame.as_slice(), &op, &source).await.is_err());
        for bad in [
            format!("{canonical} "),
            checkpoint(Uuid::new_v4()).to_string(),
            String::new(),
        ] {
            let mut bytes = frame.clone();
            write_frame(&mut bytes, &bad).await.unwrap();
            assert!(reply(&mut bytes.as_slice(), &op, &source).await.is_err());
        }
        for garbage in [&b"x"[..], &b"\n"[..], &frame[..]] {
            let bytes = [&ok[..], garbage].concat();
            assert!(reply(&mut bytes.as_slice(), &op, &source).await.is_err());
        }
        source.envelope.cursor = op.source.cp_cursor;
        let mut behind = Vec::new();
        write_frame(&mut behind, &source).await.unwrap();
        assert!(
            reply(&mut behind.as_slice(), &op, &source)
                .await
                .unwrap()
                .is_none()
        );
        write_frame(&mut behind, &canonical).await.unwrap();
        assert!(reply(&mut behind.as_slice(), &op, &source).await.is_err());
    }
}
