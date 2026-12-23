//! Project domain normalization and canonical hostname matching for ingestion.
use idna::uts46::{AsciiDenyList, DnsLength, Hyphens, Uts46};
use publicsuffix::{List, Psl};
use std::{net::IpAddr, net::Ipv4Addr, sync::LazyLock};

const PSL_DATA: &str = include_str!("../data/public_suffix_list.dat");
static PSL: LazyLock<List> = LazyLock::new(|| {
    PSL_DATA
        .parse()
        .expect("the embedded upstream public suffix list must be valid")
});

/// Normalize a bare project hostname to lower-case ACE, or return a value-free code.
pub fn normalize(raw: &str) -> Result<String, &'static str> {
    // Verify disallows a DNS root dot. Remove exactly one root separator before
    // applying the same strict profile as identity email domains; UTS #46 maps
    // these three Unicode separators to the ASCII dot as well.
    let raw = raw
        .strip_suffix(['.', '\u{3002}', '\u{ff0e}', '\u{ff61}'])
        .unwrap_or(raw);
    let ascii = Uts46::new()
        .to_ascii(
            raw.as_bytes(),
            AsciiDenyList::STD3,
            Hyphens::Check,
            DnsLength::Verify,
        )
        .map_err(|_| "invalid_format")?
        .to_ascii_lowercase();
    let hostname = ascii.strip_prefix("www.").unwrap_or(&ascii);
    if hostname.is_empty() || hostname.split('.').any(str::is_empty) {
        return Err("invalid_format");
    }
    if hostname
        .rsplit('.')
        .next()
        .is_some_and(|label| label.bytes().all(|byte| byte.is_ascii_digit()))
    {
        // Rust's IPv4 parser accepts only canonical, four-part decimal notation.
        return hostname
            .parse::<Ipv4Addr>()
            .map(|address| address.to_string())
            .map_err(|_| "invalid_format");
    }
    if is_public_suffix(hostname) {
        return Err("domain_public_suffix");
    }
    if !hostname.contains('.') {
        return Err("domain_single_label");
    }
    Ok(hostname.to_owned())
}

fn is_public_suffix(hostname: &str) -> bool {
    // With publicsuffix's optional IDNA feature disabled, the unmodified PSL is
    // indexed by Unicode. The hostname has already passed strict UTS #46 above.
    let (unicode, _) = idna::domain_to_unicode(hostname);
    PSL.suffix(unicode.as_bytes())
        .is_some_and(|suffix| suffix.typ().is_some() && suffix.as_bytes() == unicode.as_bytes())
}

/// Match canonical hostnames by equality or a dot-separated subdomain boundary.
///
/// Both arguments must already be normalized; callers must exclude non-hostname
/// referrers (for example, Android application package names). IPs match exactly.
pub fn hostname_matches(hostname: &str, project_domain: &str) -> bool {
    if hostname == project_domain {
        return true;
    }
    if hostname.parse::<IpAddr>().is_ok() || project_domain.parse::<IpAddr>().is_ok() {
        return false;
    }
    hostname
        .strip_suffix(project_domain)
        .is_some_and(|prefix| prefix.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_psl_has_upstream_metadata_and_both_sections() {
        let header = PSL_DATA
            .split("// ===BEGIN ICANN DOMAINS===")
            .next()
            .expect("PSL header");
        assert!(header.lines().any(|line| line.starts_with("// VERSION: ")));
        assert!(header.lines().any(|line| line.starts_with("// COMMIT: ")));
        for marker in [
            "// ===BEGIN ICANN DOMAINS===",
            "// ===END ICANN DOMAINS===",
            "// ===BEGIN PRIVATE DOMAINS===",
            "// ===END PRIVATE DOMAINS===",
        ] {
            assert!(PSL_DATA.contains(marker), "missing {marker}");
        }
        assert!(!PSL.is_empty());
    }
}
