//! `Range` and `If-Range` of `downloadExport` (RFC 9110 §14, the contract's
//! subset): one byte range of the decrypted zip; anything else is the whole
//! file. Rights, state and expiry are checked before this runs.
use axum::http::{HeaderMap, header};
use std::ops::Range;

/// The request headers a download answers by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conditions {
    range: Option<String>,
    if_range: Option<String>,
}

impl Conditions {
    /// A repeated header is not one range: it counts as absent, and the
    /// whole file is sent.
    pub fn read(headers: &HeaderMap) -> Self {
        let single = |name| {
            let mut values = headers.get_all(name).iter();
            match (values.next(), values.next()) {
                (Some(value), None) => value.to_str().ok().map(str::to_owned),
                _ => None,
            }
        };
        Self {
            range: single(header::RANGE),
            if_range: single(header::IF_RANGE),
        }
    }

    /// What to send of a file of `size` bytes whose validator is `etag`.
    pub(super) fn ask(&self, size: u64, etag: &str) -> Ask {
        let Some(range) = self.range.as_deref() else {
            return Ask::Whole;
        };
        // Strong comparison: a weak tag or a date never matches.
        if self.if_range.as_deref().is_some_and(|tag| tag != etag) {
            return Ask::Whole;
        }
        parse(range, size)
    }
}

/// The answer a download gives to its conditions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Ask {
    /// 200 with every byte.
    Whole,
    /// 206 with bytes `start..end` (end exclusive).
    Part(Range<u64>),
    /// 416: the range starts at or past the end, or asks for no bytes.
    Unsatisfiable,
}

fn parse(value: &str, size: u64) -> Ask {
    let Some(spec) = value
        .split_once('=')
        .filter(|(unit, _)| unit.eq_ignore_ascii_case("bytes"))
        .map(|(_, spec)| spec)
    else {
        return Ask::Whole;
    };
    let Some((first, last)) = spec.split_once('-') else {
        return Ask::Whole;
    };
    match (number(first), number(last)) {
        (None, Some(suffix)) if first.is_empty() => {
            if suffix == 0 || size == 0 {
                Ask::Unsatisfiable
            } else {
                Ask::Part(size.saturating_sub(suffix)..size)
            }
        }
        (Some(start), None) if last.is_empty() => satisfiable(start, size, size),
        (Some(start), Some(end)) if start <= end => {
            satisfiable(start, end.saturating_add(1).min(size), size)
        }
        _ => Ask::Whole,
    }
}

fn satisfiable(start: u64, end: u64, size: u64) -> Ask {
    if start >= size {
        Ask::Unsatisfiable
    } else {
        Ask::Part(start..end)
    }
}

/// Digits only: no sign, space or second range.
fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{Ask, Conditions};
    use axum::http::{HeaderMap, HeaderValue, header};

    const TAG: &str = "\"abc\"";

    fn ask(range: &str, if_range: Option<&str>) -> Ask {
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, HeaderValue::from_str(range).expect("range"));
        if let Some(tag) = if_range {
            headers.insert(header::IF_RANGE, HeaderValue::from_str(tag).expect("tag"));
        }
        Conditions::read(&headers).ask(100, TAG)
    }

    #[test]
    fn one_range_of_each_form() {
        assert_eq!(ask("bytes=0-9", None), Ask::Part(0..10));
        assert_eq!(ask("bytes=90-", None), Ask::Part(90..100));
        assert_eq!(ask("bytes=-10", None), Ask::Part(90..100));
        assert_eq!(ask("bytes=-1000", None), Ask::Part(0..100));
        assert_eq!(ask("bytes=95-1000", None), Ask::Part(95..100));
        assert_eq!(ask("BYTES=0-0", None), Ask::Part(0..1));
    }

    #[test]
    fn a_range_past_the_end_is_unsatisfiable() {
        assert_eq!(ask("bytes=100-", None), Ask::Unsatisfiable);
        assert_eq!(ask("bytes=100-200", None), Ask::Unsatisfiable);
        assert_eq!(ask("bytes=-0", None), Ask::Unsatisfiable);
    }

    #[test]
    fn several_or_malformed_ranges_send_the_whole_file() {
        for range in [
            "bytes=0-1,5-6",
            "bytes=9-1",
            "bytes=a-b",
            "bytes= 0-1",
            "items=0-1",
            "bytes=-",
            "bytes=+1-2",
            "0-1",
        ] {
            assert_eq!(ask(range, None), Ask::Whole, "{range}");
        }
    }

    #[test]
    fn if_range_matches_only_the_same_strong_tag() {
        assert_eq!(ask("bytes=10-", Some(TAG)), Ask::Part(10..100));
        assert_eq!(ask("bytes=10-", Some("\"other\"")), Ask::Whole);
        assert_eq!(ask("bytes=10-", Some("W/\"abc\"")), Ask::Whole);
        assert_eq!(
            ask("bytes=10-", Some("Wed, 16 Dec 2026 10:00:00 GMT")),
            Ask::Whole
        );
    }

    #[test]
    fn repeated_range_headers_send_the_whole_file() {
        let mut headers = HeaderMap::new();
        headers.append(header::RANGE, HeaderValue::from_static("bytes=0-1"));
        headers.append(header::RANGE, HeaderValue::from_static("bytes=2-3"));
        assert_eq!(Conditions::read(&headers).ask(100, TAG), Ask::Whole);
    }
}
