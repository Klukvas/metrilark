//! One bound across every prefix namespace. Clones share a single slot.
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
pub(in crate::admission) struct Slots {
    used: AtomicU64,
    capacity: u64,
}
impl Slots {
    pub fn new(capacity: u64) -> Arc<Self> {
        Arc::new(Self {
            used: AtomicU64::new(0),
            capacity,
        })
    }
    pub(super) fn acquire(self: &Arc<Self>) -> Option<Arc<Slot>> {
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (used < self.capacity).then_some(used + 1)
            })
            .ok()?;
        Some(Arc::new(Slot {
            owner: self.clone(),
            state: std::sync::Mutex::new(Status {
                generation: 0,
                pins: 0,
                resident: false,
                active: true,
            }),
        }))
    }
    pub fn full(&self) -> bool {
        self.used.load(Ordering::Acquire) >= self.capacity
    }
    #[cfg(test)]
    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }
}
pub(super) struct Slot {
    owner: Arc<Slots>,
    state: std::sync::Mutex<Status>,
}
struct Status {
    generation: u64,
    pins: usize,
    resident: bool,
    active: bool,
}
impl Slot {
    pub(super) fn generation(&self) -> u64 {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.generation = state
            .generation
            .checked_add(1)
            .expect("prefix generation exhaustion");
        state.resident = true;
        state.generation
    }
    pub(super) fn pin(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pins += 1;
    }
    pub(super) fn unpin(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.pins -= 1;
        self.release_if_unused(&mut state);
    }
    pub(super) fn removed(&self, generation: u64) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A replaced value or migrated HMAC key can be reclaimed later than
        // its successor. Only removal of the current generation releases it.
        if state.generation == generation {
            state.resident = false;
            self.release_if_unused(&mut state);
        }
    }
    pub(super) fn discard(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.resident = false;
        self.release_if_unused(&mut state);
    }
    fn release_if_unused(&self, state: &mut Status) {
        if state.active && !state.resident && state.pins == 0 {
            state.active = false;
            self.owner.used.fetch_sub(1, Ordering::AcqRel);
        }
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.active {
            self.owner.used.fetch_sub(1, Ordering::AcqRel);
        }
    }
}
