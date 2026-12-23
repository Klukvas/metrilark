//! `metrilark-journal-readback <operation_id> <phase>` (2-01 S5): the fixed
//! one-shot native readback command. See `metrilark_ingestion::journal_readback`.
fn main() {
    std::process::exit(metrilark_ingestion::journal_readback::main_entry());
}
