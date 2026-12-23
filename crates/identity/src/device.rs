//! Persist only a coarse family and OS; raw User-Agent is discarded after parsing.
use secrecy::{ExposeSecret, SecretString};
#[derive(Debug, thiserror::Error)]
#[error("invalid_user_agent_rules")]
pub struct DeviceError;
pub struct DeviceLabels {
    browser: ua_parser::user_agent::Extractor<'static>,
    os: ua_parser::os::Extractor<'static>,
}
impl std::fmt::Debug for DeviceLabels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceLabels(pinned_uap_rules)")
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceLabel(String);
impl std::fmt::Debug for DeviceLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceLabel([redacted])")
    }
}
impl DeviceLabel {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl DeviceLabels {
    pub fn new() -> Result<Self, DeviceError> {
        let rules: ua_parser::Regexes<'static> =
            serde_json::from_str(include_str!("../data/ua-regexes.json"))
                .map_err(|_| DeviceError)?;
        let browser = rules
            .user_agent_parsers
            .into_iter()
            .try_fold(ua_parser::user_agent::Builder::new(), |b, p| b.push(p))
            .map_err(|_| DeviceError)?
            .build()
            .map_err(|_| DeviceError)?;
        let os = rules
            .os_parsers
            .into_iter()
            .try_fold(ua_parser::os::Builder::new(), |b, p| b.push(p))
            .map_err(|_| DeviceError)?
            .build()
            .map_err(|_| DeviceError)?;
        Ok(Self { browser, os })
    }
    pub fn parse(&self, raw: &SecretString) -> DeviceLabel {
        let raw = raw.expose_secret();
        let end = raw
            .char_indices()
            .map(|(index, _)| index)
            .take_while(|index| *index <= 512)
            .last()
            .unwrap_or(0);
        let raw = if raw.len() > 512 { &raw[..end] } else { raw };
        let browser = self
            .browser
            .extract(raw)
            .map(|v| canonical(&v.family, BROWSERS))
            .unwrap_or("Unknown");
        let os = if raw.contains("HbbTV/") {
            "HbbTV"
        } else {
            self.os
                .extract(raw)
                .map(|v| {
                    if v.os == "Mac OS X" {
                        "macOS"
                    } else {
                        canonical(&v.os, OPERATING_SYSTEMS)
                    }
                })
                .unwrap_or("Unknown")
        };
        DeviceLabel(format!("{browser} · {os}"))
    }
}
// uap rules include generic captures (notably HbbTV manufacturers). Only these
// fixed labels may cross the persistence boundary; captured source text cannot.
const BROWSERS: &[&str] = &[
    "Firefox",
    "Firefox Mobile",
    "Firefox iOS",
    "Chrome",
    "Chrome Mobile",
    "Chrome Mobile iOS",
    "Safari",
    "Mobile Safari",
    "Mobile Safari UI/WKWebView",
    "Edge",
    "Edge Mobile",
    "Opera",
    "Opera Mobile",
    "Opera Mini",
    "Samsung Internet",
    "IE",
    "IE Mobile",
    "Chromium",
    "Vivaldi",
    "Brave",
    "DuckDuckGo",
    "Yandex Browser",
    "curl",
    "Wget",
    "Python Requests",
    "Spider",
];
const OPERATING_SYSTEMS: &[&str] = &[
    "Windows",
    "Windows Phone",
    "macOS",
    "iOS",
    "Android",
    "Linux",
    "Chrome OS",
    "Chromium OS",
    "Ubuntu",
    "Debian",
    "Fedora",
    "FreeBSD",
    "OpenBSD",
    "NetBSD",
    "HarmonyOS",
    "Tizen",
    "HbbTV",
];
fn canonical(value: &str, supported: &'static [&'static str]) -> &'static str {
    supported
        .iter()
        .copied()
        .find(|label| *label == value)
        .unwrap_or("Unknown")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn privacy_canaries_do_not_enter_persisted_labels() {
        let parser = DeviceLabels::new().expect("rules");
        for (raw, canary) in [
            (
                "Mozilla/5.0 Firefox/132.0 jane.doe+tag@example.co.uk",
                "jane.doe",
            ),
            ("Mozilla/5.0 Firefox/132.0 203.0.113.42", "203.0.113.42"),
            (
                "Mozilla/5.0 Firefox/132.0 opaque-session-canary",
                "opaque-session-canary",
            ),
            (
                "HbbTV/1.1.1 (; OpaquePrivacyCanary; 2019)",
                "OpaquePrivacyCanary",
            ),
        ] {
            let label = parser.parse(&SecretString::from(raw));
            assert!(
                !label.as_str().contains(canary),
                "persisted private UA component"
            );
        }
    }
    #[test]
    fn label_discards_versions_and_raw_ua() {
        let parser = DeviceLabels::new().expect("rules");
        let ua = SecretString::from(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:132.0) Gecko/20100101 Firefox/132.0",
        );
        let label = parser.parse(&ua);
        assert_eq!(label.as_str(), "Firefox · macOS");
        assert!(!format!("{label:?}").contains("Firefox"));
        assert_eq!(parser.parse(&"".into()).as_str(), "Unknown · Unknown");
    }
}
