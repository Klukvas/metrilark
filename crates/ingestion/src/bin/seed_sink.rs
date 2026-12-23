//! `metrilark-seed-sink <operation_id> <dataset_id> <activation_id>
//! <producer_pid>` (4-07 S15): the one-shot seed artifact actor. See
//! `metrilark_ingestion::budget_sampler::seed::sink_actor`.
fn main() {
    std::process::exit(metrilark_ingestion::budget_sampler::seed::sink_actor::main_entry());
}
