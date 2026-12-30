//! Where the panel goes after a sign-in: a path of its own origin, or `/`.
//! The panel checks the same rules again before it navigates.

pub const HOME: &str = "/";
const MAX_BYTES: usize = 2048;
/// A path encoded more often than this is refused, not decoded further.
const DECODE_ROUNDS: usize = 3;
/// Returning to a page of the flow itself would start it again.
const FLOW_PREFIX: &str = "/auth/";

/// Anything doubtful becomes the home page: a lost path is an inconvenience,
/// a wrong one an open redirect.
pub fn return_path(value: Option<&str>) -> &str {
    value.filter(|path| is_own_path(path)).unwrap_or(HOME)
}

fn is_own_path(value: &str) -> bool {
    if value.len() > MAX_BYTES || value.contains('#') || !looks_local(value.as_bytes()) {
        return false;
    }
    let mut path = value
        .split('?')
        .next()
        .unwrap_or_default()
        .as_bytes()
        .to_vec();
    for _ in 0..DECODE_ROUNDS {
        let Some(decoded) = percent_decoded(&path) else {
            return false;
        };
        if !looks_local(&decoded) {
            return false;
        }
        if decoded == path {
            return true;
        }
        path = decoded;
    }
    false
}

fn looks_local(path: &[u8]) -> bool {
    path.starts_with(b"/")
        && !path.starts_with(b"//")
        && path
            .iter()
            .all(|&byte| byte.is_ascii_graphic() && byte != b'\\')
        && !path.starts_with(FLOW_PREFIX.as_bytes())
        && !path
            .split(|&byte| byte == b'/')
            .any(|segment| segment == b"." || segment == b"..")
}

/// `None` for a `%` without two hex digits.
fn percent_decoded(path: &[u8]) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(path.len());
    let mut rest = path;
    while let Some((&byte, tail)) = rest.split_first() {
        if byte != b'%' {
            decoded.push(byte);
            rest = tail;
            continue;
        }
        let (digits, tail) = tail.split_at_checked(2)?;
        let high = char::from(digits[0]).to_digit(16)?;
        let low = char::from(digits[1]).to_digit(16)?;
        decoded.push(u8::try_from(high * 16 + low).ok()?);
        rest = tail;
    }
    Some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_of_the_panel_is_kept() {
        for path in [
            "/",
            "/account",
            "/o/org_1/projects?tab=a&next=/x//y",
            "/invite?name=a%20b",
            "/o/a..b/.well-known",
        ] {
            assert_eq!(return_path(Some(path)), path);
        }
    }

    #[test]
    fn everything_else_becomes_the_home_page() {
        let long = format!("/{}", "a".repeat(MAX_BYTES));
        for path in [
            "",
            "account",
            "//evil.test",
            "/\\evil.test",
            "\\\\evil.test",
            "https://evil.test",
            "javascript:alert(1)",
            "/%2fevil.test",
            "/%5cevil.test",
            "/%252fevil.test",
            "/%25252fevil.test",
            "/%2e%2e/%2fevil.test",
            "/a/../b",
            "/a/%2e%2e/b",
            "/%",
            "/%zz",
            "/a\tb",
            "/a%0d%0ab",
            "/a b",
            "/путь",
            "/a#b",
            "/auth/google/callback",
            "/%61uth/google/callback",
            long.as_str(),
        ] {
            assert_eq!(return_path(Some(path)), HOME, "{path}");
        }
        assert_eq!(return_path(None), HOME);
    }
}
