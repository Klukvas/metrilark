//! Invitation rules: the four states, how long one lives and the limits that
//! keep the dashboard from becoming a mailing service (ADR-0003 п. 8, 9).
use chrono::{DateTime, Duration, Utc};

/// Pending invitations of one organization (409 `limit_exceeded`).
pub const PENDING_PER_ORGANIZATION: usize = 50;
/// Members plus pending invitations of one organization: `MemberList.maxItems`,
/// so the member list is never cut (409 `limit_exceeded`).
pub const SEATS_PER_ORGANIZATION: usize = 500;
/// Organizations a user belongs to: `OrganizationSummaryList.maxItems` and
/// `CurrentSession.organizations` (409 `limit_exceeded`).
pub const MEMBERSHIPS_PER_USER: usize = 100;
/// Invitation letters one sender queues a day across every organization.
pub const LETTERS_PER_SENDER_PER_DAY: usize = 30;
/// One invitation is resent at most once an hour (429, `scope: invitation`).
pub const RESEND_INTERVAL_MINUTES: i64 = 60;
/// Letters one address receives across all organizations; above them a letter
/// waits (`deferred`) instead of being refused, so the answer is no oracle.
pub const RECIPIENT_LETTERS_PER_HOUR: usize = 3;
pub const RECIPIENT_LETTERS_PER_DAY: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvitationState {
    Pending,
    Accepted,
    Expired,
    Revoked,
}
impl InvitationState {
    pub fn as_str(self) -> &'static str {
        match self {
            InvitationState::Pending => "pending",
            InvitationState::Accepted => "accepted",
            InvitationState::Expired => "expired",
            InvitationState::Revoked => "revoked",
        }
    }
    pub fn parse(value: &str) -> Option<InvitationState> {
        [
            InvitationState::Pending,
            InvitationState::Accepted,
            InvitationState::Expired,
            InvitationState::Revoked,
        ]
        .into_iter()
        .find(|state| state.as_str() == value)
    }

    /// A stored `pending` past its expiry is expired, even before a write
    /// stores the transition: readers never show a dead invitation as live.
    pub fn effective(self, expires_at: DateTime<Utc>, now: DateTime<Utc>) -> InvitationState {
        match self {
            InvitationState::Pending if expires_at <= now => InvitationState::Expired,
            other => other,
        }
    }
}

/// Seconds until the oldest of the `limit` most recent entries leaves a window
/// of `window`: the `Retry-After` of a full budget. `times` is oldest first and
/// holds only entries inside the window. None while the budget has room.
pub fn budget_retry_after(
    times: &[DateTime<Utc>],
    limit: usize,
    window: Duration,
    now: DateTime<Utc>,
) -> Option<u64> {
    if times.len() < limit || limit == 0 {
        return None;
    }
    let frees_at = times[times.len() - limit] + window;
    let seconds = (frees_at - now)
        .num_seconds()
        .clamp(1, window.num_seconds());
    Some(seconds.unsigned_abs())
}

/// Whether a recipient may get one more letter now. `sent` are the moments
/// earlier letters to the same address left, in any order.
pub fn recipient_has_room(sent: &[DateTime<Utc>], now: DateTime<Utc>) -> bool {
    let within = |window: Duration| sent.iter().filter(|at| **at > now - window).count();
    within(Duration::hours(1)) < RECIPIENT_LETTERS_PER_HOUR
        && within(Duration::hours(24)) < RECIPIENT_LETTERS_PER_DAY
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::<Utc>::UNIX_EPOCH + Duration::days(20_000) + Duration::minutes(minutes)
    }

    #[test]
    fn a_pending_invitation_past_expiry_reads_as_expired() {
        let pending = InvitationState::Pending;
        assert_eq!(pending.effective(at(10), at(9)), InvitationState::Pending);
        assert_eq!(pending.effective(at(10), at(10)), InvitationState::Expired);
        let revoked = InvitationState::Revoked;
        assert_eq!(revoked.effective(at(10), at(20)), InvitationState::Revoked);
        assert_eq!(
            InvitationState::parse("accepted"),
            Some(InvitationState::Accepted)
        );
        assert_eq!(InvitationState::parse("declined"), None);
    }

    #[test]
    fn a_full_budget_waits_for_its_oldest_counted_entry() {
        let day = Duration::hours(24);
        let times = [at(0), at(60), at(120)];
        assert_eq!(budget_retry_after(&times, 4, day, at(180)), None);
        // Three of three used: the first frees at 24 h after it.
        assert_eq!(
            budget_retry_after(&times, 3, day, at(180)),
            Some((24 * 60 - 180) * 60)
        );
        // Two of the limit two: the second-newest one decides.
        assert_eq!(
            budget_retry_after(&times, 2, day, at(180)),
            Some((24 * 60 - 120) * 60)
        );
        assert_eq!(budget_retry_after(&times, 3, day, at(24 * 60 + 1)), Some(1));
    }

    #[test]
    fn recipient_gets_three_letters_an_hour_and_five_a_day() {
        let now = at(24 * 60);
        assert!(recipient_has_room(&[], now));
        let hour = [now - Duration::minutes(5); 3];
        assert!(!recipient_has_room(&hour, now));
        let spread = [
            now - Duration::hours(2),
            now - Duration::hours(3),
            now - Duration::hours(4),
            now - Duration::hours(5),
        ];
        assert!(recipient_has_room(&spread, now));
        let day = [spread.as_slice(), &[now - Duration::hours(6)]].concat();
        assert!(!recipient_has_room(&day, now));
        let old = [now - Duration::hours(25); 9];
        assert!(recipient_has_room(&old, now));
    }
}
