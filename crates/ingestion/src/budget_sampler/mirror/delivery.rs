//! Call-local batching; no payload or retry frontier survives a publication.
use super::{Batch, Mirror, Organization, fingerprint, key, mirror_rows};
use std::future::Future;

#[derive(Clone, Copy, Debug)]
pub(super) enum SendError {
    Rejected,
    Database,
}

// Limit each plan-view query, including organizations with many retained versions.
const PLAN_BOUND: std::time::Duration = std::time::Duration::from_secs(1);

impl Mirror {
    pub(super) async fn resolve_and_deliver<R, RFut, S, SFut>(
        &mut self,
        rows: Vec<Organization>,
        mut skipped: u64,
        mut resolve: R,
        mut send: S,
    ) -> Result<u64, &'static str>
    where
        R: FnMut(Vec<Organization>) -> RFut,
        RFut: Future<Output = Result<(Vec<Organization>, u64), &'static str>>,
        S: FnMut(Batch) -> SFut,
        SFut: Future<Output = Result<u64, SendError>>,
    {
        // Resolve and send the rotated leading organization before reading the
        // next chunk. A slow plan-view read cannot erase that known COMMIT.
        let mut offset = 0;
        let mut sent = false;
        let mut oversized = false;
        let mut timed_out = false;
        let mut largest_success = 0;
        loop {
            if offset == rows.len() {
                break;
            }
            let size = if offset == 0 { 1 } else { self.plan_size.get() };
            let end = (offset + size).min(rows.len());
            let result =
                tokio::time::timeout(PLAN_BOUND, resolve(rows[offset..end].to_vec())).await;
            let (resolved, deferred) = match result {
                Ok(Ok(result)) => result,
                Ok(Err("timeout")) | Err(_) => {
                    timed_out = true;
                    self.plan_size.timeout();
                    if end - offset == 1 {
                        return Err("timeout");
                    }
                    continue;
                }
                Ok(Err(reason)) => return Err(reason),
            };
            largest_success = largest_success.max(end - offset);
            offset = end;
            skipped += deferred;
            match self
                .deliver_chunk(resolved, 0, &mut send, !sent, false)
                .await
            {
                Ok((omitted, wrote)) => {
                    skipped += omitted;
                    sent |= wrote;
                }
                Err("organization_oversize") => oversized = true,
                Err(reason) => return Err(reason),
            }
        }
        if oversized {
            return Err("organization_oversize");
        }
        if !sent {
            // Only a complete traversal may prove an unchanged/empty image.
            let (skipped, _) = self
                .deliver_chunk(Vec::new(), skipped, send, false, true)
                .await?;
            if !timed_out {
                self.plan_size.success(largest_success);
            }
            return Ok(skipped);
        }
        if !timed_out {
            self.plan_size.success(largest_success);
        }
        Ok(skipped)
    }

    #[cfg(test)]
    pub(super) async fn deliver<F, Fut>(
        &mut self,
        rows: Vec<Organization>,
        skipped: u64,
        send: F,
    ) -> Result<u64, &'static str>
    where
        F: FnMut(Batch) -> Fut,
        Fut: Future<Output = Result<u64, SendError>>,
    {
        self.deliver_chunk(rows, skipped, send, true, true)
            .await
            .and_then(|(skipped, wrote)| {
                if wrote {
                    Ok(skipped)
                } else {
                    Err("organization_rejected")
                }
            })
    }

    async fn deliver_chunk<F, Fut>(
        &mut self,
        rows: Vec<Organization>,
        mut skipped: u64,
        mut send: F,
        leading_singleton: bool,
        heartbeat: bool,
    ) -> Result<(u64, bool), &'static str>
    where
        F: FnMut(Batch) -> Fut,
        Fut: Future<Output = Result<u64, SendError>>,
    {
        let oversized = rows
            .iter()
            .filter(|row| row.projects.len() > mirror_rows::MAX_PROJECTS)
            .count() as u64;
        metrics::counter!("budget_sampler_quota_mirror_oversized_organizations_total")
            .increment(oversized);
        let mut changed: Vec<_> = rows
            .into_iter()
            .filter(|row| {
                row.projects.len() <= mirror_rows::MAX_PROJECTS
                    && self.confirmed.get(&key(row)) != Some(&fingerprint(row))
            })
            .collect();
        if changed.is_empty() {
            // An empty call must never conceal a deferred/oversized/unsent image.
            if skipped > 0 {
                return Err("plan_window");
            }
            if oversized > 0 {
                return Err("organization_oversize");
            }
            if heartbeat {
                self.attempt(&[], &mut send).await.map_err(|_| "database")?;
            }
            return Ok((0, heartbeat));
        }
        let mut groups = Vec::new();
        if leading_singleton {
            groups.push(vec![changed.remove(0)]);
        }
        let mut group = Vec::new();
        let mut projects = 0;
        for row in changed {
            if group.len() == mirror_rows::MAX_STATES
                || projects + row.projects.len() > mirror_rows::MAX_PROJECTS
            {
                groups.push(std::mem::take(&mut group));
                projects = 0;
            }
            projects += row.projects.len();
            group.push(row);
        }
        if !group.is_empty() {
            groups.push(group);
        }
        let mut wrote = false;
        for group in groups {
            match self.attempt(&group, &mut send).await {
                Ok(omitted) => {
                    wrote = true;
                    if omitted == 0 || group.len() == 1 {
                        skipped += omitted;
                        continue;
                    }
                }
                Err(SendError::Rejected) if group.len() == 1 => {
                    self.reject();
                    skipped += 1;
                    continue;
                }
                Err(SendError::Rejected) => {}
                Err(SendError::Database) => return Err("database"),
            }
            // A rollback or unidentified omission cannot confirm any org.
            for row in group {
                match self.attempt(&[row], &mut send).await {
                    Ok(omitted) => {
                        wrote = true;
                        skipped += omitted;
                    }
                    Err(SendError::Rejected) => {
                        self.reject();
                        skipped += 1;
                    }
                    Err(SendError::Database) => return Err("database"),
                }
            }
        }
        if oversized > 0 {
            return Err("organization_oversize");
        }
        Ok((skipped, wrote))
    }

    async fn attempt<F, Fut>(
        &mut self,
        rows: &[Organization],
        send: &mut F,
    ) -> Result<u64, SendError>
    where
        F: FnMut(Batch) -> Fut,
        Fut: Future<Output = Result<u64, SendError>>,
    {
        // Invalidate BEFORE awaiting begin/query/COMMIT: cancellation and unknown
        // COMMIT outcome can never leave a participant marked as delivered.
        for row in rows {
            self.confirmed.remove(&key(row));
        }
        let batch = mirror_rows::batches(rows.to_vec())
            .expect("prechecked organization bound")
            .remove(0);
        let skipped = send(batch).await?;
        // Count each known CP return before another await, even if isolation
        // later times out. Retries are distinct attempts; no round-end recount.
        metrics::counter!("budget_sampler_quota_mirror_skipped_total", "reason" => "cp_window")
            .increment(skipped);
        // Production transport returns only after known COMMIT. No await here.
        self.acknowledge(rows, skipped);
        Ok(skipped)
    }
}
