"""Focused evidence predicates; missing facts are invalid, never implicitly PASS."""

from __future__ import annotations
from typing import Any


def evaluate(identifier: str, data: dict[str, Any]) -> bool:
    if identifier.startswith("REAPER_"):
        victims = [victim for tick in data["guard_ticks"] for victim in tick["victims"]]
        if identifier == "REAPER_NEGATIVES":
            rows = data["negative_controls"]["rows"]
            return (
                len(rows) == 3
                and sum(row[1] == "journal_maint" for row in rows) == 2
                and any(row[1] == "journal_maint" and row[2] is None for row in rows)
                and any(
                    row[1] == "journal_maint" and row[2] is not None for row in rows
                )
                and any(row[1] == "unrelated" for row in rows)
            )
        role = "journal_maint" if identifier == "REAPER_MAINT" else "ingest_writer"
        killed = any(victim[1] == role and float(victim[3]) > 20 for victim in victims)
        if identifier == "REAPER_INGEST":
            return killed and data["ingest_locally_visible_after_reap"] == "1"
        return (
            killed
            and data["rolled_back_count"] == "0"
            and int(data["horizon_after_release"]) > int(data["target_xid"])
            and not data["retry"]["errors"]
        )
    if identifier == "GUARD_PRIVILEGES":
        return all(
            data[name]["errors"]
            for name in (
                "negative_signal",
                "negative_other_parameter",
                "negative_reload",
            )
        ) and all(row[1] == "f" for row in data["roles"]["rows"])
    if identifier == "GUARD_SIGNAL_RISK":
        return data["accepted_broad_non_superuser_signal"]["rows"] == [["t"]]
    if identifier.startswith("CACHE_"):
        if identifier == "CACHE_COLD":
            return (
                data["negative_cases"]["unknown"] == 401
                and data["negative_cases"]["query_error"]
                == data["negative_cases"]["query_timeout"]
                == 503
            )
        if identifier == "CACHE_OUTAGE":
            return (
                data["negative_cases"]["expired_backend_during_outage"]
                == data["negative_cases"]["cold_outage"]
                == 503
                and data["journal_healthy_during_outage"]
                and data["actual_cp_container_stopped"]
            )
        if identifier == "CACHE_BODY_RECHECK":
            return (
                data["preflight_status"] == 200
                and data["after_body_status"] == 401
                and data["preflight_at"] < data["expiry"] < data["received_at"]
            )
        return (
            data["expiry"] == data["delayed_query_sent_at"] + 60
            and data["delayed_pre_revocation_response"] == "f|"
            and data["revocation_commit_bracket"][1] < data["expiry"]
            and data["after_body_status"] == 401
        )
    raise KeyError(identifier)
