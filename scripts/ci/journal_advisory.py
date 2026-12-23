"""2-31 SQL-level checks on real journal PostgreSQL (registered in journal_schema.py, full gate).

* Rollback: down of 202611240002 and 202611240001 in reverse order restores the
  old behaviour (ingest_writer takes the lifecycle key directly; readback_capture
  refuses a detached journal_part.event_detaching with MR010) and the raw ACL of
  the advisory functions as template1 has it, up fixes both and the exact ACL
  audit passes again.
* The fixed readback audit: red variants around event_detaching (MR010) and the
  four states of the cleanup leaf (attached, DETACH CONCURRENTLY pending,
  detached, dropped), where the audit passes and refuses only the leaf shape (MR004).
* Row security: a policy of journal_maint on its key tables does not run as
  journal_owner through the definer reader journal.key_stats (42501, only the
  sampler key 5, no canary). After 2-40 the same loud refusal holds when the
  function SET is reset: budget_sampler keeps role row_security=off, so the
  canary still does not run and writes nothing.
Every check runs in a disposable clone.
"""
from __future__ import annotations

import re
import subprocess
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
MIGRATIONS = tuple(ROOT / f"migrations/journal/{name}" for name in
                   ("202611240001_journal_readback_audit", "202611240002_journal_advisory_locks",
                    "202611250001_journal_definer_row_security"))
# 3-02 S1: processing_leader_try is dropped/recreated by the advisory migration;
# re-apply the worker_reader EXECUTE grant (and the rest of the S1 allowlist) after up.
WORKER = ROOT / "migrations/journal/202612070001_journal_worker_reader"
OPERATION = "'50000000-0000-0000-0000-000000000031'::uuid"
# Any two distinct oids: past the audit the leaf shape refuses them (MR004).
CAPTURE = f"SELECT * FROM journal.readback_capture({OPERATION}, 1::oid, 2::oid);\n"
LEAF_HOUR = "pg_catalog.date_trunc('hour', pg_catalog.now()) - interval '200 hours'"


def run_file(pg: Any, path: Path) -> None:
    pg.run("BEGIN;\n" + path.read_text() + "\nCOMMIT;")


def outcome(pg: Any, role: str, sql: str) -> tuple[int, str, str]:
    """Run as an actual LOGIN; return (exit code, stdout, stderr) without asserting."""
    result = subprocess.run(pg.cluster.command(role, pg.name), input="\\set VERBOSITY verbose\n" + sql,
                            text=True, capture_output=True, timeout=35)
    return result.returncode, result.stdout, result.stderr


def capture(pg: Any, sqlstate: str, *, leader: str = "SELECT journal.lifecycle_leader_try();\n") -> None:
    """readback_capture under journal_maint holding the lifecycle key ends with `sqlstate`."""
    code, _, error = outcome(pg, "journal_maint", leader + CAPTURE)
    assert code != 0 and re.search(rf"^ERROR:\s+{sqlstate}:", error, re.M), (sqlstate, error)


def stage_event_leaf(pg: Any, leader: str) -> None:
    """As cleanup leaves it: an old event leaf renamed to the fixed staged name, still attached."""
    pg.run(f"{leader}SELECT journal.lifecycle_create_leaf('event', {LEAF_HOUR}) AS leaf_oid \\gset\n"
           "SELECT c.relname AS leaf FROM pg_catalog.pg_class c WHERE c.oid = :leaf_oid \\gset\n"
           "ALTER TABLE journal_part.:\"leaf\" RENAME TO event_detaching;", "journal_maint")


def detach(pg: Any) -> None:
    pg.run("ALTER TABLE journal.event DETACH PARTITION journal_part.event_detaching CONCURRENTLY", "journal_maint")


def down_up(pg: Any, acl: Any) -> None:
    """Old behaviour after both downs; both ups restore the fix and the exact policy."""
    pg.run("SELECT * FROM journal.bootstrap_dataset()")
    # S1 down first: revoke worker_reader EXECUTE before advisory drops processing_leader_try.
    run_file(pg, WORKER.with_suffix(".down.sql"))
    for migration in reversed(MIGRATIONS):
        run_file(pg, migration.with_suffix(".down.sql"))
    try:
        assert pg.run("SELECT pg_catalog.pg_try_advisory_lock(10601, 3)", "ingest_writer") == "t", "down must restore PUBLIC advisory EXECUTE"
        raw_advisory_acl(pg, acl)
        direct = "SELECT pg_catalog.pg_try_advisory_lock(10601, 3);\n"
        stage_event_leaf(pg, direct)
        detach(pg)
        capture(pg, "MR010", leader=direct)
    finally:
        for migration in MIGRATIONS:
            run_file(pg, migration.with_suffix(".up.sql"))
        run_file(pg, WORKER.with_suffix(".up.sql"))
    capture(pg, "MR004")
    code, _, error = outcome(pg, "ingest_writer", "SELECT pg_catalog.pg_try_advisory_lock(10601, 3)")
    assert code != 0 and re.search(r"^ERROR:\s+42501:", error, re.M), error
    pg.run("DROP TABLE journal_part.event_detaching", "journal_maint")
    acl.check(pg)


def raw_advisory_acl(pg: Any, acl: Any) -> None:
    """After the down the advisory functions carry the raw ACL of template1 (none), not an equal explicit one:
    the exact audit of the schema before 2-31 compares the raw value."""
    baseline = acl.catalog_functions(pg, baseline=True)
    actual = acl.catalog_functions(pg)
    advisory = sorted(signature for signature in baseline if "advisory" in signature)
    assert len(advisory) == 21, advisory
    differing = {signature: actual[signature]["acl"] for signature in advisory if actual[signature]["acl"] != baseline[signature]["acl"]}
    assert not differing, f"down left an ACL that template1 does not have: {differing}"


def red_variants(pg: Any) -> int:
    """MR010 for a trigger, a foreign name and a foreign owner around event_detaching."""
    pg.run("SELECT * FROM journal.bootstrap_dataset()")
    stage_event_leaf(pg, "SELECT journal.lifecycle_leader_try();\n")
    detach(pg)
    capture(pg, "MR004")
    variants = (
        ("CREATE TRIGGER s231_probe BEFORE UPDATE ON journal_part.event_detaching FOR EACH ROW "
         "EXECUTE FUNCTION pg_catalog.suppress_redundant_updates_trigger()", "DROP TRIGGER s231_probe ON journal_part.event_detaching"),
        ("ALTER TABLE journal_part.event_detaching RENAME TO event_detaching2", "ALTER TABLE journal_part.event_detaching2 RENAME TO event_detaching"),
        ("ALTER TABLE journal_part.event_detaching OWNER TO journal_owner", "ALTER TABLE journal_part.event_detaching OWNER TO journal_maint"),
    )
    for mutation, undo in variants:
        pg.run(mutation)
        try:
            capture(pg, "MR010")
        finally:
            pg.run(undo)
        capture(pg, "MR004")
    return len(variants)


def cleanup_states(pg: Any) -> int:
    """The audit passes in every state of the cleanup leaf: attached, pending, detached, dropped."""
    inherits = "SELECT COALESCE(string_agg(inhdetachpending::text, ','), 'none') FROM pg_catalog.pg_inherits WHERE inhrelid = to_regclass('journal_part.event_detaching')"
    steps = (
        ("attached", lambda: stage_event_leaf(pg, "SELECT journal.lifecycle_leader_try();\n"), "false"),
        ("pending", lambda: pending(pg), "true"),
        ("detached", lambda: pg.run("ALTER TABLE journal.event DETACH PARTITION journal_part.event_detaching FINALIZE", "journal_maint"), "none"),
        ("dropped", lambda: pg.run("DROP TABLE journal_part.event_detaching", "journal_maint"), "none"),
    )
    pg.run("SELECT * FROM journal.bootstrap_dataset()")
    for name, step, state in steps:
        step()
        assert pg.run(inherits) == state, name
        capture(pg, "MR004")
    assert pg.run("SELECT to_regclass('journal_part.event_detaching') IS NULL") == "t"
    return len(steps)


def pending(pg: Any) -> None:
    """DETACH CONCURRENTLY cancelled while it waits for a reader of journal.event: inhdetachpending stays."""
    reader = subprocess.Popen(pg.cluster.command("postgres", pg.name), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True)
    assert reader.stdin is not None
    reader.stdin.write("BEGIN;\nLOCK TABLE journal.event IN ACCESS SHARE MODE;\nSELECT pg_catalog.pg_sleep(20);\nCOMMIT;\n")
    reader.stdin.close()
    try:
        deadline = time.monotonic() + 10
        while pg.run("SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE usename = 'postgres' AND state = 'active' AND query LIKE '%pg_sleep(20)%' AND pid <> pg_catalog.pg_backend_pid()") != "1":
            assert time.monotonic() < deadline, "the reader of journal.event never started"
            time.sleep(0.05)
        code, _, error = outcome(pg, "journal_maint", "SET statement_timeout = '1s';\n"
                                 "ALTER TABLE journal.event DETACH PARTITION journal_part.event_detaching CONCURRENTLY;\n")
        assert code != 0 and re.search(r"^ERROR:\s+57014:", error, re.M), error
        assert pg.run("SELECT inhdetachpending FROM pg_catalog.pg_inherits WHERE inhrelid = 'journal_part.event_detaching'::regclass") == "t"
    finally:
        pg.run("SELECT pg_catalog.pg_terminate_backend(pid) FROM pg_catalog.pg_stat_activity WHERE usename = 'postgres' AND query LIKE '%pg_sleep(20)%' AND pid <> pg_catalog.pg_backend_pid()")
        reader.wait(timeout=30)


def seed_keys(hour: str) -> str:
    """One row in the leaf of `hour` of each key parent. The hour is read once by the caller and used for the leaves,
    the rows and the interval read later: an hour that ends in between would leave the read without rows."""
    at = f"'{hour}'::timestamptz"
    return (
        f"SELECT journal.lifecycle_create_leaf('dedup_event_key', {at}), journal.lifecycle_create_leaf('dedup_business_key', {at});\n"
        "INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) "
        f"VALUES (gen_random_uuid(), 1, 'row-security-probe-1', {at} + interval '1 second', gen_random_uuid(), '\\x00112233445566778899aabbccddeeff'::bytea, 1, 1, 1);\n"
        "INSERT INTO journal.dedup_business_key (environment_id, name, bk_tag, kid, accepted_at, organization_id, original_event_id) "
        f"VALUES (gen_random_uuid(), 'row-security-probe', '\\x00112233445566778899aabbccddeeff'::bytea, 1, {at} + interval '1 second', gen_random_uuid(), 'row-security-probe-1');\n")


# A lock of the worker (1) and of the cleanup (4), then a value journal_maint may not read, kept where the session can show it.
POLICIES = (
    "ALTER TABLE journal.dedup_event_key ENABLE ROW LEVEL SECURITY;\n"
    "ALTER TABLE journal.dedup_business_key ENABLE ROW LEVEL SECURITY;\n"
    "CREATE POLICY probe_all ON journal.dedup_event_key USING (true);\n"
    "CREATE POLICY probe_all ON journal.dedup_business_key USING (true);\n"
    "CREATE POLICY probe_owner ON journal.dedup_event_key AS RESTRICTIVE FOR SELECT TO journal_owner USING ("
    "pg_catalog.pg_try_advisory_lock(10601, 1) AND pg_catalog.pg_try_advisory_lock(10601, 4) AND pg_catalog.set_config('probe.canary', "
    "(SELECT r.receipt_id::text FROM journal.dataset_bootstrap_receipt r LIMIT 1), false) IS NOT NULL);\n"
    "CREATE POLICY probe_owner ON journal.dedup_business_key AS RESTRICTIVE FOR SELECT TO journal_owner USING (pg_catalog.pg_try_advisory_lock(10601, 3));\n")
NO_POLICIES = (
    "DROP POLICY probe_owner ON journal.dedup_event_key;\nDROP POLICY probe_all ON journal.dedup_event_key;\n"
    "DROP POLICY probe_owner ON journal.dedup_business_key;\nDROP POLICY probe_all ON journal.dedup_business_key;\n"
    "ALTER TABLE journal.dedup_event_key DISABLE ROW LEVEL SECURITY;\nALTER TABLE journal.dedup_business_key DISABLE ROW LEVEL SECURITY;\n")
SAMPLER = "a.usename = 'budget_sampler' AND a.datname = pg_catalog.current_database()"


def wait_for(pg: Any, sql: str, what: str) -> str:
    deadline = time.monotonic() + 15
    while True:
        value = pg.run(sql)
        if value:
            return value
        assert time.monotonic() < deadline, f"row security probe: {what} never happened"
        time.sleep(0.05)


def sampler_under_policy(pg: Any, hour: str) -> tuple[str, str, str]:
    """A sampler session that leads and has read key_stats once, then reads it again under the policies of journal_maint:
    (the keys of class 10601 it holds afterwards, its canary setting, its error lines)."""
    stats = f"SELECT pg_catalog.count(*) FROM journal.key_stats('{hour}'::timestamptz, '{hour}'::timestamptz + interval '1 hour');\n"
    session = subprocess.Popen(pg.cluster.command("budget_sampler", pg.name), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, text=True)
    assert session.stdin is not None
    try:
        # The refused read must not end the session: its locks and its setting are read after it.
        session.stdin.write("\\set ON_ERROR_STOP 0\n\\set VERBOSITY verbose\nSELECT journal.sampler_leader_try();\n" + stats)
        session.stdin.flush()
        # The first read is over (its plan is cached) once the session is idle with the sampler key.
        wait_for(pg, f"SELECT 1 FROM pg_catalog.pg_stat_activity a JOIN pg_catalog.pg_locks l ON l.pid = a.pid WHERE {SAMPLER} AND a.state = 'idle' "
                 "AND a.query LIKE '%key_stats%' AND l.locktype = 'advisory' AND l.classid = 10601 AND l.objid = 5 AND l.granted", "the warmed sampler session")
        pg.run(POLICIES, "journal_maint")
        session.stdin.write(stats + "SELECT 'canary=' || COALESCE(pg_catalog.current_setting('probe.canary', true), 'none');\nSELECT pg_catalog.pg_sleep(3);\n")
        session.stdin.flush()
        wait_for(pg, f"SELECT 1 FROM pg_catalog.pg_stat_activity a WHERE {SAMPLER} AND a.state = 'active' AND a.query LIKE '%pg_sleep(3)%'", "the second read")
        keys = pg.run(f"SELECT pg_catalog.string_agg(l.objid::text, ',' ORDER BY l.objid) FROM pg_catalog.pg_locks l JOIN pg_catalog.pg_stat_activity a ON a.pid = l.pid "
                      f"WHERE {SAMPLER} AND l.locktype = 'advisory' AND l.classid = 10601 AND l.objsubid = 2 AND l.granted")
        output, errors = session.communicate(timeout=30)
    finally:
        if session.poll() is None:
            session.kill()
        pg.run(NO_POLICIES, "journal_maint")
    canary = next((line for line in output.splitlines() if line.strip().startswith("canary=")), "").strip()
    return keys, canary, "\n".join(line for line in errors.splitlines() if line.startswith("ERROR:"))


def row_security(pg: Any) -> None:
    """key_stats refuses a journal_maint row policy with 42501; after 2-40 so does a sampler session with the function SET reset."""
    pg.run("SELECT * FROM journal.bootstrap_dataset()")
    hour = pg.run("SELECT pg_catalog.date_trunc('hour', pg_catalog.now())")
    pg.run(seed_keys(hour), "journal_maint")
    receipt = pg.run("SELECT receipt_id::text FROM journal.dataset_bootstrap_receipt")
    assert pg.run("SELECT receipt_id FROM journal.dataset_bootstrap_receipt", "journal_maint", fail=True), "journal_maint must not read the receipt"
    refused = (
        r"ERROR:\s+42501: query would be affected by row-level security policy for table \"dedup_event_key\"",
        "5",
        "canary=none",
    )
    keys, canary, errors = sampler_under_policy(pg, hour)
    assert re.fullmatch(refused[0], errors), errors
    assert (keys, canary) == refused[1:], (keys, canary, receipt)
    # 2-40: ALTER ROLE budget_sampler SET row_security = off — even without the
    # function SET the session still refuses before the canary runs (no keys 1/3/4,
    # canary stays none; receipt is only what the policy would have written).
    pg.run("ALTER FUNCTION journal.key_stats(timestamptz, timestamptz) RESET row_security")
    keys, canary, errors = sampler_under_policy(pg, hour)
    assert re.fullmatch(refused[0], errors), errors
    assert (keys, canary) == refused[1:], (keys, canary, errors, receipt)
    assert canary != f"canary={receipt}", (canary, receipt)


def run(source: Any, acl: Any) -> str:
    down_up(source.clone("journal_advisory_down_up"), acl)
    reds = red_variants(source.clone("journal_advisory_readback_red"))
    states = cleanup_states(source.clone("journal_advisory_cleanup_states"))
    row_security(source.clone("journal_advisory_row_security"))
    summary = (f"journal-advisory-full: down of the three 2-31 migrations restores direct (10601,3) for ingest_writer, the raw advisory ACL of template1 "
               f"and MR010 on a detached event_detaching, up gives MR004 and the exact ACL; {reds} red readback variants MR010; {states} cleanup leaf "
               "states MR004; a row policy of journal_maint is refused by key_stats (42501, only key 5, no canary) and again after RESET under 2-40 role row_security=off PASS")
    print(summary, flush=True)
    return summary
