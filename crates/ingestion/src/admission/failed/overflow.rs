//! Exact membership for accepted overflow searches, bounded by the shared burst.
use crate::admission::prefix::Key;
use std::collections::VecDeque;

struct Member {
    id: u64,
    key: Key,
    pending: usize,
}
#[derive(Default)]
pub(super) struct Overflow {
    members: Vec<Member>,
    // FIFO attributes the shared bucket's actual refill/clamp to its debits.
    // All but the head debit are whole units; their sum never exceeds the
    // maximum shared burst plus outstanding reservations (at most 11 units
    // for tokens, 44 for public identifiers: twice the 22-unit burst).
    debits: VecDeque<(Option<u64>, f64)>,
    next_id: u64,
}
impl Overflow {
    pub fn contains(&mut self, current: Key, previous: Option<Key>) -> bool {
        if let Some(member) = self
            .members
            .iter_mut()
            .find(|member| member.key == current || Some(member.key) == previous)
        {
            member.key = current;
            true
        } else {
            false
        }
    }
    pub fn reserve(&mut self, key: Key) -> u64 {
        if let Some(member) = self.members.iter_mut().find(|member| member.key == key) {
            member.pending += 1;
            return member.id;
        }
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("overflow identity exhaustion");
        self.members.push(Member {
            id: self.next_id,
            key,
            pending: 1,
        });
        self.next_id
    }
    pub fn finish(&mut self, identity: Option<u64>, failed: bool) {
        if let Some(identity) = identity {
            self.members
                .iter_mut()
                .find(|member| member.id == identity)
                .expect("owned overflow member")
                .pending -= 1;
        }
        if failed {
            self.debits.push_back((identity, 1.0));
        }
        self.prune();
    }
    pub fn advance(&mut self, debt: f64) {
        let recorded: f64 = self.debits.iter().map(|(_, amount)| amount).sum();
        let mut repaid = (recorded - debt).max(0.0);
        while let Some((_, amount)) = self.debits.front_mut() {
            if repaid < *amount {
                *amount -= repaid;
                break;
            }
            repaid -= *amount;
            self.debits.pop_front();
        }
        self.prune();
    }
    fn prune(&mut self) {
        self.members.retain(|member| {
            member.pending > 0
                || self
                    .debits
                    .iter()
                    .any(|(identity, _)| *identity == Some(member.id))
        });
    }
    #[cfg(test)]
    pub fn members(&self) -> usize {
        self.members.len()
    }
    #[cfg(test)]
    pub fn debits(&self) -> usize {
        self.debits.len()
    }
}
