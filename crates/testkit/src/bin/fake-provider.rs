//! `fake-provider`: the fake payment provider of tests and the local stand
//! (4-04 S5). Built only with the `fake-provider` feature of
//! metrilark-testkit; configuration in [`metrilark_testkit::fake_provider::config`].

use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    metrilark_testkit::fake_provider::main().await
}
