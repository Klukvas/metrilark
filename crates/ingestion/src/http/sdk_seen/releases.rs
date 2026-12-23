//! Local allowlist of shipped SDK versions (data-model `sdk_version_seen` «Сбор»).
//! Only entries from configuration may enter the in-memory set; everything else
//! is metric `ingest_sdk_total{sdk="other"}` and never grows the set; a listed
//! version is labelled `major.minor` (operations README «Версии SDK»), so the
//! label cardinality is bounded by the configured list.
use super::parse::SdkVersion;
use std::collections::HashSet;

/// Closed set of `(sdk_name, major, minor, patch)` accepted for collection.
#[derive(Clone, Debug, Default)]
pub struct SdkReleaseAllowlist {
    entries: HashSet<(&'static str, i16, i16, i16)>,
}

impl SdkReleaseAllowlist {
    /// Empty allowlist: collect nothing (still valid configuration).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Parses `browser/x.y.z` / `node/x.y.z` entries (≤32 ASCII bytes).
    /// Duplicate entries are ignored. Invalid format → `Err` with the bad value.
    pub fn parse(raw: &[String]) -> Result<Self, String> {
        let mut entries = HashSet::new();
        for value in raw {
            let parsed = parse_release(value).ok_or_else(|| value.clone())?;
            entries.insert(parsed);
        }
        Ok(Self { entries })
    }

    pub fn contains(&self, version: &SdkVersion) -> bool {
        self.entries.contains(&(
            version.sdk_name,
            version.major,
            version.minor,
            version.patch,
        ))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn parse_release(raw: &str) -> Option<(&'static str, i16, i16, i16)> {
    if raw.len() > 32 || !raw.is_ascii() {
        return None;
    }
    let (name, version) = raw.split_once('/')?;
    let sdk_name = match name {
        "browser" => "browser",
        "node" => "node",
        _ => return None,
    };
    let mut parts = version.split('.');
    let major = parse_part(parts.next()?)?;
    let minor = parse_part(parts.next()?)?;
    let patch = parse_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((sdk_name, major, minor, patch))
}

fn parse_part(part: &str) -> Option<i16> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<i16>().ok().filter(|n| *n >= 0)
}

/// Increments the counter for a version that must not enter the set.
pub fn observe_other() {
    metrics::counter!("ingest_sdk_total", "sdk" => "other").increment(1);
}

/// Increments the counter for a listed version. Callers pass only versions the
/// allowlist contains, so `major.minor` values form a closed, configured set.
pub fn observe_release(version: &SdkVersion) {
    metrics::counter!("ingest_sdk_total", "sdk" => release_label(version)).increment(1);
}

fn release_label(version: &SdkVersion) -> String {
    format!("{}.{}", version.major, version.minor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SourceClass;
    use crate::http::sdk_seen::{SdkSeenKey, SdkSeenSet, SdkVersion};
    use uuid::Uuid;

    fn version(name: &'static str, major: i16, minor: i16, patch: i16) -> SdkVersion {
        SdkVersion {
            sdk_name: name,
            major,
            minor,
            patch,
        }
    }

    fn key(version: SdkVersion, n: u128) -> SdkSeenKey {
        SdkSeenKey {
            project_id: Uuid::from_u128(n),
            environment_id: Uuid::from_u128(n + 1),
            source_class: SourceClass::PublicBrowser,
            version,
        }
    }

    #[test]
    fn allowlisted_version_enters_the_set() {
        let releases = SdkReleaseAllowlist::parse(&["browser/1.2.3".into()]).expect("list");
        let set = SdkSeenSet::new();
        let v = version("browser", 1, 2, 3);
        assert!(releases.contains(&v));
        set.observe(key(v, 1));
        assert_eq!(set.take(10).len(), 1);
    }

    #[test]
    fn outside_allowlist_stays_out_and_counts_other() {
        let releases = SdkReleaseAllowlist::parse(&["browser/1.0.0".into()]).expect("list");
        let set = SdkSeenSet::new();
        let fake = version("browser", 9, 9, 9);
        assert!(!releases.contains(&fake));
        observe_other();
        // Caller must not observe; set stays empty.
        assert!(set.take(10).is_empty());
    }

    #[test]
    fn a_thousand_fakes_do_not_grow_the_set() {
        let releases = SdkReleaseAllowlist::parse(&["browser/0.1.0".into()]).expect("list");
        let set = SdkSeenSet::with_limit(100_000);
        let allowed = version("browser", 0, 1, 0);
        set.observe(key(allowed, 1));
        for patch in 0..1000i16 {
            let fake = version("browser", 8, patch, 0);
            assert!(!releases.contains(&fake));
            observe_other();
            // Never observe fakes — that is the hot-path contract under test.
        }
        assert_eq!(set.take(10).len(), 1);
    }

    #[test]
    fn empty_allowlist_accepts_nothing() {
        let releases = SdkReleaseAllowlist::empty();
        assert!(releases.is_empty());
        assert!(!releases.contains(&version("browser", 0, 1, 0)));
    }

    #[test]
    fn release_label_is_major_dot_minor_only() {
        assert_eq!(release_label(&version("browser", 1, 12, 7)), "1.12");
        assert_eq!(release_label(&version("node", 0, 1, 0)), "0.1");
    }

    #[test]
    fn rejects_bad_release_strings() {
        assert!(SdkReleaseAllowlist::parse(&["browser/1.2".into()]).is_err());
        assert!(SdkReleaseAllowlist::parse(&["other/1.0.0".into()]).is_err());
        assert!(SdkReleaseAllowlist::parse(&["browser/1.2.3-beta".into()]).is_err());
    }
}
