//! Query `sdk=<name>/<semver>` (operations «Версии SDK»): at most 32 bytes,
//! names `browser`|`node`, never rejects the request.
use crate::SourceClass;

/// A parsed, source-class–compatible SDK version eligible for `sdk_version_seen`
/// once the configuration allowlist also accepts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SdkVersion {
    pub sdk_name: &'static str,
    pub major: i16,
    pub minor: i16,
    pub patch: i16,
}

/// Classification of the first `sdk=` query value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdkQuery {
    /// No `sdk=` parameter.
    Absent,
    /// Closed format and matching source_class pair (allowlist checked later).
    Match(SdkVersion),
    /// Present but invalid, oversized, or wrong name/class pair → metric `other`.
    Other,
}

/// First `sdk=` value. Invalid / mismatched / oversized values become
/// [`SdkQuery::Other`] and are never collected into the set.
pub fn parse_query(query: &str, source_class: SourceClass) -> SdkQuery {
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key.as_ref() != "sdk" {
            continue;
        }
        return match parse_value(value.as_ref(), source_class) {
            Some(version) => SdkQuery::Match(version),
            None => SdkQuery::Other,
        };
    }
    SdkQuery::Absent
}

fn parse_value(raw: &str, source_class: SourceClass) -> Option<SdkVersion> {
    if raw.len() > 32 || !raw.is_ascii() {
        return None;
    }
    let (name, version) = raw.split_once('/')?;
    let sdk_name = match (name, source_class) {
        ("browser", SourceClass::PublicBrowser) => "browser",
        ("node", SourceClass::TrustedServer) => "node",
        _ => return None,
    };
    let mut parts = version.split('.');
    let major = parse_part(parts.next()?)?;
    let minor = parse_part(parts.next()?)?;
    let patch = parse_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(SdkVersion {
        sdk_name,
        major,
        minor,
        patch,
    })
}

fn parse_part(part: &str) -> Option<i16> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Leading zeros are fine (`01`); reject overflow of smallint.
    part.parse::<i16>().ok().filter(|n| *n >= 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_matching_pairs_and_rejects_the_rest() {
        assert_eq!(
            parse_query("sdk=browser/1.2.3", SourceClass::PublicBrowser),
            SdkQuery::Match(SdkVersion {
                sdk_name: "browser",
                major: 1,
                minor: 2,
                patch: 3
            })
        );
        assert_eq!(
            parse_query("pid=x&sdk=node/0.1.0", SourceClass::TrustedServer),
            SdkQuery::Match(SdkVersion {
                sdk_name: "node",
                major: 0,
                minor: 1,
                patch: 0
            })
        );
        assert_eq!(
            parse_query("sdk=browser/1.2.3", SourceClass::TrustedServer),
            SdkQuery::Other
        );
        assert_eq!(
            parse_query("sdk=node/1.2.3", SourceClass::PublicBrowser),
            SdkQuery::Other
        );
        assert_eq!(
            parse_query("sdk=browser/1.2", SourceClass::PublicBrowser),
            SdkQuery::Other
        );
        assert_eq!(
            parse_query("sdk=other/1.0.0", SourceClass::PublicBrowser),
            SdkQuery::Other
        );
        assert_eq!(
            parse_query(
                &format!("sdk={}", "x".repeat(40)),
                SourceClass::PublicBrowser
            ),
            SdkQuery::Other
        );
        assert_eq!(
            parse_query("pid=x", SourceClass::PublicBrowser),
            SdkQuery::Absent
        );
    }
}
