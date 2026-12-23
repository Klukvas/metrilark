//! Synthetic key corpus: 10% pre-existing candidates spread across the retained seed.
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub struct Accepted {
    pub identifiers: Vec<String>,
    pub business: Vec<Vec<u8>>,
    pub originals: Vec<String>,
    pub kids: Vec<i16>,
}

pub struct LookupKeys {
    pub identifiers: Vec<String>,
    pub business: Vec<Vec<u8>>,
}

pub struct Batch {
    pub environment: String,
    pub organization: String,
    pub identifiers: Vec<String>,
    pub business: Vec<Vec<u8>>,
    pub hashes: Vec<i64>,
    pub business_keys: Vec<(String, Vec<u8>, i16)>,
    pub existing_candidates: usize,
}

pub fn digest_key(value: u64) -> (String, Vec<u8>) {
    let digest = Sha256::digest(value.to_be_bytes());
    let bytes = digest[..16].to_vec();
    let text = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    (text, bytes)
}

fn existing_id(index: u64) -> String {
    use md5::Digest;
    md5::Md5::digest(format!("event_{index}"))
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Batch {
    pub fn lookup_keys(&self) -> LookupKeys {
        // Each Batch has one environment/source=2 and environment/name=purchase group.
        // Flatten the live-kid tag sets to a union for ANY (no stored-kid predicate).
        // Keep the original packet intact for offered metrics and accepted()'s first winner.
        let mut seen_ids = HashSet::new();
        let mut seen_tags = HashSet::new();
        LookupKeys {
            identifiers: self
                .identifiers
                .iter()
                .filter(|id| seen_ids.insert(*id))
                .cloned()
                .collect(),
            business: self
                .business
                .iter()
                .filter(|tag| seen_tags.insert(*tag))
                .cloned()
                .collect(),
        }
    }

    pub fn accepted(&self, found_ids: &HashSet<String>, found_tags: &HashSet<Vec<u8>>) -> Accepted {
        let mut seen_ids = HashSet::new();
        let mut seen_tags = HashSet::new();
        let mut identifiers = Vec::new();
        let mut keys = Vec::new();
        for id in &self.identifiers {
            if !seen_ids.insert(id.clone()) || found_ids.contains(id) {
                continue;
            }
            let associated: Vec<_> = self
                .business_keys
                .iter()
                .filter(|(event, _, _)| event == id)
                .collect();
            if associated
                .iter()
                .any(|(_, tag, _)| found_tags.contains(tag) || seen_tags.contains(tag))
            {
                continue;
            }
            identifiers.push(id.clone());
            for key in associated {
                if seen_tags.insert(key.1.clone()) {
                    keys.push(key);
                }
            }
        }
        Accepted {
            identifiers,
            business: keys.iter().map(|(_, tag, _)| tag.clone()).collect(),
            originals: keys.iter().map(|(id, _, _)| id.clone()).collect(),
            kids: keys.iter().map(|(_, _, kid)| *kid).collect(),
        }
    }

    pub fn new(size: usize, ordinal: u64, minimum_existing_slot: u64) -> Self {
        let environment_number = ordinal % 400;
        let environment = environment_number.to_string();
        let mut existing_candidates = 0;
        let identifiers: Vec<String> = (0..size)
            .map(|index| {
                if (ordinal + index as u64).is_multiple_of(10) {
                    existing_candidates += 1;
                    let digest = Sha256::digest((ordinal * 100 + index as u64).to_be_bytes());
                    let slot = minimum_existing_slot
                        + u64::from_be_bytes(digest[..8].try_into().expect("digest width"))
                            % (34_560 - minimum_existing_slot);
                    existing_id(slot * 400 + environment_number)
                } else {
                    digest_key(ordinal * 100 + index as u64).0
                }
            })
            .collect();
        // 1/9 of the 90% fresh events: 10% of total traffic, two live kids.
        let business_keys: Vec<(String, Vec<u8>, i16)> = (0..size)
            .filter(|index| {
                !(ordinal + *index as u64).is_multiple_of(10)
                    && (ordinal + *index as u64).is_multiple_of(9)
            })
            .flat_map(|index| {
                [
                    (
                        identifiers[index].clone(),
                        digest_key(ordinal * 200 + index as u64 * 2).1,
                        1,
                    ),
                    (
                        identifiers[index].clone(),
                        digest_key(ordinal * 200 + index as u64 * 2 + 1).1,
                        2,
                    ),
                ]
            })
            .collect();
        let business: Vec<Vec<u8>> = business_keys
            .iter()
            .map(|(_, tag, _)| tag.clone())
            .collect();
        let mut hashes: Vec<i64> = identifiers
            .iter()
            .map(|identifier| {
                let digest = Sha256::digest(format!("e|{environment}|2|{identifier}"));
                i64::from_be_bytes(digest[..8].try_into().expect("digest width"))
            })
            .chain(business.iter().map(|tag| {
                let digest = Sha256::digest(
                    [
                        b"b|".as_slice(),
                        environment.as_bytes(),
                        b"|purchase|".as_slice(),
                        tag.as_slice(),
                    ]
                    .concat(),
                );
                i64::from_be_bytes(digest[..8].try_into().expect("digest width"))
            }))
            .collect();
        hashes.sort_unstable();
        hashes.dedup();
        Self {
            environment,
            organization: (ordinal % 50).to_string(),
            identifiers,
            business,
            hashes,
            business_keys,
            existing_candidates,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_seed_slot_is_deduplicated_before_bind() {
        let batch = Batch::new(100, 94, 0);
        let repeated = existing_id(4918 * 400 + 94);
        assert_eq!(
            batch
                .identifiers
                .iter()
                .filter(|id| **id == repeated)
                .count(),
            2
        );
        let lookup = batch.lookup_keys();
        assert_eq!(lookup.identifiers.len(), 99);
        assert_eq!(lookup.identifiers.iter().collect::<HashSet<_>>().len(), 99);
        let first = batch
            .identifiers
            .iter()
            .position(|id| id == &repeated)
            .unwrap();
        assert_eq!(lookup.identifiers[first], repeated);
        assert_eq!(batch.identifiers.len(), 100);
        assert_eq!(batch.existing_candidates, 10);
        let accepted = batch.accepted(&HashSet::new(), &HashSet::new());
        assert_eq!(accepted.identifiers, lookup.identifiers);
        assert_eq!(accepted.business, batch.business);
        let hits = batch.accepted(&HashSet::from([repeated]), &HashSet::new());
        assert_eq!(hits.identifiers.len(), 98);
    }

    #[test]
    fn b1_b10_b100_bind_arrays_have_no_duplicates() {
        for size in [1, 10, 100] {
            for ordinal in 0..400 {
                // A one-slot suffix forces repeated existing IDs in B100.
                for minimum in [0, 34559] {
                    let batch = Batch::new(size, ordinal, minimum);
                    let lookup = batch.lookup_keys();
                    assert_eq!(
                        lookup.identifiers.len(),
                        lookup.identifiers.iter().collect::<HashSet<_>>().len()
                    );
                    assert_eq!(
                        lookup.business.len(),
                        lookup.business.iter().collect::<HashSet<_>>().len()
                    );
                    let expected: Vec<_> = batch
                        .identifiers
                        .iter()
                        .enumerate()
                        .filter(|(index, id)| !batch.identifiers[..*index].contains(id))
                        .map(|(_, id)| id.clone())
                        .collect();
                    assert_eq!(lookup.identifiers, expected);
                    assert_eq!(lookup.business, batch.business);
                }
            }
        }
    }

    #[test]
    fn business_bind_keeps_all_live_tags_in_first_occurrence_order() {
        let mut batch = Batch::new(2, 1, 1000);
        let first = batch.identifiers[0].clone();
        let second = batch.identifiers[1].clone();
        batch.business_keys = vec![
            (first.clone(), b"X".to_vec(), 1),
            (first.clone(), b"Y".to_vec(), 2),
            (second.clone(), b"Y".to_vec(), 2),
            (second.clone(), b"X".to_vec(), 1),
            (second.clone(), b"Z".to_vec(), 2),
        ];
        batch.business = batch
            .business_keys
            .iter()
            .map(|(_, tag, _)| tag.clone())
            .collect();
        let lookup = batch.lookup_keys();
        assert_eq!(
            lookup.business,
            vec![b"X".to_vec(), b"Y".to_vec(), b"Z".to_vec()]
        );
        assert_eq!(batch.business.len(), 5);
        let accepted = batch.accepted(&HashSet::new(), &HashSet::new());
        assert_eq!(accepted.identifiers, vec![first]);
        assert_eq!(accepted.business, vec![b"X".to_vec(), b"Y".to_vec()]);
        let hit = batch.accepted(&HashSet::new(), &HashSet::from([b"Y".to_vec()]));
        assert!(hit.identifiers.is_empty());
        assert!(hit.business.is_empty());
    }

    #[test]
    fn either_live_tag_hit_rejects_event_and_both_tags() {
        let batch = Batch::new(100, 0, 1000);
        let (original, tag, _) = batch.business_keys[0].clone();
        let accepted = batch.accepted(&HashSet::new(), &HashSet::from([tag]));
        assert!(!accepted.identifiers.contains(&original));
        assert!(!accepted.originals.contains(&original));
        assert_eq!(accepted.identifiers.len(), 99);
        assert_eq!(accepted.business.len(), batch.business.len() - 2);
        assert!(accepted.kids.chunks_exact(2).all(|kids| kids == [1, 2]));
    }

    #[test]
    fn packet_duplicates_preserve_first_order_and_event_hit_skips_tags() {
        let mut batch = Batch::new(100, 0, 1000);
        let original = batch.business_keys[0].0.clone();
        let first = batch.identifiers[0].clone();
        batch.identifiers.insert(1, first.clone());
        let accepted = batch.accepted(&HashSet::from([original.clone()]), &HashSet::new());
        assert_eq!(accepted.identifiers[0], first);
        assert_eq!(
            accepted
                .identifiers
                .iter()
                .filter(|id| **id == first)
                .count(),
            1
        );
        assert!(!accepted.originals.contains(&original));
    }

    #[test]
    fn packet_business_duplicates_keep_first_event_for_either_live_tag() {
        let mut batch = Batch::new(2, 1, 1000);
        batch.business_keys = vec![
            (batch.identifiers[0].clone(), b"X".to_vec(), 1),
            (batch.identifiers[0].clone(), b"Y".to_vec(), 2),
            (batch.identifiers[1].clone(), b"X".to_vec(), 2),
            (batch.identifiers[1].clone(), b"Z".to_vec(), 1),
        ];
        let accepted = batch.accepted(&HashSet::new(), &HashSet::new());
        assert_eq!(accepted.identifiers, vec![batch.identifiers[0].clone()]);
        assert_eq!(accepted.business, vec![b"X".to_vec(), b"Y".to_vec()]);
        assert!(
            accepted
                .originals
                .iter()
                .all(|id| id == &batch.identifiers[0])
        );
    }

    #[test]
    fn original_distribution_and_exact_eligible_suffix_are_stable() {
        let batch = Batch::new(100, 0, 34559);
        assert_eq!(batch.existing_candidates, 10);
        let expected = existing_id(34559 * 400);
        assert!(
            batch
                .identifiers
                .iter()
                .enumerate()
                .all(|(index, id)| index % 10 != 0 || *id == expected)
        );
        assert_eq!(
            batch
                .hashes
                .windows(2)
                .filter(|pair| pair[0] >= pair[1])
                .count(),
            0
        );
    }
}
