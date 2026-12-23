"""Inspect and close only payload logging channels on the owned disposable services."""
from __future__ import annotations

import json
import time
from typing import Any

from c_runtime import gate, save
from runtime import command, owned

LOG_SETTINGS = {
    "log_parameter_max_length": "0", "log_parameter_max_length_on_error": "0",
    "log_error_verbosity": "terse", "log_statement": "none",
    "log_min_duration_statement": "-1", "log_min_duration_sample": "-1",
    "log_duration": "off", "log_statement_stats": "off", "log_parser_stats": "off",
    "log_planner_stats": "off", "log_executor_stats": "off",
}


def sql(node: str, statement: str) -> str:
    return command(["docker", "exec", owned(node), "psql", "-X", "-At", "-v", "ON_ERROR_STOP=1",
                    "-U", "postgres", "-d", "control" if node == "control" else "journal", "-c", statement])


def inspect(node: str) -> list[list[Any]]:
    return json.loads(sql(node, "SELECT json_agg(json_build_array(name,setting,unit) ORDER BY name) FROM pg_settings WHERE name LIKE 'log_%' OR name IN ('shared_preload_libraries','session_preload_libraries','local_preload_libraries','server_version_num','max_connections','max_locks_per_transaction','shared_buffers','work_mem','maintenance_work_mem','wal_level','wal_compression','max_wal_size','checkpoint_timeout','max_slot_wal_keep_size','archive_mode','max_prepared_transactions','hot_standby_feedback','synchronous_standby_names','synchronous_commit','fsync','jit','TimeZone','default_transaction_isolation','idle_in_transaction_session_timeout','transaction_timeout','statement_timeout','lock_timeout') OR name LIKE 'auto_explain.%'"))


def ensure_closed_logs() -> dict[str, Any]:
    ci = gate("C-privacy-only-closed-log-setup")
    evidence = {}
    for node in ("primary", "standby", "control"):
        before = inspect(node)
        actual = {name: setting for name, setting, _ in before}
        changes = []
        for name, expected in LOG_SETTINGS.items():
            if actual[name] != expected:
                statement = f"ALTER SYSTEM SET {name}='{expected}'"
                sql(node, statement)
                changes.append(statement)
        if changes:
            sql(node, "SELECT pg_reload_conf()")
        deadline = time.monotonic() + 10
        while True:
            after = inspect(node)
            current = {name: setting for name, setting, _ in after}
            if all(current[name] == expected for name, expected in LOG_SETTINGS.items()):
                break
            if time.monotonic() > deadline:
                raise RuntimeError("closed logs did not take effect: " + node)
            time.sleep(0.1)
        assert all(not setting for name, setting, _ in after if name.endswith("preload_libraries"))
        assert not any(name.startswith("auto_explain.") for name, _, _ in after)
        evidence[node] = {"before": before, "after": after, "commands": changes,
                          "reloaded": bool(changes)}
    result = {"status": "PASS", "ci": ci, "nodes": evidence,
              "scope": "privacy-only ADR0001§12 repair; no resource/planning/timeouts/seed/topology change; no recreate/checkpoint"}
    save("closed-log-config", result)
    return result
