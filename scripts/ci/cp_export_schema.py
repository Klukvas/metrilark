"""4-06 S1: the export/deletion expand migration's own down/up on real PostgreSQL.

The behaviour behind the widened constraints (`too_large`, a deleted letter
without its budget HMAC and every other kind still refused) is the storage
integration tests' job; here the down must give back the exact 1-03 shape and
a second up the exact 4-06 shape. 4-06 S2: the export_open migration's down
gives back the 1-03 stub without the A-1/D-6 column grants. 4-06 S3: the
cp_deletion_runner grants migration goes back to a NOLOGIN role without grants.
4-06 S4: the fence migration's down gives back both stage-1 stubs and drops
the internal fence helper. 4-06 S6: the operator migration's down gives back
the stage-1 stubs of the CLI cancel and the break-glass fence.
"""
from __future__ import annotations

import hashlib
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/postgres/202612150001_export_deletion_schema"
OPEN_MIGRATION = ROOT / "migrations/postgres/202612160001_export_open"
RUNNER_MIGRATION = ROOT / "migrations/postgres/202612160002_deletion_runner_grants"
RUNNER_EVENT_MIGRATION = ROOT / "migrations/postgres/202612160006_deletion_runner_lifecycle_event"
RUNNER_TIMES_MIGRATION = ROOT / "migrations/postgres/202612160011_deletion_runner_export_times"
# Stage 5 P2: adds deletion_job.last_failed_at with the runner's S/U on it. The
# S3 down's REVOKE ALL on deletion_job takes column grants with it, so a real
# rollback through S3 passes this migration first and a re-up re-applies it.
RUNNER_FAILURE_MIGRATION = ROOT / "migrations/postgres/202612200003_deletion_job_last_failed_at"
# Every migration after RUNNER_MIGRATION that grants the runner a table or column
# right, oldest first. The S3 down leaves the runner with no grant, so the
# harness undoes each of these before it (newest first, with its own assertions
# in deletion_runner_*_down) and re-applies them in this order after the re-up.
# scripts/ci/cp_later_grants.py fails offline (cp_schema.py --source-only) when a
# newer migration grants to the runner and is missing here.
RUNNER_LATER_GRANT_MIGRATIONS = (RUNNER_EVENT_MIGRATION, RUNNER_TIMES_MIGRATION, RUNNER_FAILURE_MIGRATION)
# Migrations the scan reports that leave no table or column grant behind: {stem: reason}.
RUNNER_GRANT_ALLOW: dict[str, str] = {}
FENCE_MIGRATION = ROOT / "migrations/postgres/202612160003_lifecycle_fence"
FENCE_FUNCTIONS = {"lifecycle_fence": "uuid", "lifecycle_cancel_from_copy": "uuid,bigint,timestamptz"}
OPERATOR_MIGRATION = ROOT / "migrations/postgres/202612160004_lifecycle_operator"
OPERATOR_FUNCTIONS = {"lifecycle_cancel_operator": "uuid,text", "lifecycle_fence_break_glass": "text,uuid,text"}
ADVANCE_MIGRATION = ROOT / "migrations/postgres/202612160005_lifecycle_advance"
RUNNER_FUNCTIONS = ("lifecycle_fence(uuid)", "lifecycle_advance(uuid,text)", "lifecycle_cancel_from_copy(uuid,bigint,timestamptz)")
STUBS = ROOT / "migrations/postgres/202611130002_cp_functions.up.sql"
# 4-06 S2 (A-1, D-6): the column grants the export_open migration owns.
OPEN_GRANTS = (
    ("cp_api", "expires_at", "UPDATE"),
    ("cp_janitor", "size_bytes", "SELECT"),
    ("cp_janitor", "finished_at", "UPDATE"),
    ("cp_janitor", "object_key", "UPDATE"),
)
INDEXES = ("export_organization_created", "export_state_created")
SHAPE = (
    "SELECT pg_get_constraintdef((SELECT oid FROM pg_constraint WHERE conname='export_error_code_check')),"
    " (SELECT count(*) FROM pg_constraint WHERE conname='notification_outbox_recipient_limit_hmac_required'),"
    " (SELECT attnotnull FROM pg_attribute WHERE attrelid='public.notification_outbox'::regclass AND attname='recipient_limit_hmac'),"
    " (SELECT string_agg(indexname, ',' ORDER BY indexname) FROM pg_indexes WHERE schemaname='public' AND indexname IN ("
    + ",".join(f"'{name}'" for name in INDEXES)
    + "))"
)


def export_deletion_down_up(pg) -> None:
    up_shape = pg.run(SHAPE).split("\t")
    assert "'too_large'" in up_shape[0], up_shape
    assert up_shape[1:] == ["1", "f", ",".join(INDEXES)], up_shape
    pg.run("BEGIN;\n" + MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        down_shape = pg.run(SHAPE).split("\t")
        assert "too_large" not in down_shape[0] and "'internal_error'" in down_shape[0], down_shape
        assert down_shape[1:] == ["0", "t", ""], down_shape
    finally:
        pg.run("BEGIN;\n" + MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(SHAPE).split("\t") == up_shape, "export/deletion up after down differs from the first up"
    print("cp-migrations: 4-06 S1 export/deletion up -> down -> up restores error_code, the HMAC rule and indexes PASS")


def export_open_down_up(pg) -> None:
    """The S2 down restores the 1-03 stub byte for byte and drops only its grants."""
    source = "SELECT md5(prosrc) FROM pg_proc WHERE oid='public.export_open(uuid,uuid)'::regprocedure"
    grants = "SELECT " + ",".join(
        f"has_column_privilege('{role}','public.export','{column}','{privilege}')"
        for role, column, privilege in OPEN_GRANTS
    )
    executable = "SELECT has_function_privilege('cp_api','public.export_open(uuid,uuid)','EXECUTE')"
    stub = re.search(
        r"CREATE FUNCTION public\.export_open\(.*?AS \$function\$(.*?)\$function\$;", STUBS.read_text(), re.S
    )
    assert stub, "1-03 export_open stub not found"
    live = pg.run(source)
    assert pg.run(grants) == "\t".join(["t"] * len(OPEN_GRANTS)), "S2 grants are missing"
    pg.run("BEGIN;\n" + OPEN_MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        assert pg.run(source) == hashlib.md5(stub[1].encode()).hexdigest(), "down did not restore the 1-03 stub"
        assert pg.run(grants) == "\t".join(["f"] * len(OPEN_GRANTS)), "down left an S2 grant"
        assert pg.run(executable) == "t", "down must keep the 1-03 EXECUTE of cp_api"
        error = pg.run("SELECT public.export_open(NULL::uuid,NULL::uuid)", "cp_api", fail=True)
        assert "not available in this stage" in error, error
    finally:
        pg.run("BEGIN;\n" + OPEN_MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(source) == live, "export_open up after down differs from the first up"
    assert pg.run(grants) == "\t".join(["t"] * len(OPEN_GRANTS)), "up after down lost an S2 grant"
    print("cp-migrations: 4-06 S2 export_open up -> down (1-03 stub, A-1/D-6 grants revoked, EXECUTE kept) -> up PASS")


def deletion_runner_down_up(pg) -> None:
    """The S3 down leaves cp_deletion_runner NOLOGIN without any grant; up restores it.

    Runs after the billing down/up, which re-creates organization.autodelete_warned_at
    without the runner's column grant (4-04 predates the role); this up re-grants it,
    as the real ordered migration does.
    """
    state = (
        "SELECT rolcanlogin,has_schema_privilege('cp_deletion_runner','public','USAGE'),"
        " (SELECT count(*) FROM information_schema.role_column_grants WHERE grantee='cp_deletion_runner'),"
        " (SELECT count(*) FROM information_schema.role_table_grants WHERE grantee='cp_deletion_runner'),"
        + ",".join(f"has_function_privilege('cp_deletion_runner','public.{name}','EXECUTE')" for name in RUNNER_FUNCTIONS)
        + " FROM pg_roles WHERE rolname='cp_deletion_runner'"
    )
    # Reverse order: the stage 5 failure moment, the S19 export moments, then
    # the S13 lifecycle_event grant go first, as a real rollback would.
    failure_grant = deletion_runner_failure_down(pg)
    times_grant = deletion_runner_times_down(pg)
    event_grant = deletion_runner_event_down(pg)
    pg.run("BEGIN;\n" + RUNNER_MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        assert pg.run(state).split("\t") == ["f", "f", "0", "0", "f", "f", "f"], pg.run(state)
        error = pg.run("SELECT 1", "cp_deletion_runner", fail=True)
        assert "not permitted to log in" in error, error
    finally:
        pg.run("BEGIN;\n" + RUNNER_MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
        for migration in RUNNER_LATER_GRANT_MIGRATIONS:
            pg.run("BEGIN;\n" + migration.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(event_grant) == "6", "up after down lost the S13 lifecycle_event columns"
    assert pg.run(times_grant) == "2", "up after down lost the S19 export moments"
    assert pg.run(failure_grant) == "2", "up after down lost the stage 5 last_failed_at grants"
    login, usage, columns, tables, *execute = pg.run(state).split("\t")
    assert [login, usage, *execute] == ["t"] * 5, pg.run(state)
    assert int(columns) > 0 and int(tables) > 0, (columns, tables)
    assert pg.run("SELECT session_user", "cp_deletion_runner") == "cp_deletion_runner"
    print("cp-migrations: 4-06 S3+S13+S19 deletion runner up -> down (NOLOGIN, no grants, no EXECUTE) -> up PASS")


def deletion_runner_failure_down(pg) -> str:
    """The stage 5 down drops deletion_job.last_failed_at and its grants; the rest stays.

    Returns the query counting the runner's S/U on that column, for the caller's check after up."""
    failure_grant = (
        "SELECT count(*) FROM information_schema.column_privileges WHERE grantee='cp_deletion_runner'"
        " AND table_name='deletion_job' AND column_name='last_failed_at'"
    )
    others = (
        "SELECT count(*) FROM information_schema.column_privileges WHERE grantee='cp_deletion_runner'"
        " AND NOT (table_name='deletion_job' AND column_name='last_failed_at')"
    )
    assert pg.run(failure_grant) == "2", pg.run(failure_grant)
    before = pg.run(others)
    pg.run("BEGIN;\n" + RUNNER_FAILURE_MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    assert pg.run(failure_grant) == "0", "stage 5 down left a last_failed_at grant"
    assert pg.run(others) == before, "stage 5 down touched another runner grant"
    return failure_grant


def deletion_runner_times_down(pg) -> str:
    """The S19 down removes only U(expires_at, finished_at) on export; the rest stays.

    Returns the query counting those two columns, for the caller's check after up."""
    times_grant = (
        "SELECT count(*) FROM information_schema.column_privileges WHERE grantee='cp_deletion_runner'"
        " AND table_name='export' AND privilege_type='UPDATE' AND column_name IN ('expires_at','finished_at')"
    )
    others = (
        "SELECT count(*) FROM information_schema.column_privileges WHERE grantee='cp_deletion_runner'"
        " AND NOT (table_name='export' AND privilege_type='UPDATE' AND column_name IN ('expires_at','finished_at'))"
    )
    assert pg.run(times_grant) == "2", pg.run(times_grant)
    before = pg.run(others)
    pg.run("BEGIN;\n" + RUNNER_TIMES_MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    assert pg.run(times_grant) == "0", "S19 down left an export moment"
    assert pg.run(others) == before, "S19 down touched another runner grant"
    return times_grant


def deletion_runner_event_down(pg) -> str:
    """The S13 down removes only the six lifecycle_event columns; the S3 grants stay.

    Returns the query counting those columns, for the caller's check after up."""
    event_grant = (
        "SELECT count(*) FROM information_schema.column_privileges WHERE grantee='cp_deletion_runner'"
        " AND table_name='lifecycle_event' AND privilege_type='SELECT'"
    )
    others = (
        "SELECT count(*) FROM information_schema.role_column_grants WHERE grantee='cp_deletion_runner'"
        " AND table_name<>'lifecycle_event'"
    )
    assert pg.run(event_grant) == "6", pg.run(event_grant)
    before = pg.run(others)
    pg.run("BEGIN;\n" + RUNNER_EVENT_MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    assert pg.run(event_grant) == "0", "S13 down left a lifecycle_event column"
    assert pg.run(others) == before, "S13 down touched an S3 grant"
    return event_grant


def lifecycle_fence_down_up(pg) -> None:
    """The S4 down restores both stage-1 stubs byte for byte, keeps the runner's
    EXECUTE and drops the helper; a second up gives back the same bodies."""
    sources = "SELECT " + ",".join(
        f"max(md5(prosrc)) FILTER (WHERE oid='public.{name}({args})'::regprocedure)" for name, args in FENCE_FUNCTIONS.items()
    ) + ",count(*) FILTER (WHERE proname='lifecycle_fence_effects') FROM pg_proc"
    executable = "SELECT " + ",".join(
        f"has_function_privilege('cp_deletion_runner','public.{name}({args})','EXECUTE')" for name, args in FENCE_FUNCTIONS.items()
    )
    stubs = []
    for name in FENCE_FUNCTIONS:
        stub = re.search(rf"CREATE FUNCTION public\.{name}\(.*?AS \$function\$(.*?)\$function\$;", STUBS.read_text(), re.S)
        assert stub, f"stage-1 {name} stub not found"
        stubs.append(hashlib.md5(stub[1].encode()).hexdigest())
    live = pg.run(sources).split("\t")
    assert live[-1] == "1" and live[:-1] != stubs, live
    pg.run("BEGIN;\n" + FENCE_MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        assert pg.run(sources).split("\t") == [*stubs, "0"], "down did not restore the stubs or left the helper"
        assert pg.run(executable) == "t\tt", "down must keep the runner's EXECUTE"
        error = pg.run("SELECT public.lifecycle_fence(NULL::uuid)", "cp_deletion_runner", fail=True)
        assert "not available in this stage" in error, error
    finally:
        pg.run("BEGIN;\n" + FENCE_MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(sources).split("\t") == live, "fence bodies after down -> up differ from the first up"
    assert pg.run(executable) == "t\tt", "up after down lost the runner's EXECUTE"
    print("cp-migrations: 4-06 S4 lifecycle fence up -> down (stage-1 stubs, no helper, EXECUTE kept) -> up PASS")


def lifecycle_operator_down_up(pg) -> None:
    """The S6 down restores both stage-1 stubs byte for byte and keeps the
    operator's EXECUTE; a second up gives back the same bodies."""
    sources = "SELECT " + ",".join(
        f"(SELECT md5(prosrc) FROM pg_proc WHERE oid='public.{name}({args})'::regprocedure)" for name, args in OPERATOR_FUNCTIONS.items()
    )
    executable = "SELECT " + ",".join(
        f"has_function_privilege('cp_operator_cli','public.{name}({args})','EXECUTE')" for name, args in OPERATOR_FUNCTIONS.items()
    )
    stubs = []
    for name in OPERATOR_FUNCTIONS:
        stub = re.search(rf"CREATE FUNCTION public\.{name}\(.*?AS \$function\$(.*?)\$function\$;", STUBS.read_text(), re.S)
        assert stub, f"stage-1 {name} stub not found"
        stubs.append(hashlib.md5(stub[1].encode()).hexdigest())
    live = pg.run(sources).split("\t")
    assert all(body != stub for body, stub in zip(live, stubs)), live
    pg.run("BEGIN;\n" + OPERATOR_MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        assert pg.run(sources).split("\t") == stubs, "down did not restore the stubs"
        assert pg.run(executable) == "t\tt", "down must keep the operator's EXECUTE"
        error = pg.run("SELECT public.lifecycle_cancel_operator(NULL::uuid,NULL::text)", "cp_operator_cli", fail=True)
        assert "not available in this stage" in error, error
    finally:
        pg.run("BEGIN;\n" + OPERATOR_MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(sources).split("\t") == live, "operator bodies after down -> up differ from the first up"
    assert pg.run(executable) == "t\tt", "up after down lost the operator's EXECUTE"
    print("cp-migrations: 4-06 S6 lifecycle operator up -> down (stage-1 stubs, EXECUTE kept) -> up PASS")


def lifecycle_advance_down_up(pg) -> None:
    """The S5 down restores the stage-1 advance stub byte for byte and keeps the
    runner's EXECUTE; a second up gives back the same body."""
    source = "SELECT md5(prosrc) FROM pg_proc WHERE oid='public.lifecycle_advance(uuid,text)'::regprocedure"
    executable = "SELECT has_function_privilege('cp_deletion_runner','public.lifecycle_advance(uuid,text)','EXECUTE')"
    stub = re.search(r"CREATE FUNCTION public\.lifecycle_advance\(.*?AS \$function\$(.*?)\$function\$;", STUBS.read_text(), re.S)
    assert stub, "stage-1 lifecycle_advance stub not found"
    stub_md5 = hashlib.md5(stub[1].encode()).hexdigest()
    live = pg.run(source)
    assert live != stub_md5, live
    pg.run("BEGIN;\n" + ADVANCE_MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        assert pg.run(source) == stub_md5, "down did not restore the stub"
        assert pg.run(executable) == "t", "down must keep the runner's EXECUTE"
        error = pg.run("SELECT public.lifecycle_advance(NULL::uuid,NULL::text)", "cp_deletion_runner", fail=True)
        assert "not available in this stage" in error, error
    finally:
        pg.run("BEGIN;\n" + ADVANCE_MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(source) == live, "advance body after down -> up differs from the first up"
    assert pg.run(executable) == "t", "up after down lost the runner's EXECUTE"
    print("cp-migrations: 4-06 S5 lifecycle advance up -> down (stage-1 stub, EXECUTE kept) -> up PASS")
