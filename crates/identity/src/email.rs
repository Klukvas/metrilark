//! The three email forms from ADR-0003 §17. All lengths are SMTP octets.
use idna::uts46::{AsciiDenyList, DnsLength, Hyphens, Uts46};
use secrecy::{ExposeSecret, SecretString};
use std::fmt;
use unicode_security::{MixedScript, RestrictionLevel, RestrictionLevelDetection};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EmailError {
    #[error("email_invalid")]
    Invalid,
    #[error("email_unsupported")]
    Unsupported,
}
#[derive(Clone)]
pub struct EmailForms {
    raw: SecretString,
    canonical: SecretString,
    limit: SecretString,
}
impl fmt::Debug for EmailForms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EmailForms([redacted])")
    }
}
impl EmailForms {
    pub fn parse(input: &str) -> Result<Self, EmailError> {
        let input = input.trim_matches(char::is_whitespace);
        if input.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(EmailError::Invalid);
        }
        let (local, domain) = input.split_once('@').ok_or(EmailError::Invalid)?;
        if domain.contains('@') || local.is_empty() || local.len() > 64 || domain.is_empty() {
            return Err(EmailError::Invalid);
        }
        if !local.is_ascii() {
            return Err(EmailError::Unsupported);
        }
        if local.starts_with('.')
            || local.ends_with('.')
            || local.contains("..")
            || !local
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b))
        {
            return Err(EmailError::Unsupported);
        }
        let domain = Uts46::new()
            .to_ascii(
                domain.as_bytes(),
                AsciiDenyList::STD3,
                Hyphens::Check,
                DnsLength::Verify,
            )
            .map_err(|_| EmailError::Invalid)?
            .to_ascii_lowercase();
        if !domain.contains('.')
            || domain.ends_with('.')
            || domain.starts_with('[')
            || domain.parse::<std::net::IpAddr>().is_ok()
        {
            return Err(EmailError::Invalid);
        }
        let raw = format!("{local}@{domain}");
        if raw.len() > 254 {
            return Err(EmailError::Invalid);
        }
        let canonical = raw.to_ascii_lowercase();
        let local_lower = local.to_ascii_lowercase();
        let budget_local = local_lower.split('+').next().ok_or(EmailError::Invalid)?;
        let limit = if domain == "gmail.com" || domain == "googlemail.com" {
            format!("{}@gmail.com", budget_local.replace('.', ""))
        } else {
            format!("{budget_local}@{domain}")
        };
        Ok(Self {
            raw: raw.into(),
            canonical: canonical.into(),
            limit: limit.into(),
        })
    }
    pub fn raw(&self) -> &str {
        self.raw.expose_secret()
    }
    pub fn canonical(&self) -> &str {
        self.canonical.expose_secret()
    }
    pub fn limit(&self) -> &str {
        self.limit.expose_secret()
    }
}

/// Presentation form for a validated delivery address (ADR-0003 §17).
/// Check the whole U-label domain, including its TLD, never the local part.
/// DNS separators are syntax, not identifier characters for UTS-39 §5.2.
/// Invalid IDNA or unsafe script combinations retain the delivery A-label.
pub fn email_display(email: &str) -> String {
    let Some((local, domain)) = email.rsplit_once('@') else {
        return email.to_owned();
    };
    let (unicode, result) = idna::domain_to_unicode(domain);
    let identifier = unicode.replace(['.', '-'], "");
    if result.is_ok()
        && (unicode.as_str().is_single_script()
            || identifier
                .as_str()
                .check_restriction_level(RestrictionLevel::HighlyRestrictive))
    {
        format!("{local}@{unicode}")
    } else {
        email.to_owned()
    }
}
