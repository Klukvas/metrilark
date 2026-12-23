//! Source checks of the sampler SQL literals (the exact registry is checked
//! by `scripts/ci/cp_source_checks.py`; these pin the content rules).
use crate::budget_sampler::lane::LANE_SQL;

const SOURCES: [&str; 2] = [include_str!("../sql.rs"), include_str!("upkeep.rs")];

fn literals() -> Vec<&'static str> {
    SOURCES
        .iter()
        .flat_map(|source| source.split("sqlx::query(\"").skip(1))
        .map(|tail| tail.split('\u{22}').next().unwrap_or_default())
        .collect()
}

fn words(sql: &str) -> impl Iterator<Item = &str> {
    sql.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
}

#[test]
fn literals_are_found() {
    assert!(literals().len() >= 30, "{}", literals().len());
    assert!(literals().iter().all(|sql| !sql.is_empty()));
}

/// Never payload, event identity, environment or key content (ADR-0001 §12).
#[test]
fn no_literal_names_a_forbidden_column() {
    let forbidden = [
        "payload",
        "event_id",
        "environment_id",
        "has_business_key",
        "fp_tag",
        "bk_tag",
        "original_event_id",
        "dedup_event_key",
        "dedup_business_key",
        "processing_highwater",
    ];
    for sql in literals() {
        for word in words(sql) {
            assert!(!forbidden.contains(&word), "{word} in {sql}");
        }
        assert!(!sql.contains("SELECT *") && !sql.contains(".*"), "{sql}");
    }
}

#[test]
/// The no-cancel rule itself is checked by `cp_source_checks.py` on every source.
fn no_truncate_or_ddl() {
    for sql in literals() {
        let upper = sql.to_ascii_uppercase();
        for word in [
            "TRUNCATE", "ALTER", "CREATE", "DROP", "GRANT", "REVOKE", "COPY", "SET",
        ] {
            let allowed_set =
                word == "SET" && (upper.contains("UPDATE") || upper.contains("SET_CONFIG"));
            assert!(
                allowed_set || !words(&upper).any(|w| w == word),
                "{word} in {sql}"
            );
        }
    }
}

/// The lane is derived by the one shared expression only.
#[test]
fn every_lane_derivation_is_the_shared_expression() {
    let deriving: Vec<_> = literals()
        .into_iter()
        .filter(|sql| sql.contains("CASE WHEN env_kind"))
        .collect();
    assert_eq!(deriving.len(), 4, "two apply shapes, two recount shapes");
    for sql in deriving {
        assert_eq!(sql.matches("CASE ").count(), 1, "{sql}");
        assert!(sql.contains(LANE_SQL), "{sql}");
    }
}

/// R3: a bottom shape has no lower tuple predicate; positions compare NULL-safe.
#[test]
fn bottom_shapes_have_no_lower_tuple_predicate() {
    let bounds: Vec<_> = literals()
        .into_iter()
        .filter(|sql| sql.starts_with("WITH ordered"))
        .collect();
    assert_eq!(bounds.len(), 2);
    assert_eq!(
        bounds
            .iter()
            .filter(|sql| sql.contains("(o.txid, o.seq) >"))
            .count(),
        1
    );
    assert!(bounds.iter().all(|sql| sql.contains("e.txid < $1::xid8")));
    let applies: Vec<_> = literals()
        .into_iter()
        .filter(|sql| sql.starts_with("WITH batch"))
        .collect();
    assert_eq!(applies.len(), 2);
    assert_eq!(
        applies
            .iter()
            .filter(|sql| sql.contains("(e.txid, e.seq) >"))
            .count(),
        1
    );
    for sql in literals()
        .into_iter()
        .filter(|sql| sql.starts_with("UPDATE journal.sampler_cursor"))
    {
        let condition = sql
            .split_once(" WHERE ")
            .map_or("", |(_, condition)| condition);
        assert!(
            !condition.contains(" = $"),
            "CAS compares NULL-safe only: {sql}"
        );
        assert_eq!(sql.matches("IS NOT DISTINCT FROM").count() % 5, 0, "{sql}");
    }
}

/// D1/D2: snapshot rows never touch seed fields, `seeded_epoch` or quota rows.
#[test]
fn publication_never_writes_seed_fields_or_quota_rows() {
    let publish: Vec<_> = literals()
        .into_iter()
        .filter(|sql| sql.contains("INSERT INTO journal.budget_snapshot"))
        .collect();
    assert_eq!(publish.len(), 1);
    let sql = publish[0];
    assert!(
        !sql.contains("seed") && !sql.contains("window_"),
        "the window and the count of a quota row belong to its own publication: {sql}"
    );
    assert!(!sql.contains("'quota'"));
    assert_eq!(
        sql.matches("pg_catalog.clock_timestamp()").count(),
        1,
        "one written_at per cycle"
    );
    assert!(
        !literals()
            .iter()
            .any(|sql| sql.contains("DELETE FROM journal.budget_snapshot"))
    );
    assert!(
        !literals()
            .iter()
            .any(|sql| sql.contains("DELETE FROM journal.quota_usage")),
        "2-03 owns the window retention"
    );
}
