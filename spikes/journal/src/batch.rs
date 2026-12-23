//! Synthetic key corpus: 10% pre-existing candidates spread across the retained seed.
use sha2::{Digest, Sha256};

pub struct Batch {
    pub environment: String,
    pub organization: String,
    pub identifiers: Vec<String>,
    pub business: Vec<Vec<u8>>,
    pub hashes: Vec<i64>,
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
    pub fn new(size: usize, ordinal: u64) -> Self {
        let environment_number = ordinal % 400;
        let environment = environment_number.to_string();
        let mut existing_candidates = 0;
        let identifiers: Vec<String> = (0..size)
            .map(|index| {
                if (ordinal + index as u64).is_multiple_of(10) {
                    existing_candidates += 1;
                    let digest = Sha256::digest((ordinal * 100 + index as u64).to_be_bytes());
                    let slot =
                        u64::from_be_bytes(digest[..8].try_into().expect("digest width")) % 34_560;
                    existing_id(slot * 400 + environment_number)
                } else {
                    digest_key(ordinal * 100 + index as u64).0
                }
            })
            .collect();
        // 1/9 of the 90% fresh events: 10% of total traffic, two live kids.
        let business: Vec<Vec<u8>> = (0..size)
            .filter(|index| {
                !(ordinal + *index as u64).is_multiple_of(10)
                    && (ordinal + *index as u64).is_multiple_of(9)
            })
            .flat_map(|index| {
                [
                    digest_key(ordinal * 200 + index as u64 * 2).1,
                    digest_key(ordinal * 200 + index as u64 * 2 + 1).1,
                ]
            })
            .collect();
        let mut hashes: Vec<i64> = identifiers
            .iter()
            .map(|identifier| {
                let digest = Sha256::digest(format!("e|{environment}|2|{identifier}"));
                i64::from_be_bytes(digest[..8].try_into().expect("digest width"))
            })
            .chain(business.iter().map(|tag| {
                let digest = Sha256::digest(
                    [b"b|".as_slice(), environment.as_bytes(), tag.as_slice()].concat(),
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
            existing_candidates,
        }
    }
}
