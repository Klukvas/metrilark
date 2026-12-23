#[allow(clippy::print_stdout)] // Cargo's build-script protocol is written to stdout.
fn main() {
    // Stable Rust's migrate! expansion cannot itself watch newly added files.
    println!("cargo:rerun-if-changed=../../migrations/postgres");
    println!("cargo:rerun-if-changed=../../migrations/clickhouse");
}
