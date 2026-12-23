//! First capture for the unchanged active journal. A later invocation
//! may not silently replace the file or move its WAL boundary.
use super::{CLOSED, Failover, FailoverError, Locked, REFUSED, Uuid, live::source_cursor};
use crate::host::{
    Node, cut_store,
    recovery::{self, Endpoint},
};
use crate::restore::journal::coverage::Mode;
use crate::restore::{
    core::{
        cut_file::{Header, Manifest},
        rebase::LedgerRebase,
    },
    cp_failover::ledger_epoch,
    journal::{coverage, live, rollback::CursorLead},
};
use metrilark_ingestion::budget_sampler::seed::Cursor;
use metrilark_metering::restore_position::{
    FrozenCutView, JournalPos, ProofCapture, RestoreOrigin, SuffixCoverage, VerifiedCut,
};
use sqlx::PgPool;

#[derive(Debug)]
pub struct LiveCut {
    pub header: Header,
    pub manifest: Manifest,
    pub request: LedgerRebase,
}

impl LiveCut {
    fn build(
        node: &Node,
        cursor: Cursor,
        header: Header,
        manifest: Manifest,
        suffix: Vec<JournalPos>,
    ) -> Result<Self, FailoverError> {
        let origin = RestoreOrigin {
            dataset_id: header.dataset,
            activation_id: header.activation,
        };
        let cut = VerifiedCut::verify(
            FrozenCutView {
                parent: origin,
                child: origin,
                certified: JournalPos::new(header.certified.txid, header.certified.seq),
                suffix,
            },
            SuffixCoverage::Complete,
            ProofCapture::Complete {
                body_bytes: manifest.bytes(),
                rows: manifest.rows(),
            },
        )
        .map_err(|_| REFUSED)?;
        let stored = cut_store::reopen(node, &header, manifest).map_err(|_| CLOSED)?;
        let receipt = stored.ledger_receipt(cursor).map_err(|_| REFUSED)?;
        let request = LedgerRebase {
            operation_id: header.operation,
            cut,
            ancestry: Some(receipt),
            target_epoch: 1,
        };
        Ok(Self {
            header,
            manifest,
            request,
        })
    }
}

impl Failover {
    async fn cut_state(
        &self,
        id: Uuid,
        mode: Mode,
        result: Option<&LiveCut>,
    ) -> Result<(Uuid, Cursor, [u8; 32]), FailoverError> {
        let mut state = Locked::acquire(self, id, false).await?;
        let prefix = state.cut_context(mode == Mode::Capture, result).await?;
        let cursor = source_cursor(ledger_epoch::read_cursor_in(&mut state.tx).await?)?;
        state.tx.commit().await?;
        Ok((state.pause, cursor, prefix))
    }

    /// The public operator command stays disabled. The caller supplies
    /// trusted node registration and a pinned test deployment, never an
    /// operator-selected proof path or a physical cut from flags.
    pub async fn capture_live_cut(
        &self,
        id: Uuid,
        journal: &PgPool,
        endpoint: Endpoint<'_>,
        node: &Node,
    ) -> Result<LiveCut, FailoverError> {
        self.read_cut(id, journal, endpoint, node, Mode::Capture)
            .await
    }

    /// Restart only on the same live primary. A missing or mismatched
    /// pin is never an instruction to create a new file.
    pub async fn reopen_live_cut(
        &self,
        id: Uuid,
        journal: &PgPool,
        endpoint: Endpoint<'_>,
        node: &Node,
    ) -> Result<LiveCut, FailoverError> {
        self.read_cut(id, journal, endpoint, node, Mode::Reopen)
            .await
    }

    async fn read_cut(
        &self,
        id: Uuid,
        journal: &PgPool,
        endpoint: Endpoint<'_>,
        node: &Node,
        mode: Mode,
    ) -> Result<LiveCut, FailoverError> {
        let prior = self.cut_state(id, mode, None).await?;
        let (pause, cursor, _) = prior;
        let mut leader = CursorLead::take(journal).await.map_err(|_| CLOSED)?;
        let mut guard = live::hold(journal, cursor).await.map_err(|_| CLOSED)?;
        let result = Box::pin(
            guard.monitor(&mut leader, async |witness, snapshot, check| {
                let initial = recovery::check_cut(endpoint, id, pause, cursor, witness, None)
                    .await
                    .map_err(|_| CLOSED)?;
                check.confirm().await.map_err(|_| CLOSED)?;
                let source = coverage::Source {
                    registrations_sha256: initial.registrations,
                    operation: id,
                    pause,
                    cursor,
                    node,
                    journal,
                    witness,
                    snapshot,
                    check: &check,
                };
                let (header, manifest, suffix) = source.read(mode).await.map_err(|_| CLOSED)?;
                let registered = node.clone();
                let cut = tokio::task::spawn_blocking(move || {
                    LiveCut::build(&registered, cursor, header, manifest, suffix)
                })
                .await
                .map_err(|_| CLOSED)??;
                let current =
                    recovery::check_cut(endpoint, id, pause, cursor, witness, Some(&cut.header))
                        .await
                        .map_err(|_| CLOSED)?;
                if initial != current {
                    return Err(REFUSED);
                }
                live::compare_current(journal, cursor, witness, snapshot)
                    .await
                    .map_err(|_| CLOSED)?;
                if self.cut_state(id, mode, Some(&cut)).await? != prior {
                    return Err(REFUSED);
                }
                check.confirm().await.map_err(|_| CLOSED)?;
                Ok(cut)
            }),
        )
        .await
        .map_err(|_| CLOSED)??;
        guard.release().await.map_err(|_| CLOSED)?;
        leader.release().await;
        Ok(result)
    }
}
