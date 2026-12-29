//! A panic message is logged through the redaction layer, never printed raw.
//! Its own test binary: the panic hook and the global subscriber are
//! process-wide.

#![allow(clippy::expect_used, clippy::panic)]

use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::thread;

use metrilark_core::telemetry::{self, LogFormat};
use tracing_subscriber::fmt::MakeWriter;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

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

/// One of each kind from privacy.md, «Логи и трассировка».
const SECRETS: &[&str] = &[
    "mlk_prod_sk_panickey0123456789",
    "mlk_stg_dt_panictoken987654",
    "mlk_rt_panicreader456789",
    "/v1/events?pid=p&dt=panic-dt-param",
    "#mlk_diag=panic-fragment",
    "https://app.metrilark.eu/reset#t=panic-reset-token",
    "x-metrilark-diagnostic: panic-diag-header",
    "Authorization: Bearer panic-bearer",
    "Cookie: __Host-mlk_session=panic-session",
    "__Host-mlk_google=panic-google-flow",
    "GOCSPX-panicgooglesecret",
    "x-csrf-token: panic-csrf",
    "panic.person@example.org",
    "198.51.100.77",
    "2001:db8::77",
];

const LEAKS: &[&str] = &[
    "panickey0123456789",
    "panictoken987654",
    "panicreader456789",
    "panic-dt-param",
    "panic-fragment",
    "panic-reset-token",
    "panic-diag-header",
    "panic-bearer",
    "panic-session",
    "panic-google-flow",
    "panicgooglesecret",
    "panic-csrf",
    "panic.person@example.org",
    "198.51.100.77",
    "2001:db8::77",
];

#[test]
fn panic_messages_pass_the_redaction_layer() {
    let sink = Captured::default();
    let subscriber =
        telemetry::subscriber(LogFormat::Json, Some("info"), sink.clone()).expect("valid filter");
    tracing::subscriber::set_global_default(subscriber).expect("first subscriber");
    telemetry::install_panic_hook();

    for secret in SECRETS {
        let owned = (*secret).to_owned();
        let joined = thread::spawn(move || panic!("request failed for {owned}")).join();
        assert!(joined.is_err(), "the thread panicked");
    }
    let panicked = thread::spawn(|| panic!("{}", String::from("formatted 198.51.100.77"))).join();
    assert!(panicked.is_err());

    let output = String::from_utf8(sink.0.lock().expect("buffer").clone()).expect("utf-8");
    assert_eq!(
        output.matches(r#""message":"panic""#).count(),
        SECRETS.len() + 1,
        "every panic is logged: {output}"
    );
    assert!(output.contains(r#""location":"#), "{output}");
    for leak in LEAKS {
        assert!(!output.contains(leak), "{leak} leaked: {output}");
    }
}
