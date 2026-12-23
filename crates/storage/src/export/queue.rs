//! The fair export queue (4-06 D-9, finding B2-11): each organization has one
//! job in line, its oldest; the next one joins at the end when the previous
//! finished. A free slot takes the first job in line; an organization gets a
//! second slot only while no other organization waits.
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use uuid::Uuid;

/// The oldest `queued` job of an organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct QueueHead {
    pub id: Uuid,
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub requested_by: Uuid,
    pub created_at: DateTime<Utc>,
}

/// The head a free slot takes. `running` counts each organization's running
/// jobs; `finished` is the latest `finished_at` of each organization's jobs.
pub(super) fn next_head<'a>(
    heads: &'a [QueueHead],
    running: &HashMap<Uuid, usize>,
    finished: &HashMap<Uuid, DateTime<Utc>>,
) -> Option<&'a QueueHead> {
    let in_line = |head: &QueueHead| {
        let joined = finished
            .get(&head.organization_id)
            .map_or(head.created_at, |at| head.created_at.max(*at));
        (joined, head.id)
    };
    let idle = heads
        .iter()
        .filter(|head| running.get(&head.organization_id).copied().unwrap_or(0) == 0)
        .min_by_key(|head| in_line(head));
    idle.or_else(|| heads.iter().min_by_key(|head| in_line(head)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + TimeDelta::seconds(seconds)
    }

    fn head(organization: u128, id: u128, created: i64) -> QueueHead {
        QueueHead {
            id: Uuid::from_u128(id),
            organization_id: Uuid::from_u128(organization),
            project_id: Uuid::from_u128(organization + 1000),
            requested_by: Uuid::from_u128(organization + 2000),
            created_at: at(created),
        }
    }

    #[test]
    fn oldest_idle_organization_first() {
        let heads = [head(1, 11, 5), head(2, 21, 3), head(3, 31, 4)];
        let (idle, none) = (HashMap::new(), HashMap::new());
        assert_eq!(
            next_head(&heads, &idle, &none).map(|h| h.id),
            Some(Uuid::from_u128(21))
        );
        // Organization 2 runs one: the others go first even though it is older.
        let running = HashMap::from([(Uuid::from_u128(2), 1)]);
        assert_eq!(
            next_head(&heads, &running, &none).map(|h| h.id),
            Some(Uuid::from_u128(31))
        );
    }

    #[test]
    fn a_next_job_joins_the_line_when_the_previous_finished() {
        // Organization 1 queued its second job first, but its first finished
        // after organization 2 queued: organization 2 goes first.
        let heads = [head(1, 12, 1), head(2, 21, 10)];
        let finished = HashMap::from([(Uuid::from_u128(1), at(20))]);
        assert_eq!(
            next_head(&heads, &HashMap::new(), &finished).map(|h| h.id),
            Some(Uuid::from_u128(21))
        );
        // A finish before the job was queued changes nothing.
        let finished = HashMap::from([(Uuid::from_u128(1), at(0))]);
        assert_eq!(
            next_head(&heads, &HashMap::new(), &finished).map(|h| h.id),
            Some(Uuid::from_u128(12))
        );
    }

    #[test]
    fn a_second_slot_only_when_nobody_else_waits() {
        let heads = [head(1, 12, 1)];
        let running = HashMap::from([(Uuid::from_u128(1), 1)]);
        assert_eq!(
            next_head(&heads, &running, &HashMap::new()).map(|h| h.id),
            Some(Uuid::from_u128(12))
        );
        assert_eq!(next_head(&[], &running, &HashMap::new()), None);
    }
}
