//! Organization names (ADR-0003 п. 8, «Против фишинга»). The name reaches
//! invitation letters, so it cannot carry links or reorder the text around it.
use unicode_normalization::UnicodeNormalization;

pub const MAX_CHARS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    /// Empty, or longer than [`MAX_CHARS`] after NFKC.
    Length,
    /// 422 field code `name_forbidden_chars`.
    ForbiddenChars,
}

/// NFKC first, so compatibility forms (fullwidth `：／／`) cannot smuggle `://`.
pub fn organization_name(raw: &str) -> Result<String, NameError> {
    let name: String = raw.nfkc().collect();
    if name.chars().any(forbidden) || name.contains("://") {
        return Err(NameError::ForbiddenChars);
    }
    let length = name.chars().count();
    if length == 0 || length > MAX_CHARS {
        return Err(NameError::Length);
    }
    Ok(name)
}

fn forbidden(c: char) -> bool {
    c.is_control() || bidi(c) || zero_width(c)
}

/// Embeddings, overrides and isolates (U+202A–U+202E, U+2066–U+2069) and the
/// implicit direction marks that do the same job.
fn bidi(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}')
}

fn zero_width(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{180E}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_names_pass_after_nfkc() {
        assert_eq!(organization_name("Acme Ltd"), Ok("Acme Ltd".into()));
        assert_eq!(organization_name("ＡＣＭＥ"), Ok("ACME".into()));
        assert_eq!(organization_name("Café Ünïcode"), Ok("Café Ünïcode".into()));
    }

    #[test]
    fn links_controls_bidi_and_zero_width_are_refused() {
        for name in [
            "evil https://phish.example",
            "fullwidth ：／／ link",
            "line\nbreak",
            "tab\there",
            "c1\u{0085}",
            "rtl\u{202E}gnp.exe",
            "isolate\u{2067}x",
            "mark\u{200F}x",
            "zero\u{200B}width",
            "joiner\u{200D}x",
            "bom\u{FEFF}",
        ] {
            assert_eq!(
                organization_name(name),
                Err(NameError::ForbiddenChars),
                "{name:?}"
            );
        }
    }

    #[test]
    fn length_counts_characters_after_normalization() {
        assert_eq!(organization_name(""), Err(NameError::Length));
        assert!(organization_name(&"я".repeat(100)).is_ok());
        assert_eq!(organization_name(&"я".repeat(101)), Err(NameError::Length));
        // U+FDFA expands to 18 characters under NFKC.
        assert_eq!(
            organization_name(&"\u{FDFA}".repeat(6)),
            Err(NameError::Length)
        );
    }
}
