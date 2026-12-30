#!/usr/bin/env python3
"""Compare the normative model with expanded stage-1 policy; never generate it."""
from __future__ import annotations

import argparse
import copy
import re
import runpy
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
POLICY = runpy.run_path(str(Path(__file__).with_name("cp_policy.py")))
MODEL = ROOT / "docs/architecture/data-model.md"
ROLES = {"cp_api", "cp_janitor", "cp_operator_cli", "cp_readonly"}
MODEL_ROLES = ROLES | {
    "cp_owner", "cp_ingest", "salt_rotator", "ledger_writer", "cp_collector",
    "cp_deletion_runner", "cp_failover", "cp_restore",
}
# Explicitly reviewed future objects, never inferred from an unknown identifier.
FUTURE_TABLES = set("""quota_notice
subscription quota_anomaly
plan_window_credit organization_billing_state organization_plan_view
quota_state quota_state_project quota_window_close quota_mirror_flush
ledger_cursor usage_ledger usage_adjustment ledger_gap""".split())
FUTURE_FUNCTIONS = set()
# 4-04 S4 granted the last deferred EXECUTE (lifecycle_subscription_resumed).
DEFERRED_EXECUTE: set[str] = set()
# The model groups organization/project in one clause. These exclusions
# describe project-only fields, absent on the current organization relation.
DEFERRED_COLUMNS = {"organization": {"generation", "raw_floor_date", "agg_floor_date"}}
FUTURE_COLUMNS = {
}
# 2-03/R6/R7 proof material is not an ordinary readonly projection. These
# exact fields extend the older sensitive registry; no role is activated early.
PROOF_COLUMNS = {
    "ledger_ordinary_seal": {"input_sha256", "journal_exposure_sha256", "journal_cycle_id", "journal_exposure_cycle_id", "journal_exposure_continuity_id"},
    "ledger_restore_gap_operation": {"input_sha256", "actuals_receipt_id", "actuals_sha256", "source_receipt_id", "source_sha256", "exposure_source_id", "exposure_sha256", "ordinary_certificate_id"},
    "ledger_rebase_operation": {"receipt_id", "receipt_sha256", "input_sha256"},
}
SPEC = r"(?<![\w`])[SIUD](?:\([^)]+\))?(?![\w(])"
GROUP = rf"{SPEC}(?:\s+{SPEC})*"
NAMES = r"`[^`]+`(?:\s*,\s*`[^`]+`)*"
CLAUSE = re.compile(rf"(?P<before>{NAMES})\s*:\s*(?P<post>{GROUP})|(?P<pre>{GROUP})\s*:?\s*(?P<after>{NAMES})")


def uncomment(cell: str) -> str:
    # Links and explanatory parentheses do not carry rights. Only parentheses
    # immediately following an operation letter are column selectors.
    cell = re.sub(r"\[([^]]+)\]\([^)]*\)", r"\1", cell)
    cell = cell.split("Отдельно от `cp_api`, чтобы worker", 1)[0]
    pieces = []
    index = 0
    while index < len(cell):
        if cell[index] != "(":
            pieces.append(cell[index])
            index += 1
            continue
        selector = index > 0 and cell[index - 1] in "SIUD" and (
            index < 2 or not cell[index - 2].isalnum()
        )
        start, depth = index, 1
        index += 1
        while index < len(cell) and depth:
            depth += (cell[index] == "(") - (cell[index] == ")")
            index += 1
        if depth:
            raise ValueError("unbalanced parentheses in model rights")
        if selector:
            pieces.append(cell[start:index])
    cell = "".join(pieces)
    return ". ".join(part.split("—", 1)[0] for part in re.split(r"\. |; (?=EXECUTE\b)", cell))


def parse(text: str, manifest: dict) -> tuple[set, dict, dict, set]:
    schema = POLICY["columns"](manifest)
    functions = {item["name"] for item in manifest["functions"]}
    registry_text = text.split("**Реестр чувствительных колонок**", 1)[1].split("Новая чувствительная", 1)[0]
    sensitive = {}
    for line in registry_text.splitlines():
        if not line.startswith("| `"):
            continue
        _, names, readers, _ = line.split("|")
        reader_text = readers.split("(", 1)[0].split("—", 1)[0].split(";", 1)[0]
        roles = [] if reader_text.strip().startswith("никто") else sorted(re.findall(r"`([^`]+)`", reader_text))
        if set(roles) - MODEL_ROLES:
            raise ValueError(f"unknown sensitive readers: {sorted(set(roles) - MODEL_ROLES)}")
        table = None
        for name in re.findall(r"`([^`]+)`", names):
            if "." in name:
                table, column = name.split(".")
            else:
                column = name
            if table is None:
                raise ValueError("sensitive registry column without table")
            if table not in schema:
                if table not in FUTURE_TABLES:
                    raise ValueError(f"unknown sensitive table: {table}")
                if column not in FUTURE_COLUMNS.get(table, set()):
                    raise ValueError(f"unknown deferred sensitive column: {table}.{column}")
                continue
            if column not in schema[table]:
                raise ValueError(f"unknown sensitive column: {table}.{column}")
            # The 'nobody' rows describe writers/functions after a semicolon.
            sensitive[f"{table}.{column}"] = roles
    sensitive.update({f"{table}.{column}": [] for table, fields in PROOF_COLUMNS.items() if table in schema for column in fields})
    # R6's initial deny covers the whole certificate/violation metadata and
    # protected cursor pointers until the normal writer's 3-03 activation.
    # After 3-03 S2, ledger_writer may SELECT seal/violation rows and late
    # adjustment refs; protected cursor ordinary pointers stay unread.
    initial_deny = {table: set(schema[table]) for table in ("ledger_ordinary_seal", "ledger_ordinary_seal_violation") if table in schema}
    initial_deny["ledger_cursor"] = {"ordinary_certificate_id", "ordinary_rebase_operation_id"}
    # ref may carry restore-proof context. Current task explicitly retains
    # API's model SELECT but excludes this payload from the readonly role.
    if "usage_adjustment" in schema:
        sensitive["usage_adjustment.ref"] = ["cp_api", "ledger_writer"]
    sensitive.update(
        {
            f"{table}.{column}": (
                ["ledger_writer"]
                if table in {"ledger_ordinary_seal", "ledger_ordinary_seal_violation"}
                else []
            )
            for table, fields in initial_deny.items()
            if table in schema
            for column in fields
        }
    )
    matrix = text.split("| Роль | Кто | Права |", 1)[1].split("\n\n", 1)[0]
    grants, execute, deferred = set(), {}, set()
    seen = set()
    for line in matrix.splitlines():
        # Markdown escapes a literal pipe inside a cell as \|; it is not a border.
        cells = [cell.replace("\\|", "|") for cell in re.split(r"(?<!\\)\|", line)]
        if len(cells) != 5:
            continue
        role_names = re.findall(r"`([^`]+)`", cells[1])
        if not role_names or role_names[0] not in ROLES:
            continue
        role = role_names[0]
        seen.add(role)
        if role == "cp_readonly":
            rule = re.sub(r"\(у таких таблиц — S\(− чувствительные колонки\)\)", "", cells[3])
            rule = rule.split("—", 1)[0].strip()
            prefix = "S всех таблиц, кроме колонок реестра чувствительных колонок ; "
            excluded = set(re.findall(r"`([^`]+)`", rule.removeprefix(prefix)))
            if not rule.startswith(prefix) or not re.fullmatch(r"`[a-z_]+`(?:, `[a-z_]+`)* и `[a-z_]+`", rule.removeprefix(prefix)) or not excluded <= set(schema):
                raise ValueError("readonly model rule changed; review its grammar")
            # Tables listed after the rule are denied to readonly entirely.
            grants |= {(role, table, "SELECT", column) for table, columns in schema.items() if table not in excluded for column in columns if f"{table}.{column}" not in sensitive}
            continue
        cell = uncomment(cells[3])
        # Every code identifier must be consumed by a rights clause. This makes
        # typos and newly introduced notation fail closed rather than disappear.
        consumed = set()
        for match in re.finditer(rf"EXECUTE\s+({NAMES})", cell):
            for name in re.findall(r"`([^`]+)`", match[1]):
                name = name.split("(", 1)[0]
                if name not in functions | FUTURE_FUNCTIONS:
                    raise ValueError(f"unknown model function: {name}")
                if name in DEFERRED_EXECUTE or name in FUTURE_FUNCTIONS:
                    deferred.add(name)
                else:
                    execute.setdefault(role, set()).add(name)
            consumed.update(range(*match.span()))
        for match in CLAUSE.finditer(cell):
            names = re.findall(r"`([^`]+)`", match["before"] or match["after"])
            specs = match["post"] or match["pre"]
            # Prefix forms may contain further operation letters after the first
            # group, already included by GROUP (e.g. table: S D I(...) U(...)).
            for table in names:
                if table not in schema:
                    if table not in FUTURE_TABLES:
                        raise ValueError(f"unknown model table: {table}")
                    deferred.add(table)
                for operation, selector in re.findall(r"([SIUD])(?:\(([^)]*)\))?", specs):
                    if selector and re.fullmatch(r"\s*(?:−\s*)?`[a-z_]+`(?:\s*,\s*`[a-z_]+`)*\s*", selector) is None:
                        raise ValueError(f"invalid model column selector: {selector}")
                    mentioned = set(re.findall(r"`([^`]+)`", selector))
                    allowed = set(schema.get(table, [])) | DEFERRED_COLUMNS.get(table, set()) | FUTURE_COLUMNS.get(table, set())
                    if mentioned - allowed:
                        raise ValueError(f"unknown model columns on {table}: {sorted(mentioned - allowed)}")
                    if selector and not mentioned:
                        raise ValueError(f"unparsed column selector: {selector}")
                    if table not in schema:
                        continue
                    selected = set(schema[table])
                    if selector:
                        selected = selected - mentioned if selector.lstrip().startswith("−") else mentioned
                    # `S I(− pause)` on environment: the written minus qualifies
                    # the bare SELECT in the same clause, not only INSERT.
                    if table == "environment" and operation == "S" and not selector and "ingest_paused_at" in specs:
                        selected -= {"ingest_paused_at", "ingest_pause_reason", "paused_by"}
                    future = selected & FUTURE_COLUMNS.get(table, set())
                    if future:
                        deferred.update(f"{table}.{column}" for column in future)
                        selected = selected - future
                        if not selected:
                            continue
                    if not selected <= set(schema[table]):
                        raise ValueError(f"unknown columns on {table}: {sorted(selected - set(schema[table]))}")
                    grants |= {(role, table, POLICY["PRIVILEGES"][operation], "*" if operation == "D" else column) for column in selected}
            consumed.update(range(*match.span()))
        for match in re.finditer(r"`([^`]+)`|\b[A-Z][A-Z_]*\b", cell):
            if match.group() in {"SELECT", "UPDATE", "DELETE"}:
                continue
            if not set(range(*match.span())) <= consumed:
                raise ValueError(f"unparsed model identifier in {role}: {match.group()}")
    if seen != ROLES:
        raise ValueError(f"missing model roles: {sorted(ROLES - seen)}")
    # The task's explicit "ledger writes only 3-03" boundary defers the
    # operator INSERT despite the eventual model row. The mirror heartbeat
    # table's specific predicate read narrows the generic janitor S clause.
    grants = {row for row in grants if not (row[:3] == ("cp_operator_cli", "ledger_gap", "INSERT") or (row[:3] == ("cp_janitor", "quota_mirror_flush", "SELECT") and row[3] != "flushed_at"))}
    grants = {row for row in grants if not (row[2] == "SELECT" and row[3] in initial_deny.get(row[1], set()))}
    return grants, sensitive, execute, deferred


PLAN_VIEW = [
    "organization_id", "plan_kind", "trial_eligible", "organization_hold", "version",
    "effective_from", "limits_effective_at", "included_events", "stop_point_pct",
    "trusted_stop_pct", "tolerance", "staging_limit", "window_start", "window_end",
    "last_window_start", "ingest_allowed_from", "ingest_stops_at", "domains", "window_credit",
]
PROJECT_VIEW = [
    "project_id", "organization_id", "generation", "lifecycle_state", "timezone",
    "timezone_next", "timezone_switch_at", "config_version", "path_templates",
    "property_policy", "property_denylist", "property_allowlist", "deleted_property_keys",
    "blocked_event_names", "domains", "timezone_floor_date", "timezone_floor_day_start",
    "timezone_effective_at", "environment_pauses",
]
BILLING_VIEW = [
    "organization_id",
    "billing_state",
    "ingest_allowed_from",
    "ingest_stops_at",
    "trial_available",
    "past_due_since",
    "current_period_end",
    "cancel_at_period_end",
    "canceled_at",
    "unpaid_since",
]
ACTIVATED_VIEWS = {
    "cp_api": {
        "organization_plan_view": PLAN_VIEW,
        "organization_billing_state": BILLING_VIEW,
    },
    "cp_ingest": {
        "ingest_environment": ["id", "project_id", "kind", "hostname_filter_enabled", "ingest_paused_at"],
        "ingest_project": PROJECT_VIEW,
        "organization_plan_view": PLAN_VIEW,
    },
    "cp_collector": {
        "organization_billing_state": BILLING_VIEW,
    },
}


def activated_grants(manifest: dict) -> set[tuple]:
    """Closed grant list of activated non-stage-1 roles from the model cell, not from policy JSON.

    3-02 activates cp_collector SIUD on both registries; jobs that write them stay in S6.
    """
    columns = {name: list(table["columns"]) for name, table in manifest["tables"].items()}
    grants = set()
    for column in columns["backend_key"]:
        if column not in {"name", "created_by"}:
            grants.add(("cp_ingest", "backend_key", "SELECT", column))
    for column in columns["public_identifier"]:
        grants.add(("cp_ingest", "public_identifier", "SELECT", column))
    for column in columns["visitor_salt"]:
        grants.add(("cp_ingest", "visitor_salt", "SELECT", column))
    for column in ("timezone", "local_date"):
        grants.add(("cp_ingest", "visitor_salt", "INSERT", column))
        grants.add(("salt_rotator", "visitor_salt", "INSERT", column))
    for column in ("timezone", "local_date", "created_at"):
        grants.add(("salt_rotator", "visitor_salt", "SELECT", column))
    grants.add(("salt_rotator", "visitor_salt", "DELETE", "*"))
    for column in columns["frozen_day_digest"]:
        grants.add(("cp_collector", "frozen_day_digest", "SELECT", column))
        grants.add(("cp_collector", "frozen_day_digest", "INSERT", column))
        grants.add(("cp_collector", "frozen_day_digest", "UPDATE", column))
    grants.add(("cp_collector", "frozen_day_digest", "DELETE", "*"))
    for table in ("property_key_registry", "event_name_registry"):
        for column in columns[table]:
            grants.add(("cp_collector", table, "SELECT", column))
            grants.add(("cp_collector", table, "INSERT", column))
            grants.add(("cp_collector", table, "UPDATE", column))
        grants.add(("cp_collector", table, "DELETE", "*"))
    for column in columns["data_gaps"]:
        grants.add(("cp_collector", "data_gaps", "SELECT", column))
    grants.add(("cp_collector", "data_gaps", "DELETE", "*"))
    for table in ("organization", "deletion_registry", "registry_hold", "maintenance_pause"):
        for column in columns[table]:
            grants.add(("cp_collector", table, "SELECT", column))
    for column in columns["project"]:
        grants.add(("cp_collector", "project", "SELECT", column))
    for column in ("raw_floor_date", "agg_floor_date"):
        grants.add(("cp_collector", "project", "UPDATE", column))
    # 3-03 S2 activates ledger_writer standing ACL; cycle/bodies stay later slices.
    for column in columns["ledger_cursor"]:
        if column not in {"ordinary_certificate_id", "ordinary_rebase_operation_id"}:
            grants.add(("ledger_writer", "ledger_cursor", "SELECT", column))
    for column in ("txid", "seq", "sealed_until"):
        grants.add(("ledger_writer", "ledger_cursor", "UPDATE", column))
    for table in ("ledger_ordinary_seal", "ledger_ordinary_seal_violation"):
        for column in columns[table]:
            grants.add(("ledger_writer", table, "SELECT", column))
    for column in ("id", "organization_id"):
        grants.add(("ledger_writer", "project", "SELECT", column))
    for column in columns["usage_open"]:
        grants.add(("ledger_writer", "usage_open", "SELECT", column))
        grants.add(("ledger_writer", "usage_open", "INSERT", column))
        grants.add(("ledger_writer", "usage_open", "UPDATE", column))
    grants.add(("ledger_writer", "usage_open", "DELETE", "*"))
    for table in ("usage_ledger", "usage_adjustment", "quota_window_close"):
        for column in columns[table]:
            grants.add(("ledger_writer", table, "SELECT", column))
            grants.add(("ledger_writer", table, "INSERT", column))
    for table in (
        "ledger_gap",
        "plan_version",
        "plan_window_credit",
        "environment",
        "deletion_registry",
        "data_gaps",
    ):
        for column in columns[table]:
            grants.add(("ledger_writer", table, "SELECT", column))
    return grants | deletion_runner_grants(columns) | restore_roles_grants(columns)


# 4-06 S3: the cp_deletion_runner model cell, clause by clause.
# 4-06 S13: lifecycle_event, all six columns, for the lifecycle/ copy objects.
RUNNER_SELECT = ("deletion_registry", "registry_hold", "project", "organization", "environment", "maintenance_pause", "deletion_job",
                 "lifecycle_event")
RUNNER_SELECT_DELETE = (
    "registry_copy_outbox", "project_settings", "project_domain", "goal", "funnel",
    "property_key_registry", "event_name_registry", "sdk_version_seen", "ingest_outcome_hourly",
    "ingest_last", "frozen_day_digest", "data_gaps", "membership", "quota_state",
    "quota_state_project", "quota_notice", "quota_window_close",
)
RUNNER_UPDATE = {
    # Stage 5 P2: the failure moment, written with the attempt count.
    "deletion_job": ("fence_acked_at", "attempts", "last_error", "verification", "last_failed_at"),
    # 4-06 S19: exports_purge stamps the early expiry and the failure moment.
    "export": ("enc_identity", "state", "error_code", "request", "expires_at", "finished_at"),
    "environment": ("ingest_paused_at", "ingest_pause_reason", "paused_by"),
    "organization": ("name", "verification"),
    "project": (
        "name", "timezone", "timezone_next", "timezone_switch_at", "timezone_floor_date",
        "timezone_floor_day_start", "timezone_effective_at", "primary_goal_id",
        "first_analytic_date", "verification",
    ),
    # The model names both key tables together; public_identifier has no
    # name/created_by (stage-1 gate N3-10), so the clause covers what exists.
    "backend_key": ("name", "created_by", "suspended_at", "revoked_at", "revoke_reason"),
    "public_identifier": ("suspended_at", "revoked_at", "revoke_reason"),
}
RUNNER_PARTIAL_SELECT = {
    "export": ("id", "organization_id", "project_id", "state", "request"),
    "backend_key": ("id", "environment_id"),
    "public_identifier": ("id", "environment_id"),
    "invitation": ("id", "organization_id"),
}
RUNNER_EXECUTE = ["lifecycle_fence", "lifecycle_advance", "lifecycle_cancel_from_copy", "export_keys_left", "backend_key_metadata_cleared", "invitation_mail_purge"]


def deletion_runner_grants(columns: dict[str, list[str]]) -> set[tuple]:
    role = "cp_deletion_runner"
    grants = set()
    for table in RUNNER_SELECT + RUNNER_SELECT_DELETE:
        grants |= {(role, table, "SELECT", column) for column in columns[table]}
    for table, selected in RUNNER_PARTIAL_SELECT.items():
        grants |= {(role, table, "SELECT", column) for column in selected}
    grants |= {(role, "diagnostic_token", "SELECT", column) for column in columns["diagnostic_token"] if column != "token_hash"}
    for table, selected in RUNNER_UPDATE.items():
        missing = set(selected) - set(columns[table])
        if missing:
            raise ValueError(f"runner model columns missing on {table}: {sorted(missing)}")
        grants |= {(role, table, "UPDATE", column) for column in selected}
    for table in RUNNER_SELECT_DELETE + ("export", "invitation", "diagnostic_token"):
        grants.add((role, table, "DELETE", "*"))
    return grants


# 4-07 S3: the cp_failover and cp_restore model cells, clause by clause.
# "S" alone reads every column the sensitive registry does not reserve: no
# restore role is a registry reader (ledger_cursor's ordinary pointers,
# ledger_rebase_operation's receipt/input digests, usage_adjustment.ref).
RESTORE_SENSITIVE = {
    "ledger_cursor": ("ordinary_certificate_id", "ordinary_rebase_operation_id"),
    "ledger_rebase_operation": ("receipt_id", "receipt_sha256", "input_sha256"),
    "usage_adjustment": ("ref",),
    "user": ("email", "email_canonical", "name"),
    "auth_session": ("id_hash",),
    # Decision 2026-12-10: quarantine reads the outbox without the provider's reference.
    "provider_outbox": ("provider_ref",),
    "notification_outbox": ("recipient",),
}
FAILOVER_RIGHTS = {
    "maintenance_pause": "SIUD",
    "registry_hold": "SIU",
    "operator_event": "SI",
    "deletion_registry": "S",
    "lifecycle_event": "S",
    "organization": "S",
    "project": "S",
    "ledger_cursor": "S",
    "ledger_rebase_operation": "S",
    "user": "S",
    "auth_session": "S",
    "provider_outbox": "S",
    "notification_outbox": "SI",
    # ADR-0014: `auth revoke-all` drops the Google links a restored copy brings back.
    "user_identity": "D",
}
FAILOVER_PARTIAL_SELECT = {
    "backend_key": ("id", "environment_id", "suspended_at", "revoked_at"),
    "public_identifier": ("id", "environment_id", "suspended_at", "revoked_at"),
    "one_time_token": ("id", "kind", "user_id", "expires_at", "consumed_at"),
    "invitation": ("id", "state", "closed_at"),
    # ADR-0013: `auth revoke-all` also revokes the read tokens a restored copy brings back.
    "api_read_token": ("revoked_at",),
    # Stage 5 P2: S(− last_failed_at); the runner's failure moment is not restore data.
    "deletion_job": (
        "id", "kind", "organization_id", "project_id", "property_keys", "state", "lifecycle_seq",
        "cancel_pending_at", "requested_at", "requested_by", "purge_after", "fenced_at",
        "fence_acked_at", "purged_at", "completed_at", "attempts", "last_error", "verification",
        "subscription_cancel_by_deletion", "notify_user_ids", "target_name",
    ),
}
FAILOVER_UPDATE = {
    "deletion_job": ("purge_after",),
    "backend_key": ("suspended_at", "revoked_at", "revoke_reason"),
    "public_identifier": ("suspended_at", "revoked_at", "revoke_reason"),
    "auth_session": ("revoked_at", "revoke_reason"),
    "api_read_token": ("revoked_at", "revoke_reason"),
    "one_time_token": ("expires_at", "new_email", "new_email_canonical"),
    "invitation": ("email", "email_canonical"),
    "provider_outbox": ("state",),
    "notification_outbox": ("state", "recipient"),
}
RESTORE_RIGHTS = {
    "frozen_day_digest": "SIU",
    "data_gaps": "SI",
    "ledger_cursor": "S",
    "usage_ledger": "S",
    "usage_adjustment": "S",
    "ledger_gap": "S",
}
# 4-07 S7b (decision 2026-12-16): the backup manifest records the newest
# registry_seq and lifecycle_seq; nothing else of either table is readable.
RESTORE_PARTIAL_SELECT = {
    "project": ("id", "raw_floor_date", "agg_floor_date"),
    "deletion_registry": ("registry_seq",),
    "lifecycle_event": ("lifecycle_seq",),
    # 4-07 S21b (decision 2026-12-17): data_gaps rows for every environment.
    "environment": ("id", "project_id"),
}
RESTORE_UPDATE = {"project": ("raw_floor_date", "agg_floor_date")}
FAILOVER_EXECUTE = [
    "ledger_set_epoch", "deletion_registry_restore", "lifecycle_reconcile_apply", "salt_restore_check",
    "export_keys_shred", "account_delete_reapply", "restore_notify", "registry_orphan_insert",
    "deletion_registry_seq_floor",
]
RESTORE_EXECUTE = ["ledger_restore_gap", "ledger_archive_load", "salt_restore_check"]


def restore_roles_grants(columns: dict[str, list[str]]) -> set[tuple]:
    """restore_roles_grants_match_model: the two cells as closed grant lists."""
    grants = set()
    for role, rights, partial, updates in (
        ("cp_failover", FAILOVER_RIGHTS, FAILOVER_PARTIAL_SELECT, FAILOVER_UPDATE),
        ("cp_restore", RESTORE_RIGHTS, RESTORE_PARTIAL_SELECT, RESTORE_UPDATE),
    ):
        for table, operations in rights.items():
            readable = [column for column in columns[table] if column not in RESTORE_SENSITIVE.get(table, ())]
            for operation in operations.replace("D", ""):
                selected = readable if operation == "S" else columns[table]
                privilege = POLICY["PRIVILEGES"][operation]
                grants |= {(role, table, privilege, column) for column in selected}
            if "D" in operations:
                grants.add((role, table, "DELETE", "*"))
        for table, selected in partial.items():
            grants |= {(role, table, "SELECT", column) for column in selected}
        for table, selected in updates.items():
            missing = set(selected) - set(columns[table])
            if missing:
                raise ValueError(f"{role} model columns missing on {table}: {sorted(missing)}")
            grants |= {(role, table, "UPDATE", column) for column in selected}
    # The written exception of the model: terminal_at is DB-owned, never inserted.
    grants -= {("cp_failover", "notification_outbox", "INSERT", "terminal_at")}
    return grants


def compare(text: str, policy: dict, manifest: dict, *, report_deferred: bool = True) -> None:
    expected, sensitive, execute, deferred = parse(text, manifest)
    actual = POLICY["expand"](policy, manifest)
    problems = []
    if sensitive != {key: sorted(value) for key, value in policy["sensitive_reads"].items()}:
        problems.append(f"sensitive registry differs: model={sensitive!r}; policy={policy['sensitive_reads']!r}")
    activated = {"cp_ingest", "salt_rotator", "cp_collector", "ledger_writer", "cp_deletion_runner", "cp_failover", "cp_restore"}
    owned_functions = {"organization_trial_version", "project_materialize_timezone"}
    stage1_execute = {
        role: {name for name in names if name not in owned_functions}
        for role, names in policy["execute"].items()
        if role in ROLES
    }
    stage1_execute = {role: names for role, names in stage1_execute.items() if names}
    if execute != stage1_execute:
        problems.append("EXECUTE differs from model")
    if set(policy["grants"]) - ROLES - activated or set(policy["execute"]) - ROLES - activated:
        problems.append("future roles have grants")
    actual_stage1 = {row for row in actual if row[0] in ROLES}
    if expected != actual_stage1:
        problems.append(f"missing policy grants={sorted(expected - actual_stage1)}; extra policy grants={sorted(actual_stage1 - expected)}")
    if policy.get("view_grants") != ACTIVATED_VIEWS:
        problems.append("view grants differ from the 2-03 model cell")
    # The self-test rebuilds a stage-1 fixture from the model parser, which
    # does not own activated roles. The live policy is checked on the real run.
    if report_deferred:
        activated_actual = {row for row in actual if row[0] in activated}
        if activated_actual != activated_grants(manifest):
            problems.append(
                f"missing activated grants={sorted(activated_grants(manifest) - activated_actual)}; "
                f"extra activated grants={sorted(activated_actual - activated_grants(manifest))}"
            )
        if policy.get("execute", {}).get("cp_ingest") != ["backend_key_touch", "quota_seed", "quota_state_upsert", "quota_anomaly_report", "diagnostic_token_lookup", "diagnostic_token_reserve", "diagnostic_token_outcome", "sdk_seen_report", "ingest_outcome_report"] or policy.get("execute", {}).get("salt_rotator") != ["salt_leader_try", "salt_leader_release"]:
            problems.append("activated EXECUTE differs from the model cell")
        if policy.get("execute", {}).get("cp_collector") != ["registry_flag_mail"]:
            problems.append(
                "cp_collector EXECUTE must be registry_flag_mail only (3-04 S5 flag letters)"
            )
        if policy.get("execute", {}).get("ledger_writer") != [
            "ledger_record_ordinary_seal",
            "ledger_expire",
            "ledger_recovery_seal",
        ]:
            problems.append(
                "ledger_writer EXECUTE must be ordinary-seal + ledger_expire + ledger_recovery_seal (R-24)"
            )
        if policy.get("execute", {}).get("cp_deletion_runner") != RUNNER_EXECUTE:
            problems.append("cp_deletion_runner EXECUTE must be fence/advance/cancel_from_copy/export_keys_left/backend_key_metadata_cleared/invitation_mail_purge (R-22)")
        if policy.get("execute", {}).get("cp_failover") != FAILOVER_EXECUTE:
            problems.append("cp_failover EXECUTE differs from its model cell (4-07 S3)")
        if policy.get("execute", {}).get("cp_restore") != RESTORE_EXECUTE:
            problems.append("cp_restore EXECUTE differs from its model cell (4-07 S3)")
        maintains = re.findall(r"MAINTAIN", (ROOT / "migrations/postgres/202611200001_ingest_plan.up.sql").read_text())
        if maintains != ["MAINTAIN"]:
            problems.append("MAINTAIN is not the single salt_rotator grant")
    if report_deferred:
        print("cp-model: отложено: " + ", ".join(sorted(deferred)))
    if problems:
        raise ValueError("model/policy parity: " + "; ".join(problems))


def run() -> None:
    compare(MODEL.read_text(), *POLICY["load"]())
    print("cp-model: expanded role/table/privilege/column, sensitive registry, EXECUTE PASS")


def self_test() -> None:
    text = MODEL.read_text()
    policy, manifest = POLICY["load"]()
    grants, sensitive, execute, _ = parse(text, manifest)
    # A model-derived in-memory fixture isolates mutations even when the live
    # policy has an independently reported mismatch. No file is generated.
    fixture = copy.deepcopy(policy)
    fixture["sensitive_reads"] = sensitive
    fixture["execute"] = {role: sorted(names) for role, names in execute.items()}
    fixture["grants"] = {}
    reverse = {value: key for key, value in POLICY["PRIVILEGES"].items()}
    for role, table, privilege, column in sorted(grants):
        operations = fixture["grants"].setdefault(role, {}).setdefault(table, {})
        if privilege == "DELETE":
            operations["D"] = "*"
        else:
            operations.setdefault(reverse[privilege], []).append(column)
    compare(text, fixture, manifest, report_deferred=False)
    changed = copy.deepcopy(fixture)
    del changed["grants"]["cp_api"]["auth_session"]
    mutations = [
        (text.replace('`auth_session`, `one_time_token`,', '`one_time_token`,', 1), fixture),
        (text.replace('S(− `enc_identity`)', 'S(− `enc_identity`, `id`)', 1), fixture),
        (text.replace('S: `maintenance_pause`. Отдельно', 'S D: `maintenance_pause`. Отдельно', 1), fixture),
        (text, changed),
        (text.replace('S: `maintenance_pause`. Отдельно', '`maintenance_pause`: S(). Отдельно', 1), fixture),
        (text.replace('S: `maintenance_pause`. Отдельно', '`maintenance_pause`: Sx. Отдельно', 1), fixture),
        (text.replace('S I U D: `auth_session`', 'S() I U D: `auth_session`', 1), fixture),
        (text.replace('S I U D: `auth_session`', 'XS I U D: `auth_session`', 1), fixture),
        (text.replace('I(− `terminal_at`) U(− `terminal_at`)', 'I U(− `terminal_at`)'), fixture),
        (text.replace('| `diagnostic_token.token_hash` | никто;', '| `diagnostic_token.token_hash` | `mystery_reader`;', 1), fixture),
        (text.replace('`diagnostic_token.token_hash` |', '`diagnostic_token.misspelled_hash` |', 1), fixture),
        (text.replace('| `authenticator.secret` | `cp_api` |', '| `authenticator.secret` | `cp_api`, `mystery_reader` |', 1), fixture),
        (text.replace('| `authenticator.secret` | `cp_api` |', '| `authenticator.secret` | `cp_api`, `ledger_writer` |', 1), fixture),
        (text.replace('S(− `enc_identity`)', 'S(− `enc_identity`, `email`)', 1), fixture),
        (text.replace('S всех таблиц, кроме', 'I `unknown_table`; S всех таблиц, кроме', 1), fixture),
        (text.replace('S: `maintenance_pause`. Отдельно', 'S: `maintenance_puase`. Отдельно', 1), fixture),
        (text.replace('`environment`: U(`ingest_paused_at`,', '`environment`: U(`ingest_paused_at`, `paused_by_typo`,', 1), fixture),
    ]
    for index, (model, candidate) in enumerate(mutations):
        if model == text and candidate is fixture:
            raise AssertionError(f"mutation {index} did not change fixture")
        try:
            compare(model, candidate, manifest, report_deferred=False)
        except ValueError:
            continue
        raise AssertionError(f"model mutation {index} accepted")
    print(f"cp-model-self-test: {len(mutations)} mutations rejected PASS")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    self_test() if args.self_test else run()
