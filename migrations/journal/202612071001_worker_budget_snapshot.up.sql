-- 3-02 S5: worker_reader reads published degradation from budget_snapshot
-- (same predicate as ingest_writer / ADR-0001 §8; carry-over #11).

GRANT SELECT ON journal.budget_snapshot TO worker_reader;
