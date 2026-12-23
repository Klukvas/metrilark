//! Whole-body reservations: one organization cannot occupy the shared pool.
use super::response::HttpError;
use crate::{journal::UnavailableReason, validation::BODY_LIMIT};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

pub(super) const ORGANIZATION_BODIES: usize = super::INFLIGHT_BODY_BYTES / 5 / BODY_LIMIT;
#[cfg_attr(test, derive(Debug))]
pub(crate) struct BodyBudget {
    global: Arc<Semaphore>,
    organizations: Mutex<HashMap<Uuid, usize>>,
}
impl BodyBudget {
    pub fn new(bytes: usize) -> Self {
        Self {
            global: Arc::new(Semaphore::new(bytes)),
            organizations: Mutex::new(HashMap::new()),
        }
    }
    pub(super) fn reserve(self: &Arc<Self>, organization: Uuid) -> Result<Reservation, HttpError> {
        let mut organizations = self
            .organizations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let count = organizations.get(&organization).copied().unwrap_or(0);
        if count >= ORGANIZATION_BODIES {
            return Err(HttpError::unavailable(UnavailableReason::BodyBudget));
        }
        let global = self
            .global
            .clone()
            .try_acquire_many_owned(BODY_LIMIT as u32)
            .map_err(|_| HttpError::unavailable(UnavailableReason::BodyBudget))?;
        organizations.insert(organization, count + 1);
        Ok(Reservation {
            budget: self.clone(),
            organization,
            _global: global,
        })
    }
    #[cfg(test)]
    pub fn available_permits(&self) -> usize {
        self.global.available_permits()
    }
    #[cfg(test)]
    pub fn organization_count(&self) -> usize {
        self.organizations.lock().expect("budget").len()
    }
}
pub(super) struct Reservation {
    budget: Arc<BodyBudget>,
    organization: Uuid,
    _global: OwnedSemaphorePermit,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        let mut organizations = self
            .budget
            .organizations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = organizations.get_mut(&self.organization) {
            *count -= 1;
            if *count == 0 {
                organizations.remove(&self.organization);
            }
        }
    }
}
