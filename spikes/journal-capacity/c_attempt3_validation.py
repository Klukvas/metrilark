"""Validate raw causal evidence; summaries cannot establish success."""
from __future__ import annotations

from bisect import bisect_left
import re
from typing import Any

from c_clock_classifier import decision

COMPLETION_FIELDS = {"reader_read": "read_end_us", "round_start": "start_us",
                     "round_end": "end_us", "standby_end": "end_us", "detach": "completed_us",
                     "detach_start": "start_us", "drop_start": "start_us",
                     "drop_commit": "committed_us", "standby_replay": "observed_us",
                     "canary_start": "start_us", "expected_canaries": "recorded_us", "step": "end_us"}


def envelope_problems(record: dict[str, Any]) -> list[str]:
    field = COMPLETION_FIELDS.get(record["kind"])
    if field is None:
        return []
    value = record["data"].get(field)
    if type(value) is not int or record["observed_us"] < value:
        return ["raw envelope precedes/misses action completion: " + record["kind"]]
    return []


def check_causality(records: list[dict[str, Any]]) -> list[str]:
    def one(kind: str, name: str | None = None) -> dict[str, Any]:
        rows = [row for row in records if row["kind"] == kind
                and (name is None or row["data"].get("name") == name)]
        if len(rows) != 1:
            raise ValueError("missing/duplicate causal mark")
        return rows[0]

    problems: list[str] = []

    def edge(before: dict[str, Any], after: dict[str, Any], field: str | None) -> None:
        next_start = after["observed_us"] if field is None else after["data"][field]
        if (type(next_start) is not int or before["seq"] >= after["seq"]
                or before["observed_us"] > next_start):
            problems.append("raw causal order/envelope: " + before["kind"] + " -> " + after["kind"])

    try:
        expected, due, start = (one(kind) for kind in ("expected_canaries", "due_anchor", "round_start"))
        drain, inventory = (one("step", name) for name in ("reader_drain", "final_inventory"))
        detaches = [row for row in records if row["kind"] == "detach"]
        commits = [row for row in records if row["kind"] == "drop_commit"]
        if len(detaches) != 2 or len(commits) != 2:
            raise ValueError("missing causal leaf marks")
        drop, primary, end = one("drop_start"), one("step", "primary_log"), one("round_end")
        replay, standby_log, standby_end = one("standby_replay"), one("step", "standby_log"), one("standby_end")
        canary_start, scan, final = one("canary_start"), one("step", "post_drop_canary_scans"), one("native_result")
        edge(expected, due, None)
        edge(due, start, "start_us")
        preflight = one("step", "preflight")
        readers = [row for row in records if row["kind"] == "reader_read"]
        if not readers:
            raise ValueError("missing causal readers")
        for reader in readers:
            edge(preflight, reader, "received_us")
            edge(due, reader, "received_us")
            edge(reader, start, "start_us")
        for before, after, field in (
            (start, drain, "start_us"), (drain, detaches[0], "start_us"),
            (detaches[0], detaches[1], "start_us"), (detaches[1], inventory, "start_us"),
            (inventory, drop, "start_us"), (drop, commits[0], "committed_us"),
            (commits[0], commits[1], "committed_us"), (commits[1], primary, "start_us"),
            (primary, end, "end_us"), (end, replay, "observed_us"),
            (replay, standby_log, "start_us"), (standby_log, standby_end, "end_us"),
            (standby_end, canary_start, "start_us"), (canary_start, scan, "end_us"),
            (scan, final, None),
        ):
            edge(before, after, field)
        if canary_start["data"]["start_us"] != scan["data"]["start_us"]:
            problems.append("canary start disagrees with scan window")
    except (KeyError, TypeError, ValueError, IndexError):
        problems.append("missing/invalid raw causal marks")
    return problems


def check_drain(step: dict[str, Any]) -> dict[str, Any]:
    rows = step.get("backends")
    if not isinstance(rows, list):
        return decision([], ["missing raw pg_stat_activity drain rows"])
    valid = all(isinstance(row, list) and len(row) == 1 and isinstance(row[0], str)
                and row[0].isdigit() and int(row[0]) > 0 for row in rows)
    return decision(["privacy incident/CLOSED: raw readers not drained"] if rows else [],
                    [] if valid else ["invalid raw pg_stat_activity drain rows"])


def check_catalog(catalog: dict[str, Any], objects: list[dict[str, Any]]) -> dict[str, Any]:
    failures, incomplete = [], []
    counts = catalog.get("objects_and_inherits")
    if (not isinstance(counts, list) or len(counts) != 1 or not isinstance(counts[0], list)
            or len(counts[0]) != 2 or not all(isinstance(value, str) and value.isdigit() for value in counts[0])):
        incomplete.append("missing/invalid raw catalog counts")
    elif any(int(value) != 0 for value in counts[0]):
        failures.append("privacy incident/CLOSED: raw catalog objects/inherits remain")
    expected = {(row["oid"], row["tablespace"], row["filenode"]) for row in objects}
    checks = catalog.get("filenode_relations")
    actual = []
    if not isinstance(checks, list):
        incomplete.append("missing raw filenode relations")
    else:
        for check in checks:
            if (not isinstance(check, dict) or set(check) != {"oid", "tablespace", "filenode", "rows"}
                    or not all(isinstance(check[key], str) for key in ("oid", "tablespace", "filenode"))):
                incomplete.append("invalid raw filenode identity/check")
                continue
            actual.append((check["oid"], check["tablespace"], check["filenode"]))
            rows = check["rows"]
            if rows != [[None]]:
                if (isinstance(rows, list) and len(rows) == 1 and isinstance(rows[0], list)
                        and len(rows[0]) == 1 and isinstance(rows[0][0], str) and rows[0][0]):
                    failures.append("privacy incident/CLOSED: raw filenode owner remains")
                else:
                    incomplete.append("missing/invalid raw filenode relation row")
        if len(actual) != len(set(actual)) or set(actual) != expected:
            incomplete.append("incomplete/duplicate raw filenode identity coverage")
    derived_gone = not failures and not incomplete
    if "gone" in catalog and (type(catalog["gone"]) is not bool or catalog["gone"] != derived_gone):
        incomplete.append("catalog gone summary contradicts raw observations")
    return {**decision(failures, incomplete), "gone": derived_gone}


def check_witness_windows(row: dict[str, Any], lower: int, upper: int, node: str) -> list[str]:
    problems = []
    try:
        timestamps = [row["sql"]["observed_monotonic_us"], row["catalog"]["observed_monotonic_us"]]
        native = row["native"]
        if not isinstance(native, list) or not native:
            raise ValueError("missing native observations")
        timestamps += [item["observed_monotonic_us"] for item in native]
        if any(type(value) is not int or not lower <= value <= upper for value in timestamps):
            problems.append(node + ": SQL/native/catalog witness outside window")
        if any(item.get("node") != node for item in native):
            problems.append(node + ": native witness node mismatch")
    except (KeyError, TypeError, ValueError):
        problems.append(node + ": missing/invalid witness timestamps")
    return problems


def check_canaries(expected: dict[str, Any], scan: dict[str, Any]) -> dict[str, Any]:
    failures, incomplete = [], []
    values = expected.get("canaries")
    if (not isinstance(values, list) or len(values) != 2 or not all(isinstance(value, str)
            and re.fullmatch(r"C210_[a-f0-9]+", value) for value in values) or len(set(values)) != 2):
        return decision([], ["missing/invalid expected canary identities"])
    nodes = scan.get("results")
    if not isinstance(nodes, list):
        return decision([], ["incomplete raw canary node matrix"])
    if len(nodes) != 2:
        incomplete.append("incomplete raw canary node matrix")
    names = []
    for node in nodes:
        try:
            name, observed, rows = node["node"], node["observed_monotonic_us"], node["results"]
            if not isinstance(name, str):
                raise ValueError("invalid node")
            names.append(name)
            if type(observed) is not int or not scan["start_us"] <= observed <= scan["end_us"]:
                incomplete.append("canary node timestamp outside scan window")
            if not isinstance(rows, list) or len(rows) != 4:
                incomplete.append("incomplete raw canary observation matrix")
            pairs = []
            for row in rows:
                value, wal, paths = row["canary"], row["wal"], row["paths"]
                if wal is False and value in values and isinstance(paths, list) and paths:
                    failures.append("privacy incident/CLOSED: raw post-DROP canary")
                if (value not in values or type(wal) is not bool or not isinstance(paths, list)
                        or not all(isinstance(path, str) and path for path in paths)):
                    incomplete.append("invalid raw canary identity/wal/paths")
                    continue
                pairs.append((value, wal))
                stamp = row["observed_monotonic_us"]
                if type(stamp) is not int or not scan["start_us"] <= stamp <= observed <= scan["end_us"]:
                    incomplete.append("canary observation timestamp outside scan window")
            if len(pairs) != len(set(pairs)) or set(pairs) != {(value, wal) for value in values for wal in (False, True)}:
                incomplete.append("incomplete/duplicate raw canary identity matrix")
        except (KeyError, TypeError, ValueError):
            incomplete.append("missing/invalid raw canary observation")
    if len(names) != 2 or set(names) != {"primary", "standby"}:
        incomplete.append("missing/duplicate raw canary nodes")
    return decision(failures, incomplete)


# Sealed with source before execution; this is correlation tolerance, no budget.
WALL_ANCHOR_TOLERANCE_NS = 5_000_000
EXPECTED_WRITERS = tuple(range(48))


def check_reader_roster(records: list[dict[str, Any]]) -> list[str]:
    try:
        rosters = [row["data"] for row in records if row["kind"] == "readers"]
        if len(rosters) != 1 or not isinstance(rosters[0]["admissions"], list):
            raise ValueError("missing admission roster")
        admitted = [row["writer"] for row in rosters[0]["admissions"]]
        readers = [row["data"]["writer"] for row in records if row["kind"] == "reader_read"]
        rejected = [row["data"]["writer"] for row in records if row["kind"] == "reader_not_admitted"]
        for identities in (admitted, readers, rejected):
            if (any(type(value) is not int or value not in EXPECTED_WRITERS for value in identities)
                    or len(identities) != len(set(identities))):
                raise ValueError("duplicate/unknown writer")
        if (sorted(readers) != sorted(admitted) or set(admitted) & set(rejected)
                or sorted(admitted + rejected) != list(EXPECTED_WRITERS)):
            raise ValueError("incomplete reader/admission coverage")
    except (KeyError, TypeError, ValueError):
        return ["missing/duplicate/unknown reader marks against 48-writer admission roster"]
    return []


def check_wall_anchors(records: list[dict[str, Any]], monitors: dict[str, Any]) -> list[str]:
    """Bind journal Python monotonic envelopes and event wall anchors to host samples."""
    problems = []
    try:
        host = monitors["host"]
        metas = [row for row in host if row.get("type") == "meta"]
        # Journal and c_runtime.now use time.monotonic_ns, never MONOTONIC_RAW.
        if len(metas) != 1 or metas[0]["clock"] != "time.monotonic_ns":
            raise ValueError("host/journal monotonic clocks differ")
        samples = [row for row in host if row.get("type") == "sample"]
        ticks = [row["mono_ns"] for row in samples]
        if len(ticks) < 2 or any(type(tick) is not int for tick in ticks) or any(
                b <= a for a, b in zip(ticks, ticks[1:])):
            raise ValueError("missing/invalid host samples")
        for record in records:
            tick, wall = record["observed_us"] * 1000, record["wall_utc_ns"]
            if not ticks[0] <= tick <= ticks[-1]:
                problems.append("journal wall envelope outside host monitor")
                continue
            index = bisect_left(ticks, tick)
            neighbors = [samples[index]] if ticks[index] == tick else samples[index - 1:index + 1]
            for sample in neighbors:
                projected = sample["realtime_ns"] + tick - sample["mono_ns"]
                if abs(wall - projected) > WALL_ANCHOR_TOLERANCE_NS + sample["read_span_ns"]:
                    problems.append("journal wall/monotonic envelope contradicts host monitor")
                    break
            anchor_fields = {"reader_read": ("actual_received_utc_ns", "received_us"),
                             "standby_end": ("actual_readback_utc_ns", "end_us"),
                             "runner_start": ("started_utc_ns", None)}
            if record["kind"] in anchor_fields:
                wall_field, mono_field = anchor_fields[record["kind"]]
                data = record["data"]
                anchor = data[wall_field]
                mono = data[mono_field] * 1000 if mono_field else tick
                if type(anchor) is not int or type(mono) is not int or mono > tick:
                    raise ValueError("invalid wall anchor")
                # received_at is captured before the READ, envelope afterwards.
                if abs(anchor + tick - mono - wall) > WALL_ANCHOR_TOLERANCE_NS:
                    problems.append("payload wall anchor contradicts journal envelope")
    except (KeyError, TypeError, ValueError, IndexError, AttributeError):
        problems.append("missing/invalid wall anchor or host monotonic correlation")
    return problems
