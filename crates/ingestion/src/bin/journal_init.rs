//! One-shot journal init (2-01 S8). Not a `metrilark` subcommand.
//!
//! `METRILARK_JOURNAL_INIT_{SOCKET,USER,DATABASE,SLOT}` only. The socket
//! directory must be absolute: this process never opens a TCP connection.
fn main() {
    std::process::exit(metrilark_ingestion::journal_init::main_entry());
}
