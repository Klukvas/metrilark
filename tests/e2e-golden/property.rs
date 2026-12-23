//! 3-07 S6: property-based testing against the reference model. `run.py`
//! runs `property.py` (`python3 -I`, a subprocess) with a fixed seed and
//! count: random streams over DST days, :30/:45 zones, local midnight, a
//! timezone switch, late events and clock skew, written as golden cases whose
//! `expected` is the reference model's (`refingest`, `refmodel`,
//! `refreport`). Each goes through the same real chain as a golden case and
//! is compared whole.
use super::journal;
use super::report::{Outcome, Verdict};
use std::path::PathBuf;

const DIR: &str = "METRILARK_E2E_PROPERTY_DIR";
const SEED: &str = "METRILARK_E2E_PROPERTY_SEED";
const COUNT: &str = "METRILARK_E2E_PROPERTY_COUNT";

/// The generated cases of the run.
pub struct Cases {
    pub seed: u64,
    pub count: usize,
    pub paths: Vec<PathBuf>,
}

/// The cases `run.py` generated, `p<seed>-<index>.json` in order.
pub fn cases() -> Cases {
    let seed: u64 = journal::env(SEED).parse().expect("property seed");
    let count: usize = journal::env(COUNT).parse().expect("property count");
    let dir = PathBuf::from(journal::env(DIR));
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("property directory {}: {error}", dir.display()))
        .map(|entry| entry.expect("property entry").path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "json")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&format!("p{seed}-")))
        })
        .collect();
    paths.sort();
    eprintln!(
        "e2e-golden: property seed={seed} count={count}: {} cases in {}",
        paths.len(),
        dir.display()
    );
    Cases { seed, count, paths }
}

fn is_report(outcome: &Outcome) -> bool {
    outcome
        .what
        .strip_prefix("report#")
        .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
}

impl Cases {
    /// Every generated case ran, every report of each was compared with the
    /// reference model's answer, and none of the case's
    /// outcomes failed (review 3-07 S5–S7: the property line is red on its
    /// own, not only through the case lines).
    pub fn outcome(&self, ran: &[(String, Vec<Outcome>)]) -> Outcome {
        let mut failures = Vec::new();
        if self.paths.len() != self.count || ran.len() != self.count {
            failures.push(format!(
                "{} generated, {} ran, {} expected",
                self.paths.len(),
                ran.len(),
                self.count
            ));
        }
        let mut reports = 0;
        for (name, outcomes) in ran {
            let compared = outcomes.iter().filter(|outcome| is_report(outcome)).count();
            let failed = outcomes
                .iter()
                .filter(|outcome| matches!(outcome.verdict, Verdict::Failed(_)))
                .count();
            if compared == 0 || failed > 0 {
                failures.push(format!(
                    "{name}: {compared} reports compared, {failed} failed"
                ));
            }
            reports += compared;
        }
        let verdict = if failures.is_empty() {
            Verdict::Passed
        } else {
            Verdict::Failed(failures.join("\n"))
        };
        Outcome::new(
            "property",
            format!(
                "seed {}: {} random streams, {reports} reports against the reference model",
                self.seed,
                ran.len()
            ),
            verdict,
        )
    }
}
