use std::time::Duration;
use tokio::time::Instant;

pub(super) const CLEANUP_EVERY: Duration = Duration::from_secs(60);
const FOLLOWER_WARN: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
pub(super) struct TaskState {
    follower_since: Option<Instant>,
    last_warning: Option<Instant>,
    failed: bool,
}

impl TaskState {
    pub(super) fn follower(&mut self, now: Instant) -> Option<u64> {
        let since = *self.follower_since.get_or_insert(now);
        if now.duration_since(since) >= FOLLOWER_WARN
            && self
                .last_warning
                .is_none_or(|last| now.duration_since(last) >= FOLLOWER_WARN)
        {
            self.last_warning = Some(now);
            Some(now.duration_since(since).as_secs())
        } else {
            None
        }
    }

    pub(super) fn success(&mut self) {
        self.follower_since = None;
        self.last_warning = None;
        self.failed = false;
    }

    pub(super) fn failure(&mut self) -> bool {
        self.follower_since = None;
        self.last_warning = None;
        !std::mem::replace(&mut self.failed, true)
    }
}

pub(super) fn cleanup_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= CLEANUP_EVERY)
}

#[cfg(test)]
mod tests {
    use super::{TaskState, cleanup_due};
    use std::time::Duration;
    use tokio::time::Instant;

    #[test]
    fn cleanup_is_immediate_then_every_sixty_seconds() {
        let now = Instant::now();
        assert!(cleanup_due(None, now));
        assert!(!cleanup_due(Some(now), now + Duration::from_secs(59)));
        assert!(cleanup_due(Some(now), now + Duration::from_secs(60)));
    }

    #[test]
    fn follower_warns_only_after_continuous_five_minutes() {
        let mut state = TaskState::default();
        let now = Instant::now();
        assert_eq!(state.follower(now), None);
        assert_eq!(state.follower(now + Duration::from_secs(299)), None);
        assert_eq!(state.follower(now + Duration::from_secs(300)), Some(300));
        assert_eq!(state.follower(now + Duration::from_secs(599)), None);
        assert_eq!(state.follower(now + Duration::from_secs(600)), Some(600));
        state.success();
        assert_eq!(state.follower(now + Duration::from_secs(900)), None);
        assert!(state.failure());
        assert!(!state.failure());
        state.success();
        assert!(state.failure());
    }
}
