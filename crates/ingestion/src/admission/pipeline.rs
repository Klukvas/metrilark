//! An immutable preview separates every refusal from the first event debit.
use super::{
    AdmissionSnapshot, EventRefusal, Key, Refusal, State, bucket::Bucket, check, check_hour,
    global, nominal, prefix, specifications,
};
use crate::http::{EntitlementState, Resolved, Scope};
use std::{net::IpAddr, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub(super) struct Preview {
    pending: Vec<(Key, Bucket, Scope)>,
    prefix: Option<prefix::Key>,
    prefix_bucket: Bucket,
}
impl Preview {
    fn new(
        state: &mut State,
        resolved: &Resolved,
        ip: Option<IpAddr>,
        diagnostic: bool,
        now: Instant,
    ) -> Self {
        let n_live = state.scale.n_live;
        let integral = state.scale.integral;
        let limited = state
            .hysteresis
            .get(&resolved.tenant.organization_id)
            .copied()
            .unwrap_or(false);
        let pending = specifications(resolved, diagnostic, limited, n_live)
            .into_iter()
            .map(|(key, limit, scope)| {
                let bucket = state.buckets.get(&key).map_or_else(
                    || Bucket::at_scale(limit, now, integral),
                    |bucket| bucket.at_integral(limit, now, integral),
                );
                (key, bucket, scope)
            })
            .collect();
        let prefix = state
            .prefixes
            .get(ip, Some(resolved.tenant.environment_id), now, integral);
        let prefix_bucket = match &prefix {
            Some((_, bucket)) => {
                bucket.at_integral(nominal::IP_EVENTS.limit(n_live), now, integral)
            }
            None => {
                state
                    .prefixes
                    .overflow
                    .at_integral(nominal::OVERFLOW.limit(n_live), now, integral)
            }
        };
        Self {
            pending,
            prefix: prefix.map(|(key, _)| key),
            prefix_bucket,
        }
    }
    fn remember_policy(&self, state: &mut State, now: Instant) {
        // Failed batches still observe resized policies, without event debit.
        state.global = state.global.at_integral(
            nominal::global(state.scale.n_live),
            now,
            state.scale.integral,
        );
        for (key, bucket, _) in &self.pending {
            state.buckets.insert(*key, bucket.clone());
        }
        self.put_prefix(state, self.prefix_bucket.clone());
    }
    fn put_prefix(&self, state: &mut State, bucket: Bucket) {
        match self.prefix {
            Some(key) => state.prefixes.put(key, bucket),
            None => state.prefixes.overflow = bucket,
        }
    }
    fn check(&self, count: usize, full: bool) -> Result<(), EventRefusal> {
        if full {
            return Err(EventRefusal::Rate(Refusal {
                scope: Scope::Organization,
                retry_after: 60,
            }));
        }
        check(&self.prefix_bucket, count, Scope::IpPrefix).map_err(EventRefusal::Rate)?;
        for (_, bucket, scope) in &self.pending {
            check(bucket, count, *scope).map_err(EventRefusal::Rate)?;
        }
        Ok(())
    }
}
impl State {
    pub(super) fn preview(
        &mut self,
        resolved: &Resolved,
        ip: Option<IpAddr>,
        count: usize,
        diagnostic: bool,
        snapshot: Option<&AdmissionSnapshot>,
        now: Instant,
    ) -> Result<Preview, EventRefusal> {
        self.observe(snapshot, now);
        self.organization_limits.insert(
            resolved.tenant.organization_id,
            if matches!(resolved.plan.state, EntitlementState::Trial { .. }) {
                nominal::ORGANIZATION_TRIAL
            } else {
                nominal::ORGANIZATION_PAID
            },
        );
        let full = self
            .full_organizations
            .contains(&resolved.tenant.organization_id);
        let plan = Preview::new(self, resolved, ip, diagnostic, now);
        plan.remember_policy(self, now);
        plan.check(count, full)?;
        if diagnostic {
            check_hour(
                self,
                resolved.tenant.project_id,
                count,
                self.scale.n_live,
                now,
            )
            .map_err(EventRefusal::Rate)?;
        }
        Ok(plan)
    }
    pub(super) fn commit(
        &mut self,
        plan: Preview,
        project: Uuid,
        count: usize,
        diagnostic: bool,
        now: Instant,
    ) -> Result<(), EventRefusal> {
        // Local limits passed in preview and the caller's quota admitted.
        // Check the global ceiling last, before the first event debit.
        let global = global::check(&self.global, count, self.scale.n_live, now)
            .ok_or(EventRefusal::Global)?;
        self.global = global;
        for (key, bucket, _) in &plan.pending {
            self.buckets.insert(*key, bucket.debit(count));
        }
        plan.put_prefix(self, plan.prefix_bucket.debit(count));
        if diagnostic {
            let events = self.diagnostics.entry(project).or_default();
            while events.front().is_some_and(|(at, _)| {
                now.saturating_duration_since(*at) >= Duration::from_secs(3600)
            }) {
                events.pop_front();
            }
            events.push_back((now, count));
        }
        Ok(())
    }
}
