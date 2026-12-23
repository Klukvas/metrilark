use super::*;
use aws_sdk_s3::types::Object;
const BUCKET: &str = "test";
const PREFIX: &str = "ledger/";

fn page(keys: &[&str], current: Option<&str>, next: Option<&str>) -> ListObjectsV2Output {
    let mut builder = ListObjectsV2Output::builder()
        .name(BUCKET)
        .prefix(PREFIX)
        .key_count(keys.len() as i32)
        .max_keys(PAGE_SIZE)
        .is_truncated(next.is_some())
        .set_continuation_token(current.map(str::to_owned))
        .set_next_continuation_token(next.map(str::to_owned));
    for key in keys {
        builder = builder.contents(Object::builder().key(*key).build());
    }
    builder.build()
}

#[test]
fn full_catalog_requires_an_explicit_end_and_distinct_ordered_keys() {
    let mut l = Listing::default();
    let first = page(&["ledger/a", "ledger/b"], None, Some("t"));
    let last = page(&["ledger/c"], Some("t"), None);
    assert_eq!(l.append(BUCKET, PREFIX, &first), Ok(true));
    assert_eq!(l.append(BUCKET, PREFIX, &last), Ok(false));
    assert_eq!(l.keys, ["ledger/a", "ledger/b", "ledger/c"]);
    assert_eq!(
        Listing::default().append(BUCKET, PREFIX, &page(&[], None, None)),
        Ok(false)
    );
    for bad in [
        page(&["ledger/b"], Some("t"), None),
        page(&["ledger/a"], Some("t"), None),
        page(&["ledger/c"], Some("t"), Some("t")),
        page(&[], Some("t"), None),
        page(&["ledger/c"], None, None),
        page(&["ledger/c"], Some("other"), None),
        page(&["ledger/c"], Some("t"), Some("")),
        page(&["ledger/c"], Some("t"), Some(" ")),
        page(&["ledger/c"], Some("t"), Some(&"x".repeat(TOKEN_BYTES + 1))),
    ] {
        let mut l = Listing::default();
        assert_eq!(l.append(BUCKET, PREFIX, &first), Ok(true));
        assert_eq!(l.append(BUCKET, PREFIX, &bad), Err(CLOSED));
    }
}

#[test]
fn malformed_scope_or_partial_list_never_returns_a_prefix() {
    for case in 0..15 {
        let mut p = page(&["ledger/a"], None, None);
        match case {
            0 => p.name = Some("unknown".into()),
            1 => p.prefix = None,
            2 => p.is_truncated = None,
            3 => p.is_truncated = Some(true),
            4 => p.next_continuation_token = Some("extra".into()),
            5 => p.key_count = Some(0),
            6 => p.max_keys = Some(0),
            7 => p.start_after = Some("unexpected".into()),
            8 => p.delimiter = Some("/".into()),
            9 => p = page(&[], None, Some("x")),
            10 => p = page(&["ledger/b", "ledger/a"], None, None),
            11 => p = page(&["ledger/a", "ledger/a"], None, None),
            12 => p = page(&["ledger/"], None, None),
            13 => p = page(&["manifests/ledger/not-a-day"], None, None),
            _ => p = page(&[&format!("ledger/{}", "a".repeat(1024))], None, None),
        }
        assert_eq!(
            Listing::default().append(BUCKET, PREFIX, &p),
            Err(CLOSED),
            "{case}"
        );
    }
}

#[test]
fn repeated_older_token_and_resource_exhaustion_are_refusals() {
    let mut l = Listing::default();
    for (key, current, next, answer) in [
        ("ledger/a", None, Some("a"), Ok(true)),
        ("ledger/b", Some("a"), Some("b"), Ok(true)),
        ("ledger/c", Some("b"), Some("a"), Err(CLOSED)),
    ] {
        assert_eq!(
            l.append(BUCKET, PREFIX, &page(&[key], current, next)),
            answer
        );
    }
    let mut full = Listing {
        bytes: KEY_BYTES - 1,
        ..Listing::default()
    };
    assert_eq!(
        full.append(BUCKET, PREFIX, &page(&["ledger/a"], None, None)),
        Err(CLOSED)
    );
    let mut l = Listing::default();
    for i in 1..=PAGE_LIMIT {
        let key = format!("ledger/{i:06}");
        let next = i.to_string();
        let p = page(&[&key], l.next.as_deref(), Some(&next));
        assert_eq!(
            l.append(BUCKET, PREFIX, &p),
            if i == PAGE_LIMIT {
                Err(CLOSED)
            } else {
                Ok(true)
            }
        );
    }
}
