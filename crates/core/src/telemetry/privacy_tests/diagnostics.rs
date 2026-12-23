//! Diagnostics printed before logging exists: quoted payloads go too.

use super::*;

#[test]
fn diagnostic_quote_payloads_share_the_immutable_view() {
    let input = "'alice@example.org' and 'opaque_tail'";
    let output = redact::redact_diagnostic(input);
    assert!(
        !output.contains("alice")
            && !output.contains("example.org")
            && !output.contains("opaque_tail"),
        "{output}"
    );
    let control = redact::redact_diagnostic("invalid 'opaque_tail' for key `api.listen_addr`");
    assert!(
        !control.contains("opaque_tail") && control.contains("`api.listen_addr`"),
        "{control}"
    );
}
