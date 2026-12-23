"""Focused evidence predicates; missing facts are invalid, never implicitly PASS."""

from __future__ import annotations
from typing import Any


def evaluate(identifier: str, data: dict[str, Any]) -> bool:
    if identifier.startswith("PROMOTE_"):
        if identifier == "PROMOTE_FENCE":
            return (
                not data["fence_state"]["Running"]
                and data["resource_promote"]["mem_limit_bytes"] == 3 * 1024**3
                and data["resource_promote"]["shared_buffers"] == "1GB"
            )
        if identifier == "PROMOTE_SEQUENCE":
            return (
                data["epoch"] == "2"
                and data["new_seq"] == data["sequence_before_shift"] + 1_000_000_001
                and int(data["new_wal_filename"][:8], 16) > int(data["old_timeline"])
            )
        if identifier == "PROMOTE_REPLAY":
            from replay_policy import derive
            from runtime import ROOT
            import hashlib
            import json

            raw = (ROOT / data["source_file"]).read_bytes()
            assert hashlib.sha256(raw).hexdigest() == data["source_sha256"]
            assert (
                json.loads(raw)["lost_local_tail_count"] == "0"
                and json.loads(raw)["oldtail_before_promote"] == "0"
            )
            return (
                data["execution"].startswith("pure offline")
                and data["cases"] == derive(json.loads(raw))
                and data["downstream_integration"] == "NOT_TESTED"
                and data["integration_owner"] == "3-07"
            )
        return (
            data["missing_cursor_fallback"]["row_count"] == "0"
            and data["missing_cursor_fallback"]["first_cycle_partition_cutoff"] is None
            and len(data["missing_cursor_fallback"]["selected"]) == 7
        )
    if identifier.startswith("LSN_"):
        if identifier == "LSN_DUPLICATE":
            return (
                data["local_visible"] == "1"
                and not data["duplicate_timeout"]["barrier"][0]
                and data["duplicate_timeout"]["barrier"][2] >= 2
                and data["after_release"]["duplicate"][0]
            )
        if identifier == "LSN_WORKER":
            return (
                data["worker_before_release"]["sink_writes"] == 0
                and not data["worker_before_release"]["barrier"][0]
                and data["after_release"]["worker"][0]
                and len(data["after_release"]["fake_sink"]) == 1
            )
        if identifier == "LSN_NULL":
            return not data["null_standby_barrier"][0]
        if identifier == "LSN_DEGRADED":
            return (
                data["degraded_bypass_policy"]["executed_result"]
                == {"status": 200, "barrier_skipped": True, "polls": 0}
                and len(data["degraded_bypass_policy"]["fake_sink"]) == 1
            )
        definition = data["definition"]
        grantees = {
            entry.split("=")[0] for entry in definition[4].strip("{}").split(",")
        }
        return (
            definition[:3] == ["t", "journal_owner", "f"]
            and definition[3] == '{"search_path=pg_catalog, journal, pg_temp"}'
            and grantees == {"journal_owner", "ingest_writer", "worker_reader"}
            and all(
                row[1:] == ["f", "f"]
                for row in data["memberships"]
                if row[0] != "journal_owner"
            )
            and data["negative_schema_usage"] == "t"
            and data["negative_function"]["errors"][0]["C"] == "42501"
            and "function" in data["negative_function"]["errors"][0]["M"]
            and len(data["callers"]) == 2
            and all(
                caller["helper_flush_lsn"] is not None
                and caller["direct_stats"] == [[None]]
                and caller["temporary_create"]["errors"][0]["C"] == "42501"
                for caller in data["callers"]
            )
        )
    raise KeyError(identifier)
