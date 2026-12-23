use metrilark_tracing_lint::{catalog, check_source_with_imports};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::PathBuf;

mod cargo_bindings;
mod inventory;

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args()
        .nth(1)
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    let (files, root_count) = inventory::production_sources(&root)?;
    let approved = catalog(&std::fs::read_to_string(
        root.join("crates/core/src/telemetry/catalog.rs"),
    )?)?;
    let mut messages = BTreeSet::new();
    let mut macros = 0;
    let mut failed = false;
    for source in &files {
        let path = &source.path;
        let report = check_source_with_imports(&std::fs::read_to_string(path)?, &source.imports)?;
        macros += report.macros;
        messages.extend(report.messages);
        for finding in report.findings {
            eprintln!(
                "{}:{}:{}: {}: {}",
                path.display(),
                finding.line,
                finding.column,
                finding.rule,
                finding.detail
            );
            failed = true;
        }
    }
    for missing in messages.difference(&approved) {
        eprintln!("catalog-missing: {missing:?}");
        failed = true;
    }
    for stale in approved.difference(&messages) {
        eprintln!("catalog-stale: {stale:?}");
        failed = true;
    }
    if files.is_empty() || macros == 0 || messages.is_empty() || approved.is_empty() {
        return Err("empty tracing audit is not a pass".into());
    }
    writeln!(
        std::io::stdout().lock(),
        "tracing-macros: sources={} macros={macros} messages={} catalog={} roots={root_count}",
        files.len(),
        messages.len(),
        approved.len()
    )?;
    if failed {
        Err("tracing source policy failed".into())
    } else {
        Ok(())
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("tracing-macros: {error}");
        std::process::exit(1);
    }
}
