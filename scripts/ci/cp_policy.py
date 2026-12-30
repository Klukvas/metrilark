#!/usr/bin/env python3
"""Generate stage-1 ACLs from the versioned, normalized model policy.

All S/I/U grants are column grants: adding a column never silently widens one.
The explicit classification is independent of the DDL inventory. New columns,
unclassified columns, and sensitive SELECT outside its allowlist fail closed.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
POLICY = ROOT / "scripts/ci/cp_policy.json"
MANIFEST = ROOT / "migrations/postgres/schema_manifest.json"
UP = ROOT / "migrations/postgres/202611130003_cp_grants.up.sql"
DOWN = ROOT / "migrations/postgres/202611130003_cp_grants.down.sql"
PRIVILEGES = {"S": "SELECT", "I": "INSERT", "U": "UPDATE", "D": "DELETE"}


def quote(name: str) -> str:
    if not name.replace("_", "").isalnum():
        raise ValueError(f"invalid policy identifier: {name}")
    return '"' + name + '"'


def load() -> tuple[dict, dict]:
    return json.loads(POLICY.read_text()), json.loads(MANIFEST.read_text())


def columns(manifest: dict) -> dict[str, list[str]]:
    return {
        table: list(value["columns"]) for table, value in manifest["tables"].items()
    }


def expand(policy: dict, manifest: dict) -> set[tuple[str, str, str, str]]:
    schema = columns(manifest)
    for key in policy["sensitive_reads"]:
        table, column = key.split(".")
        if table not in schema or column not in schema[table]:
            raise ValueError(f"unknown sensitive registry column: {key}")
    classified = {
        table: set(policy["ordinary_columns"].get(table, []))
        | {
            key.split(".", 1)[1]
            for key in policy["sensitive_reads"]
            if key.startswith(table + ".")
        }
        for table in schema
    }
    if set(policy["ordinary_columns"]) != set(schema):
        raise ValueError("table classification differs from manifest")
    for table, actual in schema.items():
        if set(actual) != classified[table]:
            raise ValueError(
                f"unclassified or stale columns: {table}: {set(actual) ^ classified[table]}"
            )
        if set(policy["ordinary_columns"][table]) & {
            key.split(".")[1]
            for key in policy["sensitive_reads"]
            if key.startswith(table + ".")
        }:
            raise ValueError(f"ordinary/sensitive overlap: {table}")
    result = set()
    for role, tables in policy["grants"].items():
        if role not in policy["login_roles"]:
            raise ValueError(f"future/non-application grant: {role}")
        for table, operations in tables.items():
            if table not in schema:
                raise ValueError(f"unknown grant table: {table}")
            for operation, selector in operations.items():
                if operation not in PRIVILEGES:
                    raise ValueError(f"unsupported privilege: {operation}")
                selected = (
                    set(schema[table])
                    if selector == "*"
                    else (
                        set(schema[table]) - set(selector["except"])
                        if isinstance(selector, dict)
                        else set(selector)
                    )
                )
                mentioned = (
                    set(selector["except"]) if isinstance(selector, dict) else selected
                )
                if not mentioned <= set(schema[table]):
                    raise ValueError(
                        f"unknown grant column: {role}/{table}/{operation}"
                    )
                for column in sorted(selected):
                    key = f"{table}.{column}"
                    if (
                        operation == "S"
                        and key in policy["sensitive_reads"]
                        and role not in policy["sensitive_reads"][key]
                    ):
                        raise ValueError(f"sensitive read widening: {role}/{key}")
                    if (
                        operation in {"I", "U"}
                        and key == "notification_outbox.terminal_at"
                    ):
                        raise ValueError("terminal_at is DB-owned")
                    result.add(
                        (
                            role,
                            table,
                            PRIVILEGES[operation],
                            "*" if operation == "D" else column,
                        )
                    )
    return result


ADDITIVE_COLUMN_MIGRATIONS = {
    "202611130007_janitor_invitation_expiry",
    "202611130008_environment_hostname_filter_grant",
    "202611200001_ingest_plan",
    "202612080401_operator_cli_maintenance_pause",
    "202612080500_goals_funnels",
    "202612100001_billing_schema",
    "202612160001_export_open",
    "202612190001_probe_settings",
    "202612200003_deletion_job_last_failed_at",
}
STAGE1_ROLES = ["cp_api", "cp_janitor", "cp_operator_cli", "cp_readonly"]
# Stage-1 role EXECUTE granted by the function's own later migration, not 003:
# usage_adjustment_insert -> cp_operator_cli in 202612080111 (3-03 S7);
# lifecycle_subscription_resumed -> cp_api in 202612100002 (4-04 S4, G4).
ADDITIVE_FUNCTIONS = {
    "organization_trial_version",
    "project_materialize_timezone",
    "usage_adjustment_insert",
    "lifecycle_subscription_resumed",
}
ADDITIVE_TABLES = {
    "user_identity": "202612300001_user_identity",
    "api_read_token": "202612290001_api_read_token",
    "email_bounce_cursor": "202612190002_email_bounce_cursor",
    "email_suppression": "202611130004_email_suppression",
    "plan": "202611200001_ingest_plan",
    "plan_version": "202611200001_ingest_plan",
    "subscription": "202611300001_quota_billing",
    "plan_window_credit": "202611300001_quota_billing",
    "quota_state": "202611300001_quota_billing",
    "quota_state_project": "202611300001_quota_billing",
    "quota_notice": "202611300001_quota_billing",
    "quota_anomaly": "202611300001_quota_billing",
    "quota_window_close": "202611300001_quota_billing",
    "quota_mirror_flush": "202611300001_quota_billing",
    "ledger_cursor": "202611300002_quota_ledger",
    "ledger_ordinary_seal": "202611300002_quota_ledger",
    "usage_open": "202611300002_quota_ledger",
    "usage_ledger": "202611300002_quota_ledger",
    "usage_adjustment": "202611300002_quota_ledger",
    "ledger_ordinary_seal_violation": "202611300002_quota_ledger",
    "ledger_gap": "202611300002_quota_ledger",
    "ledger_restore_gap_operation": "202611300002_quota_ledger",
    "ledger_rebase_operation": "202612080107_ledger_set_epoch",
    "event_name_registry": "202612070002_event_name_registry",
    "diagnostic_token": "202612080300_diagnostics_tables",
    "ingest_outcome_hourly": "202612080300_diagnostics_tables",
    "ingest_last": "202612080300_diagnostics_tables",
    "ingest_outcome_flush": "202612080300_diagnostics_tables",
    "sdk_release": "202612080300_diagnostics_tables",
    "sdk_version_seen": "202612080300_diagnostics_tables",
    "sdk_seen_flush": "202612080300_diagnostics_tables",
    "goal": "202612080500_goals_funnels",
    "funnel": "202612080500_goals_funnels",
    "webhook_inbox": "202612100001_billing_schema",
    "checkout": "202612100001_billing_schema",
    "provider_outbox": "202612100001_billing_schema",
    "billing_rate": "202612100001_billing_schema",
    "billing_idempotency": "202612100001_billing_schema",
}


def additive_column_grants(policy: dict) -> set[tuple[str, str, str, str]]:
    """Column grants a later migration owns on a 0003 table.
    They stay in `grants`, the full model the catalog
    audit compares, but out of the immutable 0003 output."""
    owned = policy.get("additive_columns", {})
    if set(owned) != ADDITIVE_COLUMN_MIGRATIONS:
        raise ValueError("unknown additive column migration ownership")
    return {
        (role, table, PRIVILEGES[operation], column)
        for roles in owned.values()
        for role, tables in roles.items()
        for table, operations in tables.items()
        for operation, selected in operations.items()
        for column in selected
    }


def view_grants(policy: dict) -> set[tuple[str, str, str, str]]:
    """SELECT on views is not a table grant. 0003 stays unchanged."""
    return {
        (role, view, "SELECT", column)
        for role, views in policy.get("view_grants", {}).items()
        for view, columns in views.items()
        for column in columns
    }


def render(policy: dict, manifest: dict) -> tuple[str, str]:
    all_grants = expand(policy, manifest)
    # New ticket-owned tables ship in their own immutable migration. Historical
    # 003 output remains byte-for-byte stable; effective ACL audit covers both.
    additive = policy.get("additive_tables", {})
    if additive != ADDITIVE_TABLES:
        raise ValueError("unknown additive migration ownership")
    later = additive_column_grants(policy)
    if not later <= all_grants:
        raise ValueError(f"additive column grants outside the policy: {later - all_grants}")
    grants = {
        row
        for row in all_grants
        if row[0] in STAGE1_ROLES and row[1] not in additive
    } - later
    header = "-- Generated by scripts/ci/cp_policy.py; edit cp_policy.json, then regenerate.\n"
    up = [header, "SET ROLE cp_owner;"]
    down = [header, "SET ROLE cp_owner;"]
    for role in sorted(STAGE1_ROLES):
        up.append(f"GRANT USAGE ON SCHEMA public TO {quote(role)};")
        down.append(f"REVOKE USAGE ON SCHEMA public FROM {quote(role)};")
    for role, table, privilege in sorted({row[:3] for row in grants}):
        selected = sorted(
            row[3] for row in grants if row[:3] == (role, table, privilege)
        )
        column_clause = (
            "" if selected == ["*"] else " (" + ", ".join(map(quote, selected)) + ")"
        )
        target = f"{privilege}{column_clause} ON TABLE public.{quote(table)}"
        up.append(f"GRANT {target} TO {quote(role)};")
        down.append(f"REVOKE {target} FROM {quote(role)};")
    for role, names in sorted(policy["execute"].items()):
        if role not in STAGE1_ROLES:
            continue
        for name in sorted(names):
            if name in ADDITIVE_FUNCTIONS:
                continue
            signature = next(
                item["identity_arguments"]
                for item in manifest["functions"]
                if item["name"] == name
            )
            target = f"FUNCTION public.{quote(name)}({signature})"
            up.append(f"GRANT EXECUTE ON {target} TO {quote(role)};")
            down.append(f"REVOKE EXECUTE ON {target} FROM {quote(role)};")
    return "\n".join(up + ["RESET ROLE;", ""]), "\n".join(down + ["RESET ROLE;", ""])


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true")
    args = parser.parse_args()
    up, down = render(*load())
    for path, generated in ((UP, up), (DOWN, down)):
        if args.write:
            path.write_text(generated)
        elif not path.is_file() or path.read_text() != generated:
            raise SystemExit(f"stale generated grants: {path.relative_to(ROOT)}")
    print(
        "cp-policy: classification, sensitive allowlist and deterministic grants PASS"
    )


if __name__ == "__main__":
    main()
