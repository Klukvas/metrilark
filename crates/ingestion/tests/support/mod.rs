#![allow(dead_code)]
use serde_json::Value;
use std::path::PathBuf;
pub fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/contracts/fixtures")
}
pub fn load(path: &str) -> Value {
    serde_json::from_slice(&std::fs::read(fixtures().join(path)).expect("fixture readable"))
        .expect("fixture JSON")
}
pub fn hex(value: &str) -> Vec<u8> {
    value
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            u8::from_str_radix(std::str::from_utf8(pair).expect("valid fixture value"), 16)
                .expect("valid fixture value")
        })
        .collect()
}
pub fn hex_text(value: &[u8]) -> String {
    value.iter().map(|byte| format!("{byte:02x}")).collect()
}
pub fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|array| {
            array
                .iter()
                .map(|v| v.as_str().expect("valid fixture value").to_owned())
                .collect()
        })
        .unwrap_or_default()
}
pub fn source(value: &Value) -> metrilark_ingestion::SourceClass {
    if value == "trusted_server" {
        metrilark_ingestion::SourceClass::TrustedServer
    } else {
        metrilark_ingestion::SourceClass::PublicBrowser
    }
}
pub fn relation(tags: &std::collections::BTreeMap<String, String>, id: &Value, relation: &Value) {
    if let Some(relation) = relation.as_str() {
        let (different, reference) = relation
            .strip_prefix('!')
            .map_or((false, relation), |value| (true, value));
        assert_eq!(
            tags[id.as_str().expect("valid fixture value")] == tags[reference],
            !different
        );
    }
}
