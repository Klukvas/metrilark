//! Invoke only after admission rate limits. Raw UA is never retained in output.
use crate::{Rejection, visitor::truncate_utf8};
use serde::Serialize;

pub struct UaParser {
    extractor: &'static ua_parser::Extractor<'static>,
}
impl std::fmt::Debug for UaParser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UaParser")
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceType {
    Desktop,
    Mobile,
    Tablet,
    Bot,
    #[default]
    Unknown,
}
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct ParsedUa {
    pub browser_family: Option<String>,
    pub browser_major: Option<String>,
    pub os_family: Option<String>,
    pub os_major: Option<String>,
    pub device_type: DeviceType,
}
impl std::fmt::Debug for ParsedUa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ParsedUa([redacted])")
    }
}
impl UaParser {
    pub fn new() -> Result<Self, Rejection> {
        static EXTRACTOR: std::sync::OnceLock<Result<ua_parser::Extractor<'static>, Rejection>> =
            std::sync::OnceLock::new();
        let extractor = EXTRACTOR.get_or_init(|| {
            let regexes: ua_parser::Regexes<'static> =
                serde_saphyr::from_str(include_str!("../../../vendor/uap-core/regexes.yaml"))
                    .map_err(|_| Rejection::invalid())?;
            ua_parser::Extractor::try_from(regexes).map_err(|_| Rejection::invalid())
        });
        Ok(Self {
            extractor: extractor.as_ref().map_err(Clone::clone)?,
        })
    }
    pub fn parse(&self, raw: Option<&str>) -> ParsedUa {
        let ua = truncate_utf8(raw.unwrap_or(""), 512);
        let (browser, os, device) = self.extractor.extract(ua);
        let family = browser.as_ref().map(|value| value.family.to_string());
        let device_family = device
            .as_ref()
            .map(|value| value.device.to_ascii_lowercase())
            .unwrap_or_default();
        let device_type = classify(ua, family.as_deref(), &device_family);
        ParsedUa {
            browser_family: family,
            browser_major: browser.and_then(|value| value.major.map(|v| v.to_string())),
            os_family: os.as_ref().map(|value| value.os.to_string()),
            os_major: os.and_then(|value| value.major.map(|v| v.to_string())),
            device_type,
        }
    }
}
fn classify(ua: &str, browser: Option<&str>, device: &str) -> DeviceType {
    let lower = ua.to_ascii_lowercase();
    // uap-core names monitoring robots by family (NewRelicPingerBot, RackspaceBot)
    // without a Spider device; the raw UA is not searched for "bot" because
    // that also hits phone models such as CUBOT.
    if device == "spider"
        || browser.is_some_and(|name| name.to_ascii_lowercase().ends_with("bot"))
        || [
            "googlebot",
            "bingbot",
            "yandexbot",
            "baiduspider",
            "duckduckbot",
        ]
        .iter()
        .any(|part| lower.contains(part))
    {
        return DeviceType::Bot;
    }
    if lower.contains("ipad")
        || lower.contains("tablet")
        || (lower.contains("android") && !lower.contains("mobile"))
    {
        return DeviceType::Tablet;
    }
    if ["mobile", "iphone", "ipod", "windows phone"]
        .iter()
        .any(|part| lower.contains(part))
    {
        return DeviceType::Mobile;
    }
    if ["windows nt", "macintosh", "x11", "cros"]
        .iter()
        .any(|part| lower.contains(part))
    {
        return DeviceType::Desktop;
    }
    DeviceType::Unknown
}
