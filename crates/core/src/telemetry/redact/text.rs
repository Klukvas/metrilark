//! Finite detectors inspect one immutable view; overlapping payloads union.
use super::{REDACTED, SECRET_TOKEN_PATTERN, compile};
use regex::Regex;
use std::{borrow::Cow, net::IpAddr, ops::Range, sync::LazyLock};

static ESCAPED_BREAK: LazyLock<Regex> = LazyLock::new(|| compile(r"\\+[nrt]"));
static SCHEME: LazyLock<Regex> = LazyLock::new(|| compile(r"(?i)[a-z][a-z0-9+.-]*://"));
static QUOTED: LazyLock<Regex> = LazyLock::new(|| compile(r#""[^"]*"|'[^']*'"#));
const MAX_IP_TEXT_LEN: usize = 45;
static RUST_MODULE_PATH: LazyLock<Regex> =
    LazyLock::new(|| compile(r"^[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)+$"));

enum Payload {
    Whole,
    AfterGroup(usize),
    Ip,
}
struct Rule {
    pattern: Regex,
    payload: Payload,
}
fn rule(pattern: &str, payload: Payload) -> Rule {
    Rule {
        pattern: compile(pattern),
        payload,
    }
}

// Broad privacy matching, not an email/IDNA product parser. A multi-label
// domain contains a letter somewhere; all-digit version strings stay intact.
// Privacy local parts include all UTF8-non-ascii scalars (RFC 6531 §3.3),
// including symbols, rather than only Unicode letters/numbers/marks.
fn email_pattern() -> String {
    let label = r"[\p{L}\p{N}\p{M}-]+";
    let letter_label = r"[\p{L}\p{N}\p{M}-]*\p{L}[\p{L}\p{N}\p{M}-]*";
    let dot = r"[.。．｡]";
    format!(
        r"(?i)[a-z0-9\x{{80}}-\x{{10ffff}}.!#$%&'*+/=?^_`{{|}}~-]+(?:@|%40)(?:localhost\b|(?:{label}{dot})*{letter_label}{dot}{label}(?:{dot}{label})*|(?:{label}{dot})+{letter_label})"
    )
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let headers = [
        "authorization",
        "proxyauthorization",
        "setcookie",
        "cookie",
        "csrftoken",
        "xcsrftoken",
        "xmetrilarkdiagnostic",
    ]
    .iter()
    .map(|name| {
        name.chars()
            .map(|ch| ch.to_string())
            .collect::<Vec<_>>()
            .join("[-_]*")
    })
    .collect::<Vec<_>>()
    .join("|");
    vec![
        rule(&email_pattern(), Payload::Whole),
        rule(
            &format!(r#"(?i)({headers})(\\*["']?\s*[:=,(]\s*)[^\r\n]*"#),
            Payload::AfterGroup(2),
        ),
        rule(
            r"(?i)(__host-mlk_(?:session|google))[^\r\n]*",
            Payload::AfterGroup(1),
        ),
        rule(r#"(?i)(\bbearer\s+)[^\s"',;\\]+"#, Payload::AfterGroup(1)),
        rule(r"(/[^\s?#]*)([?#])[^\r\n]*", Payload::AfterGroup(2)),
        rule(r"(#)[^\r\n]*", Payload::AfterGroup(1)),
        rule(r#"(?i)#?mlk_diag[^\s"'<>,;)}\]\\]*"#, Payload::Whole),
        rule(&SECRET_TOKEN_PATTERN, Payload::Whole),
        // Google (ADR-0014): a client secret, an access token, an ID token.
        rule(
            r"(?i)\bgocspx-[a-z0-9_-]+|\bya29\.[a-z0-9._-]+|\beyj[a-z0-9_-]+\.[a-z0-9._-]+",
            Payload::Whole,
        ),
        rule(
            r#"(?i)(\bdt\\*"?\s*[:=]\s*)(?:\\*"[^"\\]*\\*"|[^\s&,;}"\\]+)"#,
            Payload::AfterGroup(1),
        ),
        rule(r"[A-Za-z0-9_:.]+", Payload::Ip),
        rule(
            r"(^|[^0-9.]|[^0-9]\.)(?:\d{1,3}\.){3}\d{1,3}",
            Payload::AfterGroup(1),
        ),
    ]
});

// Authority is bounded by /?# or whitespace. Percent-encoded @ remains
// credential data; only the last literal authority @ separates the host.
fn userinfo_ranges(view: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut opaque_until = 0;
    for scheme in SCHEME.find_iter(view) {
        // One scan to physical line end per ambiguous line, even when its
        // opaque tail contains many additional scheme anchors.
        if scheme.start() < opaque_until {
            continue;
        }
        let rest = &view[scheme.end()..];
        let end = rest
            .char_indices()
            .find(|(_, ch)| matches!(ch, '/' | '?' | '#') || ch.is_whitespace())
            .map_or(rest.len(), |(index, _)| index);
        if let Some(at) = rest[..end].rfind('@') {
            ranges.push(scheme.end()..scheme.end() + at);
            continue;
        }
        // The old prefix matcher could cross ?/# and consume an email @.
        // Such ambiguous URI-like input loses its whole physical-line tail,
        // rather than executing that destructive legacy prefix replacement.
        let legacy_end = rest
            .char_indices()
            .find(|(_, ch)| *ch == '/' || ch.is_whitespace())
            .map_or(rest.len(), |(index, _)| index);
        if let Some(at) = rest[..legacy_end].rfind('@')
            && rest[..at].contains(['?', '#'])
        {
            let line_end = rest.find(['\r', '\n']).unwrap_or(rest.len());
            opaque_until = scheme.end() + line_end;
            ranges.push(scheme.start()..opaque_until);
        }
    }
    ranges
}

fn ip_ranges(text: &str, offset: usize, ranges: &mut Vec<Range<usize>>) {
    if text.len() <= MAX_IP_TEXT_LEN && text.parse::<IpAddr>().is_ok() {
        ranges.push(offset..offset + text.len());
        return;
    }
    if RUST_MODULE_PATH.is_match(text) {
        return;
    }
    let bytes = text.as_bytes();
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut start = 0;
    while start < bytes.len() {
        let mut matched = None;
        if (bytes[start].is_ascii_hexdigit() || bytes[start] == b':')
            && (start == 0 || !word(bytes[start - 1]))
        {
            for end in (start + 1..=bytes.len().min(start + MAX_IP_TEXT_LEN)).rev() {
                if end < bytes.len() && word(bytes[end]) {
                    continue;
                }
                if text[start..end].parse::<IpAddr>().is_ok() {
                    matched = Some(end);
                    break;
                }
            }
        }
        if let Some(end) = matched {
            ranges.push(offset + start..offset + end);
            start = end;
        } else {
            start += 1;
        }
    }
}

fn payload_ranges(view: &str, diagnostic: bool) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    if diagnostic {
        // Keep quote delimiters as context unless another detector classifies
        // them as sensitive. Never run a quote replacement on mutated text.
        for quoted in QUOTED.find_iter(view) {
            ranges.push(quoted.start() + 1..quoted.end() - 1);
        }
    }
    for rule in RULES.iter() {
        for captures in rule.pattern.captures_iter(view) {
            let Some(whole) = captures.get(0) else {
                continue;
            };
            match rule.payload {
                Payload::Whole => ranges.push(whole.range()),
                Payload::AfterGroup(index) => ranges.push(
                    captures
                        .get(index)
                        .map_or(whole.start(), |group| group.end())
                        ..whole.end(),
                ),
                Payload::Ip => ip_ranges(whole.as_str(), whole.start(), &mut ranges),
            }
        }
    }
    ranges
}

// Empty payloads insert one marker. Overlapping/adjacent intervals (including
// empty ones inside an existing interval) merge, avoiding duplicate markers.
fn render(view: &str, mut ranges: Vec<Range<usize>>) -> Option<String> {
    if ranges.is_empty() {
        return None;
    }
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if let Some(last) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    let mut output = String::with_capacity(view.len());
    let mut cursor = 0;
    for range in merged {
        output.push_str(&view[cursor..range.start]);
        output.push_str(REDACTED);
        cursor = range.end;
    }
    output.push_str(&view[cursor..]);
    (output != view).then_some(output)
}

pub(super) fn redact(text: &str, diagnostic: bool) -> Cow<'_, str> {
    let normalized = ESCAPED_BREAK.replace_all(text, " ");
    let userinfo = render(&normalized, userinfo_ranges(&normalized));
    let view = userinfo.as_deref().unwrap_or(normalized.as_ref());
    if let Some(output) = render(view, payload_ranges(view, diagnostic)) {
        return Cow::Owned(output);
    }
    if let Some(output) = userinfo {
        return Cow::Owned(output);
    }
    normalized
}
