"""4-04 S2: billing schema grants and the migration's own down/up on real PostgreSQL.

The exact ACL comes from cp_catalog (policy vs information_schema, sensitive
negatives for every login role). Here: the behaviour behind those grants —
who may write which billing row, what cp_readonly and cp_janitor cannot read,
and that the down refuses an active billing_write pause.
"""
from __future__ import annotations

import hashlib
import re
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/postgres/202612100001_billing_schema"
TABLES = ("webhook_inbox", "checkout", "provider_outbox", "billing_rate", "billing_idempotency")
PAID_TIERS = "paid_100k:100000:10000,paid_1m:1000000:100000,paid_5m:5000000:500000,paid_10m:10000000:1000000"
HASH = "decode(repeat('ab',32),'hex')"


def ident() -> str:
    return str(uuid.uuid4())


def denied(pg, sql: str, role: str) -> None:
    error = pg.run(sql, role, fail=True)
    assert "permission denied" in error, (role, sql, error)


def returning(pg, sql: str, role: str) -> str:
    """psql prints the command tag after a RETURNING row; keep the value."""
    return pg.run(sql, role).splitlines()[0]


def seed_organization(pg) -> str:
    user, organization = ident(), ident()
    pg.run(
        f"BEGIN; INSERT INTO public.\"user\"(id) VALUES('{user}');"
        f" INSERT INTO organization(id,name,created_by,trial_eligible) VALUES('{organization}','Billing S2','{user}',true);"
        f" INSERT INTO membership(organization_id,user_id,role) VALUES('{organization}','{user}','owner'); COMMIT;"
    )
    return organization


def catalog(pg) -> None:
    rows = pg.run(
        "SELECT string_agg(id||':'||included_events||':'||staging_limit,',' ORDER BY included_events)"
        " FROM plan WHERE id LIKE 'paid\\_%' AND stop_point_pct=120 AND trusted_stop_pct=150"
        " AND tolerance=20000 AND self_serve AND price_minor IS NULL AND currency IS NULL AND provider_price_ref IS NULL",
        "cp_api",
    )
    assert rows == PAID_TIERS, rows
    assert pg.run("SELECT count(*) FROM plan WHERE id IN ('trial','internal') AND price_minor IS NULL", "cp_readonly") == "2"


def api_writes(pg, organization: str) -> tuple[str, str]:
    pg.run(
        f"INSERT INTO webhook_inbox(provider,provider_event_id,payload_hash) VALUES('fake','evt-{organization}',{HASH});"
        f" UPDATE webhook_inbox SET processed_at=now() WHERE provider_event_id='evt-{organization}';"
        f" INSERT INTO billing_rate(organization_id,kind) VALUES('{organization}','mutation');"
        f" UPDATE organization SET autodelete_warned_at=now() WHERE id='{organization}';"
        f" INSERT INTO subscription(organization_id,plan_id,state,provider,provider_ref) VALUES('{organization}','paid_1m','active','fake','sub_ref');"
        f" UPDATE subscription SET scheduled_plan_id='paid_100k' WHERE organization_id='{organization}'",
        "cp_api",
    )
    checkout = returning(
        pg,
        f"INSERT INTO checkout(organization_id,plan_id,provider,provider_session_ref,url,expires_at)"
        f" VALUES('{organization}','paid_1m','fake','cs_ref','http://127.0.0.1:1/checkout/cs_ref',now()+interval '1 hour') RETURNING id",
        "cp_api",
    )
    pg.run(
        f"INSERT INTO billing_idempotency(organization_id,key,operation,request_hash,checkout_id)"
        f" VALUES('{organization}','{ident()}','createCheckout',{HASH},'{checkout}')",
        "cp_api",
    )
    outbox = returning(
        pg,
        f"INSERT INTO provider_outbox(organization_id,kind,provider,provider_ref)"
        f" VALUES('{organization}','cancel_at_period_end','fake','sub_ref') RETURNING id",
        "cp_api",
    )
    pg.run(f"UPDATE provider_outbox SET state='done',done_at=now() WHERE id='{outbox}'", "cp_api")
    pg.run(f"UPDATE checkout SET state='completed',url=NULL,terminal_at=now() WHERE id='{checkout}'", "cp_api")
    # The API never deletes billing rows, and never updates rate or idempotency rows.
    for table in TABLES:
        denied(pg, f"DELETE FROM {table}", "cp_api")
    denied(pg, "UPDATE billing_rate SET kind='preview'", "cp_api")
    denied(pg, "UPDATE billing_idempotency SET operation='changePlan'", "cp_api")
    return checkout, outbox


def readonly_reads(pg) -> None:
    for sql in (
        "SELECT provider_ref FROM subscription LIMIT 0",
        "SELECT provider_session_ref FROM checkout LIMIT 0",
        "SELECT url FROM checkout LIMIT 0",
        "SELECT provider_ref FROM provider_outbox LIMIT 0",
        "SELECT * FROM checkout LIMIT 0",
    ):
        denied(pg, sql, "cp_readonly")
    pg.run(
        "SELECT provider,scheduled_plan_id FROM subscription LIMIT 0;"
        " SELECT id,state,error_code,expires_at,terminal_at FROM checkout LIMIT 0;"
        " SELECT id,kind,state,attempts,last_error_code FROM provider_outbox LIMIT 0;"
        " SELECT * FROM webhook_inbox LIMIT 0; SELECT * FROM billing_rate LIMIT 0;"
        " SELECT * FROM billing_idempotency LIMIT 0; SELECT autodelete_warned_at FROM organization LIMIT 0;"
        " SELECT price_minor,currency,provider_price_ref FROM plan LIMIT 0",
        "cp_readonly",
    )
    for table in TABLES:
        denied(pg, f"DELETE FROM {table}", "cp_readonly")


def janitor_scope(pg, checkout: str, outbox: str) -> None:
    for sql in (
        "SELECT payload_hash FROM webhook_inbox LIMIT 0",
        "SELECT organization_id FROM checkout LIMIT 0",
        "SELECT url FROM checkout LIMIT 0",
        "SELECT provider_ref FROM provider_outbox LIMIT 0",
        "SELECT organization_id FROM billing_rate LIMIT 0",
        "SELECT request_hash FROM billing_idempotency LIMIT 0",
        "UPDATE checkout SET url=NULL",
        "INSERT INTO billing_rate(organization_id,kind) VALUES(gen_random_uuid(),'preview')",
    ):
        denied(pg, sql, "cp_janitor")
    pg.run(
        "DELETE FROM webhook_inbox WHERE processed_at < now() - interval '90 days';"
        " DELETE FROM billing_idempotency WHERE created_at < now() - interval '24 hours';"
        f" DELETE FROM checkout WHERE id='{checkout}' AND state<>'pending' AND terminal_at < now() - interval '90 days';"
        f" DELETE FROM provider_outbox WHERE id='{outbox}' AND state='done' AND done_at < now() - interval '30 days';"
        " DELETE FROM billing_rate WHERE created_at < now() - interval '1 hour'",
        "cp_janitor",
    )


def foreign_roles(pg, organization: str) -> None:
    for role in ("cp_ingest", "cp_collector", "cp_operator_cli", "salt_rotator", "ledger_writer"):
        for table in TABLES:
            denied(pg, f"SELECT 1 FROM {table} LIMIT 0", role)
    denied(pg, f"INSERT INTO provider_outbox(organization_id,kind,provider,provider_ref) VALUES('{organization}','cancel_now','fake','x')", "cp_operator_cli")
    denied(pg, "UPDATE organization SET autodelete_warned_at=now()", "cp_operator_cli")
    assert pg.run(f"SELECT autodelete_warned_at IS NOT NULL FROM organization WHERE id='{organization}'", "cp_collector") == "t"
    tables = ",".join(f"'{table}'" for table in TABLES)
    untouched = pg.run(
        "SELECT count(*) FROM information_schema.role_table_grants WHERE table_schema='public'"
        f" AND grantee IN ('cp_deletion_runner','cp_failover','cp_restore') AND table_name IN ({tables})"
    )
    assert untouched == "0", "4-06/4-07 roles must stay without billing table grants"
    # 4-07 S3: quarantine is cp_failover's only billing right, S(- provider_ref) U(state).
    columns = pg.run(
        "SELECT string_agg(DISTINCT grantee||'.'||table_name, ',') FROM information_schema.role_column_grants"
        " WHERE table_schema='public' AND grantee IN ('cp_deletion_runner','cp_failover','cp_restore')"
        f" AND table_name IN ({tables})"
    )
    assert columns == "cp_failover.provider_outbox", columns
    assert pg.run(
        "SELECT has_column_privilege('cp_failover','public.provider_outbox','provider_ref','SELECT'),"
        " has_column_privilege('cp_failover','public.provider_outbox','state','UPDATE'),"
        " has_column_privilege('cp_failover','public.provider_outbox','attempts','UPDATE')"
    ) == "f\tt\tf"


def maintenance_pause(pg) -> None:
    error = pg.run("INSERT INTO maintenance_pause(job,reason) VALUES('billing_writes','typo')", fail=True)
    assert "maintenance_pause_job_check" in error, error
    pg.run("INSERT INTO maintenance_pause(job,reason) VALUES('billing_write','s2 restore')")
    try:
        assert pg.run("SELECT job FROM maintenance_pause WHERE job='billing_write'", "cp_api") == "billing_write"
        error = pg.run("BEGIN;\n" + MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;", fail=True)
        assert "billing_write row" in error, error
        assert pg.run("SELECT to_regclass('public.checkout') IS NOT NULL") == "t", "refused down changed the schema"
    finally:
        pg.run("DELETE FROM maintenance_pause WHERE job='billing_write'")


def billing_grants(pg) -> None:
    organization = seed_organization(pg)
    catalog(pg)
    checkout, outbox = api_writes(pg, organization)
    readonly_reads(pg)
    janitor_scope(pg, checkout, outbox)
    foreign_roles(pg, organization)
    maintenance_pause(pg)
    # Release the paid tier references so the full DOWN of the gate can run.
    pg.run(f"DELETE FROM subscription WHERE organization_id='{organization}'")
    print("cp-behavior: 4-04 S2 billing grants (api/janitor/readonly/foreign roles), paid tiers, billing_write pause and refused down PASS")


def billing_down_up(pg) -> None:
    """The billing down restores the 1-03/2-03 shape; a second up restores 4-04."""
    shape = (
        "SELECT (SELECT count(*) FROM pg_attribute WHERE attrelid IN ('public.organization'::regclass,'public.plan'::regclass,'public.subscription'::regclass) AND attnum>0 AND NOT attisdropped),"
        " (SELECT count(*) FROM plan), pg_get_constraintdef((SELECT oid FROM pg_constraint WHERE conname='maintenance_pause_job_check'))"
    )
    up_shape = pg.run(shape)
    pg.run("BEGIN;\n" + MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        assert pg.run(
            "SELECT " + ",".join(f"to_regclass('public.{table}') IS NULL" for table in TABLES)
        ) == "\t".join(["t"] * len(TABLES)), "down left a billing table"
        assert pg.run("SELECT count(*) FROM pg_attribute WHERE attrelid='public.organization'::regclass AND attname='autodelete_warned_at' AND NOT attisdropped") == "0"
        assert pg.run("SELECT count(*) FROM plan WHERE id LIKE 'paid\\_%'") == "0"
        error = pg.run("INSERT INTO maintenance_pause(job,reason) VALUES('billing_write','after down')", fail=True)
        assert "maintenance_pause_job_check" in error, error
        assert pg.run(shape) != up_shape
    finally:
        pg.run("BEGIN;\n" + MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(shape) == up_shape, "billing up after down differs from the first up"
    print("cp-migrations: 4-04 S2 billing up -> down -> up restores tables, columns, tiers and the pause CHECK PASS")


LIFECYCLE = ROOT / "migrations/postgres/202612100002_billing_lifecycle"
# The body each function had before 4-04 S4, by the migration that wrote it.
PREVIOUS_BODIES = {
    "lifecycle_subscription_resumed": "202611130002_cp_functions",
    "lifecycle_schedule": "202611130010_lifecycle_schedule_outbox_order",
    "ledger_expire": "202612080110_ledger_expire",
}
RESUMED = "public.lifecycle_subscription_resumed(uuid,uuid)"


def body_md5(migration: str, name: str) -> str:
    text = (ROOT / f"migrations/postgres/{migration}.up.sql").read_text()
    match = re.search(
        rf"CREATE (?:OR REPLACE )?FUNCTION public\.{name}\(.*?AS \$function\$(.*?)\$function\$;", text, re.S
    )
    assert match, (migration, name)
    return hashlib.md5(match.group(1).encode()).hexdigest()


def lifecycle_down_up(pg) -> None:
    """The S4 down restores the previous bodies and the zero-EXECUTE stub; up returns S4."""
    sources = (
        "SELECT string_agg(md5(prosrc),',' ORDER BY proname) FROM pg_proc WHERE pronamespace='public'::regnamespace"
        " AND proname IN (" + ",".join(f"'{name}'" for name in PREVIOUS_BODIES) + ")"
    )
    granted = f"SELECT has_function_privilege('cp_api','{RESUMED}','EXECUTE')"
    live = pg.run(sources)
    assert pg.run(granted) == "t", "S4 grants EXECUTE on the resumed reset to cp_api"
    pg.run("BEGIN;\n" + LIFECYCLE.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        previous = ",".join(body_md5(PREVIOUS_BODIES[name], name) for name in sorted(PREVIOUS_BODIES))
        assert pg.run(sources) == previous, "down did not restore the previous bodies"
        assert pg.run(granted) == "f", "down left EXECUTE for cp_api"
        error = pg.run(f"SELECT {RESUMED.replace('uuid,uuid', 'NULL::uuid,NULL::uuid')}", "cp_api", fail=True)
        assert "permission denied" in error, error
    finally:
        pg.run("BEGIN;\n" + LIFECYCLE.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(sources) == live and pg.run(granted) == "t", "up after down differs from the first up"
    print("cp-migrations: 4-04 S4 lifecycle bodies up -> down (1-03 stub, no EXECUTE, prior bodies) -> up PASS")
