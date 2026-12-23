//! Offline only. Accepts the pinned unmodified source prefix; never prints corpus values.
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
};
use unicode_normalization::UnicodeNormalization;
use xorf::{BinaryFuse16, Filter};
const PREFIX: &str = "ddaec510110e27ae0b1c4cd1f9829e925f5d0ed7edd81368d71a6abe43f04db0";
fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes.as_ref().iter().map(|v| format!("{v:02x}")).collect()
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: build_password_filter source-prefix.txt output-directory")?;
    let out = std::env::args().nth(2).ok_or("missing output directory")?;
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut hasher = Sha256::new();
    let mut normalized = BTreeSet::new();
    let mut count = 0;
    loop {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        hasher.update(&line);
        count += 1;
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        let text = std::str::from_utf8(&line)?;
        normalized.insert(text.nfkc().collect::<String>());
    }
    if count != 1_000_003 || hex(hasher.finalize()) != PREFIX || normalized.len() != 1_000_000 {
        return Err("source prefix provenance mismatch".into());
    }
    let keys: BTreeSet<u64> = normalized
        .iter()
        .map(|s| u64::from_le_bytes(Sha256::digest(s.as_bytes())[..8].try_into().expect("eight")))
        .collect();
    if keys.len() != 1_000_000 {
        return Err("64-bit key collision".into());
    }
    let keys: Vec<_> = keys.into_iter().collect();
    let filter = BinaryFuse16::try_from(&keys).map_err(|_| "filter construction failed")?;
    if !keys.iter().all(|key| filter.contains(key)) {
        return Err("false negative".into());
    }
    // Disable xorf uniform-random: unused fingerprints must start at zero.
    // Sorted keys, fixed splitmix64 state=1 and LE encoding are reproducible.
    let mut value = serde_json::to_value(&filter)?;
    value
        .as_object_mut()
        .ok_or("object")?
        .insert("fingerprints".into(), serde_json::json!([]));
    let header = serde_json::to_vec(&value)?;
    let mut bytes = b"MLKBF16\x01".to_vec();
    bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&header);
    for fp in filter.fingerprints.iter() {
        bytes.extend_from_slice(&fp.to_le_bytes())
    }
    let sha = hex(Sha256::digest(&bytes));
    fs::write(Path::new(&out).join("passwords.bf16"), &bytes)?;
    let metadata = serde_json::json!({"format_version":1,"source_repository":"https://github.com/danielmiessler/SecLists","source_commit":"c205c36a445bff37f8e58a9ec829105cd4975c58","source_path":"Passwords/Common-Credentials/xato-net-10-million-passwords.txt","source_license":"MIT","physical_lines_consumed":count,"prefix_sha256":PREFIX,"distinct_nfkc_keys":keys.len(),"normalization":"Unicode NFKC; remove LF then at most one CR, no trimming or case folding","key_hash":"SHA-256 UTF-8, first 8 bytes little-endian","filter":"xorf 0.13.0 BinaryFuse16","construction":"sorted unique u64 keys; splitmix64 initial state=1; unused fingerprints zero-initialized (uniform-random disabled)","unicode_version":unicode_normalization::UNICODE_VERSION,"no_false_negatives_verified":keys.len(),"filter_bytes":bytes.len(),"filter_sha256":sha});
    fs::write(
        Path::new(&out).join("passwords-provenance.json"),
        serde_json::to_vec_pretty(&metadata)?,
    )?;
    writeln!(
        std::io::stdout(),
        "verified {} members; {} bytes; SHA256 {}",
        keys.len(),
        bytes.len(),
        sha
    )?;
    Ok(())
}
