//! Pure input rules of project control. No submitted values appear in failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validation {
    pub path: String,
    pub code: &'static str,
}
impl Validation {
    fn new(path: impl Into<String>, code: &'static str) -> Self {
        Self {
            path: path.into(),
            code,
        }
    }
}
#[derive(Debug, Clone, Default)]
pub struct ProjectInput {
    pub name: String,
    pub timezone: String,
    pub domains: Vec<String>,
}
#[derive(Debug, Clone, Default)]
pub struct SettingsPatch {
    pub domains: Option<Vec<String>>,
    pub path_templates: Option<Vec<String>>,
    pub property_policy: Option<String>,
    pub property_denylist: Option<Vec<String>>,
    pub property_allowlist: Option<Vec<String>>,
    pub blocked_event_names: Option<Vec<String>>,
}
impl ProjectInput {
    pub fn validated(&self) -> Result<Self, Validation> {
        validate_name(&self.name)?;
        Ok(Self {
            name: self.name.clone(),
            timezone: canonical_timezone(&self.timezone)?.to_owned(),
            domains: domains(&self.domains)?,
        })
    }
}
impl SettingsPatch {
    pub fn validated(&self) -> Result<Self, Validation> {
        if self.domains.is_none()
            && self.path_templates.is_none()
            && self.property_policy.is_none()
            && self.property_denylist.is_none()
            && self.property_allowlist.is_none()
            && self.blocked_event_names.is_none()
        {
            return Err(Validation::new("/", "required"));
        }
        if self
            .property_policy
            .as_deref()
            .is_some_and(|v| v != "open" && v != "allowlist")
        {
            return Err(Validation::new("/property_policy", "invalid_format"));
        }
        let templates = self
            .path_templates
            .as_ref()
            .map(|values| {
                if values.len() > 50 {
                    return Err(Validation::new("/path_templates", "too_long"));
                }
                values
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        template(v)
                            .map_err(|code| Validation::new(format!("/path_templates/{i}"), code))
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        validate_keys(self.property_denylist.as_deref(), 200, "property_denylist")?;
        validate_keys(
            self.property_allowlist.as_deref(),
            100,
            "property_allowlist",
        )?;
        validate_event_names(self.blocked_event_names.as_deref())?;
        Ok(Self {
            domains: self.domains.as_ref().map(|v| domains(v)).transpose()?,
            path_templates: templates,
            ..self.clone()
        })
    }
}
pub fn validate_project_patch(
    name: Option<&str>,
    timezone: Option<&str>,
    has_goal: bool,
    _nonnull_goal: bool,
) -> Result<(), Validation> {
    // Existence / same-project / trusted_server for primary_goal_id are checked
    // in the storage transaction (3-05 S2). Pure layer only validates fields present.
    crate::goal::validate_project_patch_fields(name, timezone, has_goal)
}
fn validate_name(name: &str) -> Result<(), Validation> {
    if !(1..=100).contains(&name.chars().count()) {
        return Err(Validation::new("/name", "invalid_format"));
    }
    Ok(())
}
pub fn canonical_timezone(raw: &str) -> Result<&'static str, Validation> {
    include_str!("../../../config/timezones.allow")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next()? == raw).then(|| fields.next()).flatten()
        })
        .ok_or_else(|| Validation::new("/timezone", "timezone_unsupported"))
}
fn validate_keys(values: Option<&[String]>, limit: usize, path: &str) -> Result<(), Validation> {
    if let Some(values) = values {
        if values.len() > limit {
            return Err(Validation::new(format!("/{path}"), "too_long"));
        }
        for (i, value) in values.iter().enumerate() {
            let bytes = value.as_bytes();
            if !(1..=64).contains(&bytes.len())
                || !bytes[0].is_ascii_lowercase()
                || !bytes
                    .iter()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
            {
                return Err(Validation::new(format!("/{path}/{i}"), "invalid_format"));
            }
        }
    }
    Ok(())
}

fn validate_event_names(values: Option<&[String]>) -> Result<(), Validation> {
    let Some(values) = values else {
        return Ok(());
    };
    if values.len() > 200 {
        return Err(Validation::new("/blocked_event_names", "too_long"));
    }
    for (i, value) in values.iter().enumerate() {
        if !crate::event_name::event_name_ok(value) {
            return Err(Validation::new(
                format!("/blocked_event_names/{i}"),
                "invalid_format",
            ));
        }
    }
    Ok(())
}
fn domains(values: &[String]) -> Result<Vec<String>, Validation> {
    if values.len() > 20 {
        return Err(Validation::new("/domains", "too_long"));
    }
    let normalized = values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            crate::domain::normalize(value)
                .map_err(|code| Validation::new(format!("/domains/{i}"), code))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut unique = Vec::with_capacity(normalized.len());
    for domain in normalized {
        if !unique.contains(&domain) {
            unique.push(domain);
        }
    }
    Ok(unique)
}

/// Normalize the path representation while preserving placeholder semantics.
fn template(raw: &str) -> Result<String, &'static str> {
    if !raw.starts_with('/')
        || raw.chars().count() > 512
        || raw
            .bytes()
            .any(|b| b.is_ascii_control() || matches!(b, b'?' | b'#' | b'\\'))
    {
        return Err("invalid_format");
    }
    let mut encoded = String::new();
    let bytes = raw.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            let hex =
                std::str::from_utf8(&bytes[index + 1..index + 3]).map_err(|_| "invalid_format")?;
            let byte = u8::from_str_radix(hex, 16).map_err(|_| "invalid_format")?;
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                encoded.push(char::from(byte));
            } else {
                encoded.push_str(&format!("%{byte:02X}"));
            }
            index += 3;
        } else {
            let character = raw[index..].chars().next().ok_or("invalid_format")?;
            if character.is_ascii()
                && !matches!(character, ' ' | '"' | '<' | '>' | '^' | '`' | '{' | '}')
            {
                encoded.push(character);
            } else {
                for byte in character.to_string().bytes() {
                    encoded.push_str(&format!("%{byte:02X}"));
                }
            }
            index += character.len_utf8();
        }
    }
    // WHATWG resolves dots while empty segments still exist. For example,
    // /a//../b removes the empty segment, then slash collapse gives /a/b.
    let mut resolved = Vec::new();
    for segment in encoded.split('/').skip(1) {
        match segment {
            ".." => {
                resolved.pop();
            }
            "." => {}
            _ => resolved.push(segment),
        }
    }
    let parts: Vec<_> = resolved
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    for (index, part) in parts.iter().enumerate() {
        if *part == "*" {
            if index + 1 != parts.len() {
                return Err("invalid_format");
            }
        } else if let Some(name) = part.strip_prefix(':') {
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err("invalid_format");
            }
        } else if part.contains('*') || part.contains(':') {
            return Err("invalid_format");
        }
    }
    let normalized = format!("/{}", parts.join("/"));
    if normalized.len() > 512 {
        return Err("too_long");
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aliases_and_rejected_zones() {
        assert_eq!(canonical_timezone("Europe/Kiev"), Ok("Europe/Kyiv"));
        assert_eq!(canonical_timezone("UTC"), Ok("Etc/UTC"));
        for zone in ["CET", "EET", "MET", "WET", "unknown"] {
            assert_eq!(
                canonical_timezone(zone).expect_err("unsupported").code,
                "timezone_unsupported"
            );
        }
    }
    #[test]
    fn templates_resolve_dots_before_collapsing_slashes() {
        for (raw, normalized) in [
            ("/a/../users/:id", "/users/:id"),
            ("/a/./b/../c", "/a/c"),
            ("/a/%2e%2E/b", "/b"),
            ("/a//../b", "/a/b"),
        ] {
            assert_eq!(template(raw), Ok(normalized.into()));
        }
    }

    #[test]
    fn templates_encode_whatwg_path_characters() {
        assert_eq!(
            template("/hello world/:id"),
            Ok("/hello%20world/:id".into())
        );
        assert_eq!(
            template("/\"<>^`{}/:id"),
            Ok("/%22%3C%3E%5E%60%7B%7D/:id".into())
        );
        assert_eq!(template("/docs/*"), Ok("/docs/*".into()));
    }

    #[test]
    fn template_input_limit_counts_characters_before_normalization() {
        let input = format!("{}{}", "/".repeat(400), "é".repeat(60));
        let normalized = template(&input).expect("460 characters fit after normalization");
        assert_eq!(normalized, format!("/{}", "%C3%A9".repeat(60)));
        assert_eq!(normalized.len(), 361);
    }

    #[test]
    fn templates_and_property_keys() {
        assert_eq!(template("//users//:id/"), Ok("/users/:id".into()));
        assert_eq!(template("/d/%7e/*"), Ok("/d/~/*".into()));
        assert!(template("/a/*/b").is_err());
        assert_eq!(template(&format!("/{}", "я".repeat(100))), Err("too_long"));
        assert_eq!(template("/path/%zz"), Ok("/path/%zz".into()));
        assert!(validate_keys(Some(&["user__id".into()]), 100, "property_allowlist").is_ok());
        assert!(validate_keys(Some(&["User".into()]), 100, "property_allowlist").is_err());
    }
}
