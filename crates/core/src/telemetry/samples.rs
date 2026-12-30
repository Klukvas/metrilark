//! Test samples shared by the telemetry tests.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use tracing_subscriber::fmt::MakeWriter;

/// One sample of every kind privacy.md lists, with the text that must not
/// survive redaction.
pub(crate) const SECRETS: &[(&str, &str, &str)] = &[
    (
        "backend key",
        "key mlk_prod_sk_7k3q9x2m4n8p1r5t6v0w",
        "7k3q9x2m4n8p1r5t6v0w",
    ),
    ("staging key", "key MLK_STG_SK_ab12cd34ef56", "ab12cd34ef56"),
    (
        "diagnostic token",
        "token mlk_stg_dt_4f8a2c9e7b1d3f5a",
        "4f8a2c9e7b1d3f5a",
    ),
    (
        "read token",
        "token mlk_rt_Zx81kQ4vN7sB2mT6",
        "Zx81kQ4vN7sB2mT6",
    ),
    (
        "dt query parameter",
        "GET /v1/events?pid=x&dt=opaque-diag-value",
        "opaque-diag-value",
    ),
    (
        "mlk_diag fragment",
        "opened #mlk_diag=fragment-diag-value",
        "fragment-diag-value",
    ),
    (
        "link fragment token",
        "link https://app.metrilark.eu/invite#t=invite-token-value",
        "invite-token-value",
    ),
    (
        "diagnostic header",
        r#"headers {"x-metrilark-diagnostic": "header-diag-value"}"#,
        "header-diag-value",
    ),
    (
        "authorization header",
        "Authorization: Bearer auth-header-value",
        "auth-header-value",
    ),
    (
        "bare bearer",
        "sent bearer bare-bearer-value",
        "bare-bearer-value",
    ),
    (
        "cookie header",
        "Cookie: theme=dark; __Host-mlk_session=cookie-session-value",
        "cookie-session-value",
    ),
    (
        "session cookie",
        "set __Host-mlk_session=lone-session-value",
        "lone-session-value",
    ),
    (
        "google flow cookie",
        "set __Host-mlk_google=google-flow-value.seal",
        "google-flow-value",
    ),
    (
        "google authorization answer",
        "/auth/google/callback?state=google-state-value&code=4/0Agoogle-code-value",
        "google-",
    ),
    (
        "google client secret",
        "client GOCSPX-clientsecretvalue",
        "clientsecretvalue",
    ),
    (
        "google access token",
        "token ya29.accesstokenvalue",
        "accesstokenvalue",
    ),
    (
        "google id token",
        "token eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiIxIn0.idtokensignature",
        "idtokensignature",
    ),
    (
        "csrf header",
        r#"{"x-csrf-token": "csrf-header-value"}"#,
        "csrf-header-value",
    ),
    (
        "email",
        "user jane.doe+tag@example.co.uk failed",
        "jane.doe+tag@example.co.uk",
    ),
    ("ipv4", "from 203.0.113.42 refused", "203.0.113.42"),
    (
        "ipv6",
        "from 2001:db8:85a3::8a2e:370:7334 refused",
        "2001:db8:85a3::8a2e:370:7334",
    ),
    (
        "full ipv6",
        "from 2001:0db8:0000:0000:0000:ff00:0042:8329",
        "ff00:0042:8329",
    ),
    ("loopback ipv6", "from ::1 refused", "::1"),
    // Shapes found by the review of ticket 1-11.
    (
        "escaped line breaks in a Debug",
        r#"raw: \"GET / HTTP/1.1\r\nCookie: sid=abc123\r\nX-CSRF-Token: csrfval\r\n\""#,
        "abc123",
    ),
    (
        "escaped break before a token",
        r"x\nX-CSRF-Token: csrfval2",
        "csrfval2",
    ),
    (
        "escaped break before an ip",
        r"peer\n203.0.113.42",
        "113.42",
    ),
    ("escaped break before bearer", r"x\nBearer tokval", "tokval"),
    (
        "ipv4-mapped ipv6",
        "peer [::ffff:203.0.113.42]:443",
        "113.42",
    ),
    (
        "digest authorization",
        r#"Authorization: Digest username="bob", response="deadbeefsecret""#,
        "deadbeefsecret",
    ),
    (
        "quoted cookie value",
        r#"Cookie: a="quoted-secret"; b=2"#,
        "quoted-secret",
    ),
    (
        "escaped quotes in a HeaderMap Debug",
        r#"{"cookie": "a=\"inner\"; rest=secretrest"}"#,
        "secretrest",
    ),
    (
        "relative link fragment",
        "/auth/recover#t=relative-fragment-token",
        "relative-fragment-token",
    ),
    (
        "url in a client error",
        "error sending request for url (https://app.example.eu/r?email_filter=secretfilter&q=userstring)",
        "secretfilter",
    ),
    (
        "query of a path",
        "GET /api/reports?filter=userstring-value",
        "userstring-value",
    ),
    ("bare dt parameter", "dt=leading-dt&pid=x", "leading-dt"),
    (
        "dt in a struct",
        r#"Query { dt: "struct-dt" }"#,
        "struct-dt",
    ),
    ("unicode email", "from иван@почта.рф", "иван"),
    (
        "email without a dot",
        "from user@localhost",
        "user@localhost",
    ),
    (
        "url-encoded email",
        "email=user%40example.com",
        "user%40example",
    ),
    (
        "header in a tuple",
        r#"("x-csrf-token", "tupleval")"#,
        "tupleval",
    ),
    ("csrf form field", "csrf_token=formval", "formval"),
    ("csrf struct field", "x_csrf_token: structval", "structval"),
    (
        "cookie struct",
        r#"Cookie { name: "__Host-mlk_session", value: "structsession" }"#,
        "structsession",
    ),
    (
        "session cookie with a colon",
        "__Host-mlk_session: colonval",
        "colonval",
    ),
    ("ip after an underscore", "client_203.0.113.42", "113.42"),
    ("ip after letters", "ip203.0.113.42", "113.42"),
    ("key with a dash", "mlk_prod_sk_ABC-DEF_tail", "DEF_tail"),
    (
        "url-encoded key",
        "mlk%5Fprod%5Fsk%5Fabcsecret",
        "abcsecret",
    ),
    // Shapes found by the second review round.
    (
        "quote inside a filter",
        "GET /r?name='O'Brien'&x=quotedtail",
        "quotedtail",
    ),
    (
        "json filter",
        r#"GET /r?filter={"country": "jsonsecret"}"#,
        "jsonsecret",
    ),
    (
        "escaped quote in a query",
        r#"uri: /r?q=a\"escapedtail\""#,
        "escapedtail",
    ),
    ("path after a colon", "url:/r?q=colonsecret", "colonsecret"),
    (
        "path in brackets",
        "[/recover#t=brackettoken]",
        "brackettoken",
    ),
    ("path after a comma", ",/x?q=commasecret", "commasecret"),
    ("path in backticks", "`/y#t=ticktoken`", "ticktoken"),
    ("ip after a dot", "peer.203.0.113.42", "113.42"),
    ("ip after dots", "addr...198.51.100.7", "100.7"),
    (
        "prefixed cookie name",
        "req_cookie=undersecret",
        "undersecret",
    ),
    (
        "cgi cookie variable",
        "HTTP_COOKIE=sid=cgisecret",
        "cgisecret",
    ),
    ("camel case cookie", "myCookie: camelsecret", "camelsecret"),
    (
        "authorization constructor",
        r#"Authorization("Basic YmFzaWNzZWNyZXQ=")"#,
        "YmFzaWNzZWNyZXQ",
    ),
    (
        "credentials in a url",
        "postgres://dbuser:dbpassword@db.internal:5432/app",
        "dbpassword",
    ),
];

/// Collects everything written, as stdout would receive it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    pub(crate) fn text(&self) -> String {
        String::from_utf8(self.0.lock().expect("buffer").clone()).expect("utf-8")
    }
}

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("buffer").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}
