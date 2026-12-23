//! `metrilark-host`: the fixed node steps of the operator's failover and
//! rejoin (4-08 S19d); see `metrilark_ops::host`.

fn main() -> std::process::ExitCode {
    metrilark_ops::host::main_entry()
}
