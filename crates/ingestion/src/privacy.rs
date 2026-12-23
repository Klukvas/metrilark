//! Stateless cleaning and project settings applied after deduplication.
use crate::{Rejection, pii};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;

pub const PARAMS: [&str; 6] = [
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_term",
    "utm_content",
    "ref",
];
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanUrl {
    pub host: Option<String>,
    pub path: String,
    pub utm_source: Option<String>,
    pub utm_medium: Option<String>,
    pub utm_campaign: Option<String>,
    pub utm_term: Option<String>,
    pub utm_content: Option<String>,
    pub r#ref: Option<String>,
}
impl std::fmt::Debug for CleanUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CleanUrl([redacted])")
    }
}
impl CleanUrl {
    pub fn canonical(&self) -> String {
        let base = self.host.as_ref().map_or_else(
            || self.path.clone(),
            |host| format!("https://{host}{}", self.path),
        );
        let values = [
            &self.utm_source,
            &self.utm_medium,
            &self.utm_campaign,
            &self.utm_term,
            &self.utm_content,
            &self.r#ref,
        ];
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                PARAMS
                    .into_iter()
                    .zip(values)
                    .filter_map(|(key, value)| value.as_ref().map(|v| (key, v))),
            )
            .finish();
        if query.is_empty() {
            base
        } else {
            format!("{base}?{query}")
        }
    }
}
fn parse(raw: &str) -> Result<(Url, bool), Rejection> {
    let trimmed = raw.trim_matches(|c: char| c <= ' ');
    let is_path = trimmed.starts_with('/');
    let input = if is_path {
        format!("https://base.invalid{trimmed}")
    } else {
        trimmed.to_owned()
    };
    let url = Url::parse(&input).map_err(|_| Rejection::invalid())?;
    if url.cannot_be_a_base() {
        return Err(Rejection::fields("/url", ["opaque_url"]));
    }
    Ok((url, is_path))
}
pub fn clean_url(raw: &str) -> Result<CleanUrl, Rejection> {
    let (url, is_path) = parse(raw)?;
    let host = if !is_path && matches!(url.scheme(), "http" | "https") {
        url.host_str()
            .map(|host| host.trim_end_matches('.'))
            .filter(|host| !host.is_empty())
            .map(|host| {
                // Removing dots can expose an IPv4 spelling the first parse kept as a domain.
                url::Host::parse(host)
                    .map(|host| host.to_string())
                    .map_err(|_| Rejection::invalid())
            })
            .transpose()?
    } else {
        None
    };
    let values: Vec<Option<String>> = PARAMS
        .iter()
        .map(|key| {
            url.query_pairs()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| {
                    if value.is_empty() || value.len() > 128 {
                        None
                    } else if pii::is_pii(&value) {
                        Some("[redacted]".into())
                    } else {
                        Some(value.into_owned())
                    }
                })
        })
        .collect();
    Ok(CleanUrl {
        host,
        path: clean_path(&url.path().replace('^', "%5E")),
        utm_source: values[0].clone(),
        utm_medium: values[1].clone(),
        utm_campaign: values[2].clone(),
        utm_term: values[3].clone(),
        utm_content: values[4].clone(),
        r#ref: values[5].clone(),
    })
}
pub(crate) fn percent_bytes(value: &str) -> Vec<u8> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let pair = (bytes[index + 1] as char)
                .to_digit(16)
                .zip((bytes[index + 2] as char).to_digit(16));
            if let Some((high, low)) = pair {
                output.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    output
}
fn repair_percent(value: &str) -> String {
    value
        .char_indices()
        .map(|(index, character)| {
            if character == '%'
                && !value
                    .as_bytes()
                    .get(index + 1..index + 3)
                    .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
            {
                "%25".into()
            } else {
                character.to_string()
            }
        })
        .collect()
}
fn normalize_percent(value: &str) -> String {
    static PERCENT: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
        std::sync::LazyLock::new(|| regex::Regex::new("%[0-9a-fA-F]{2}"));
    let repaired = repair_percent(value);
    let Ok(regex) = PERCENT.as_ref() else {
        return repaired;
    };
    regex
        .replace_all(&repaired, |capture: &regex::Captures<'_>| {
            let byte = percent_bytes(&capture[0])[0];
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                capture[0].to_ascii_uppercase()
            }
        })
        .into_owned()
}
fn segments(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(normalize_percent)
        .collect()
}
fn replace_segment(segment: &str) -> String {
    match segment_rule(segment) {
        Some("path_identifier") => ":id".into(),
        Some(_) => ":redacted".into(),
        None => segment.into(),
    }
}
pub(crate) fn segment_rule(segment: &str) -> Option<&'static str> {
    let decoded = String::from_utf8_lossy(&percent_bytes(segment)).into_owned();
    let bytes = decoded.as_bytes();
    let digit = bytes.iter().any(u8::is_ascii_digit);
    let alpha = bytes.iter().any(u8::is_ascii_alphabetic);
    let ulid = bytes.len() == 26
        && bytes
            .iter()
            .all(|byte| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&byte.to_ascii_lowercase()));
    let identifier = decoded.starts_with('@')
        || (bytes.len() >= 5 && bytes.iter().all(u8::is_ascii_digit))
        || ulid
        || (bytes.len() >= 16 && digit && alpha && bytes.iter().all(u8::is_ascii_alphanumeric))
        || (bytes.len() >= 16
            && digit
            && bytes.iter().any(u8::is_ascii_uppercase)
            && bytes.iter().any(u8::is_ascii_lowercase)
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(b)));
    pii::redaction_rule(&decoded).or_else(|| identifier.then_some("path_identifier"))
}

pub fn clean_path(path: &str) -> String {
    // Special schemes consumed backslash separators during parsing; protect those left over.
    let protected = path.replace('\\', "%5C");
    let parts: Vec<_> = segments(&protected)
        .iter()
        .map(|s| replace_segment(s))
        .collect();
    let full = format!("/{}", parts.join("/"));
    if full.len() <= 512 {
        return full;
    }
    let keep = parts
        .iter()
        .scan(11, |length, part| {
            *length += part.len() + 1;
            Some(*length)
        })
        .take_while(|length| *length <= 512)
        .count();
    format!(
        "{}/:truncated",
        if keep == 0 {
            String::new()
        } else {
            format!("/{}", parts[..keep].join("/"))
        }
    )
}
pub fn referrer(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let host = url.host_str()?;
    if url.scheme() == "android-app" {
        return (!host.is_empty()).then(|| host.to_owned());
    }
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    let result = lower.strip_prefix("www.").unwrap_or(&lower);
    (!result.is_empty()).then(|| result.to_owned())
}
/// Normalize a raw hostname by referrer step 3, removing exactly one www label.
/// Project-domain validation remains the responsibility of settings persistence.
pub fn normalize_hostname(host: &str) -> Option<String> {
    referrer(&format!("https://{host}/"))
}
/// Both the host and saved project domains must already be canonical.
pub fn within_domains(host: &str, domains: &[String]) -> bool {
    domains.iter().any(|domain| {
        host == domain
            || (!is_ip_host(host) && !is_ip_host(domain) && host.ends_with(&format!(".{domain}")))
    })
}
fn is_ip_host(host: &str) -> bool {
    host.trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok()
}
pub fn internal_referrer(host: Option<&str>, domains: &[String]) -> Option<String> {
    host.filter(|host| !within_domains(host, domains))
        .map(str::to_owned)
}
pub fn referrer_source(host: Option<&str>, is_package: bool) -> Option<String> {
    let host = host?;
    let table: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/referrer-sources.json"
    ))
    .ok()?;
    let entries = table["sources"].as_array()?;
    let key = if is_package { "android_apps" } else { "hosts" };
    let found = entries
        .iter()
        .flat_map(|entry| {
            entry[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(move |value| value.as_str().map(|name| (name, &entry["name"])))
        })
        .filter(|(name, _)| host == *name || (!is_package && host.ends_with(&format!(".{name}"))))
        .max_by_key(|(name, _)| name.len());
    Some(
        found
            .and_then(|(_, value)| value.as_str())
            .unwrap_or(host)
            .into(),
    )
}
pub fn apply_templates(path: &str, templates: &[String]) -> String {
    templates
        .iter()
        .find_map(|template| match_template(path, template))
        .unwrap_or_else(|| path.into())
}
fn match_template(path: &str, template: &str) -> Option<String> {
    let actual = segments(path);
    let pattern = segments(template);
    let wildcard = pattern.last().is_some_and(|last| last == "*");
    let fixed = if wildcard {
        &pattern[..pattern.len() - 1]
    } else {
        &pattern[..]
    };
    if actual.len() < fixed.len() || (!wildcard && actual.len() != fixed.len()) {
        return None;
    }
    if fixed
        .iter()
        .zip(&actual)
        .any(|(want, have)| !want.starts_with(':') && !want.eq_ignore_ascii_case(have))
    {
        return None;
    }
    Some(format!(
        "/{}",
        actual
            .iter()
            .enumerate()
            .map(|(index, segment)| fixed
                .get(index)
                .filter(|want| want.starts_with(':'))
                .unwrap_or(segment)
                .as_str())
            .collect::<Vec<_>>()
            .join("/")
    ))
}
#[derive(Clone, Serialize, PartialEq)]
pub struct StageOne {
    pub url: Option<CleanUrl>,
    pub referrer_host: Option<String>,
    pub properties: Map<String, Value>,
    pub business_key: Option<String>,
}
pub fn stage_one(event: &crate::validation::Event) -> Result<StageOne, Rejection> {
    Ok(StageOne {
        url: event.url.as_deref().map(clean_url).transpose()?,
        referrer_host: event.referrer.as_deref().and_then(referrer),
        properties: pii::clean_properties(&event.properties),
        business_key: event.business_key.clone(),
    })
}
impl std::fmt::Debug for StageOne {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StageOne([redacted])")
    }
}
#[derive(Clone, Default)]
pub struct ProjectSettings {
    pub production: bool,
    pub hostname_filter: bool,
    /// Canonical domains from settings persistence; never normalize them again.
    pub project_domains: Vec<String>,
    pub path_templates: Vec<String>,
    pub blocked_event_names: Vec<String>,
    pub property_denylist: Vec<String>,
    pub property_allowlist: Option<Vec<String>>,
    /// Keys the owner deleted (ADR-0007 пп. 4, 9). They stay refused for good,
    /// whatever the current property policy or allowlist says.
    pub deleted_property_keys: Vec<String>,
}
impl std::fmt::Debug for ProjectSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProjectSettings([redacted])")
    }
}
/// Step 2 filters apply before tags and dedup lookup; settings do not enter tags.
pub fn check_project(
    event_name: &str,
    stage1: &StageOne,
    origin: Option<&str>,
    source: crate::SourceClass,
    settings: &ProjectSettings,
) -> Result<(), Rejection> {
    if settings.hostname_filter
        && settings.production
        && source == crate::SourceClass::PublicBrowser
        && !settings.project_domains.is_empty()
    {
        let origin = origin
            .filter(|origin| *origin != "null")
            .map(clean_url)
            .transpose()?;
        let hosts = [
            stage1.url.as_ref().and_then(|url| url.host.as_deref()),
            origin.as_ref().and_then(|url| url.host.as_deref()),
        ];
        if !hosts.into_iter().flatten().all(|host| {
            normalize_hostname(host)
                .is_some_and(|host| within_domains(&host, &settings.project_domains))
        }) {
            return Err(Rejection::new(400, "hostname_not_allowed"));
        }
    }
    if settings
        .blocked_event_names
        .iter()
        .any(|name| name == event_name)
    {
        return Err(Rejection::new(400, "event_name_blocked"));
    }
    Ok(())
}
/// Step 7, after both durable dedup lookups and time validation.
pub fn stage_two(stage1: &StageOne, settings: &ProjectSettings) -> StageOne {
    StageOne {
        url: stage1.url.as_ref().map(|url| CleanUrl {
            path: apply_templates(&url.path, &settings.path_templates),
            ..url.clone()
        }),
        referrer_host: internal_referrer(
            stage1.referrer_host.as_deref(),
            &settings.project_domains,
        ),
        properties: stage1
            .properties
            .iter()
            .filter(|(key, _)| {
                !settings.deleted_property_keys.contains(key)
                    && !settings.property_denylist.contains(key)
                    && settings
                        .property_allowlist
                        .as_ref()
                        .is_none_or(|allowlist| allowlist.contains(key))
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        business_key: stage1.business_key.clone(),
    }
}

#[cfg(test)]
mod deleted_key_tests {
    use super::{ProjectSettings, StageOne, stage_two};
    use serde_json::{Map, json};

    fn cleaned(settings: &ProjectSettings) -> Vec<String> {
        let properties: Map<_, _> = [("plan", json!("pro")), ("tier", json!("gold"))]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
        let stage1 = StageOne {
            url: None,
            referrer_host: None,
            properties,
            business_key: None,
        };
        stage_two(&stage1, settings)
            .properties
            .keys()
            .cloned()
            .collect()
    }

    #[test]
    fn a_deleted_property_key_is_dropped_under_every_policy() {
        let deleted = vec!["plan".to_owned()];
        let open = ProjectSettings {
            deleted_property_keys: deleted.clone(),
            ..ProjectSettings::default()
        };
        assert_eq!(cleaned(&open), ["tier"]);
        // An allowlist that still names the key does not bring it back.
        let allowlisted = ProjectSettings {
            deleted_property_keys: deleted,
            property_allowlist: Some(vec!["plan".to_owned(), "tier".to_owned()]),
            ..ProjectSettings::default()
        };
        assert_eq!(cleaned(&allowlisted), ["tier"]);
        assert_eq!(cleaned(&ProjectSettings::default()), ["plan", "tier"]);
    }
}
