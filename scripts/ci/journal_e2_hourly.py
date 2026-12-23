"""E2 R5 vectors: quota_usage_hourly Covered/Unavailable, scope, window and signed mappings."""
from __future__ import annotations

import importlib.util
import json
import sys
from pathlib import Path
from typing import Any


def _support() -> Any:
    if "journal_e2_support" not in sys.modules:
        spec = importlib.util.spec_from_file_location("journal_e2_support", Path(__file__).with_name("journal_e2_support.py"))
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        sys.modules["journal_e2_support"] = module
        spec.loader.exec_module(module)
    return sys.modules["journal_e2_support"]


s = _support()
HOUR = 3600
SNAPSHOT = ("INSERT INTO journal.budget_snapshot(scope,unprocessed_bytes,organization_unprocessed_bytes,side_pool_bytes,"
            "organization_side_bytes,key_bytes,organization_key_bytes,free_bytes,mode,n_live,horizon_lag_ms,written_at) "
            "VALUES ('global',0,0,0,0,0,0,0,'synchronous',0,0,now())")


def base(db: Any) -> int:
    return int(s.value(db, "SELECT extract(epoch FROM date_trunc('hour', now(), 'UTC'))::bigint"))


def initial(db: Any, *, cut: tuple[str, int] | None = None) -> int:
    """Trusted e1 bootstrap plus 2-03 sampler fixtures (cursor and unseeded snapshot)."""
    s.bootstrap(db)
    txid, seq = cut or (None, None)
    s.run(db, f"INSERT INTO journal.sampler_cursor(dataset_id,activation_id,epoch,txid,seq) VALUES "
              f"('{s.dataset(db)}','{s.activation(db)}',1,{s.literal(txid)}::xid8,{s.literal(seq)}::bigint);" + SNAPSHOT)
    return base(db)


def usage(db: Any, rows: list[tuple[str, int, int, int, int, int]]) -> None:
    """(organization, env_kind, source_class, bill_class, hour epoch, count) true-hourly source rows."""
    values = ",".join(f"('{org}','{s.PROJECT}',{env},{source},{bill},to_timestamp({hour}),{count})"
                      for org, env, source, bill, hour, count in rows)
    s.run(db, "INSERT INTO journal.quota_usage(organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count) VALUES " + values)


def hourly(db: Any, start: int, end: int, organization: str | None = None, role: str = "postgres",
           session: str = "") -> list[dict[str, Any]]:
    output = s.run(db, session + f"""SELECT COALESCE(json_agg(json_build_object('kind',t.evidence_kind,'reason',t.unavailable_reason,
 'scope_kind',t.organization_scope_kind,'scope_id',t.organization_scope_id,'dataset',t.source_dataset_id,
 'activation',t.source_activation_id,'epoch',t.source_epoch,'cut_txid',t.cut_txid::text,'cut_seq',t.cut_seq::text,
 'snapshot',t.source_snapshot_id,'from',extract(epoch FROM t.scope_from)::bigint,'to',extract(epoch FROM t.scope_to)::bigint,
 'org',t.organization_id,'project',t.project_id,'env',t.env_kind,'source',t.source_class,
 'hour',extract(epoch FROM t.hour_utc)::bigint,'billable',t.billable::text,'diagnostic',t.diagnostic::text) ORDER BY t.n),'[]')
FROM journal.quota_usage_hourly(to_timestamp({start}),to_timestamp({end}),{s.literal(organization)}::uuid) WITH ORDINALITY
  t(evidence_kind,unavailable_reason,organization_scope_kind,organization_scope_id,source_dataset_id,source_activation_id,
    source_epoch,cut_txid,cut_seq,source_snapshot_id,scope_from,scope_to,organization_id,project_id,env_kind,source_class,
    hour_utc,billable,diagnostic,n)""", role)
    return json.loads(output)


DATA = ("org", "project", "env", "source", "hour", "billable", "diagnostic")
HEADER = ("dataset", "activation", "epoch", "cut_txid", "cut_seq", "snapshot")


def covered(db: Any, result: list[dict[str, Any]], start: int, end: int, organization: str | None = None) -> list[dict[str, Any]]:
    """Validate the Covered envelope and return the typed rows."""
    assert result and result[0]["kind"] == "header", result
    header = result[0]
    assert all(header[key] is None for key in DATA) and header["reason"] is None, header
    assert (header["from"], header["to"]) == (start, end), header
    assert (header["scope_kind"], header["scope_id"]) == (("All", None) if organization is None else ("One", organization)), header
    assert header["dataset"] == s.dataset(db) and header["activation"] == s.activation(db) and header["epoch"] == 1 and header["snapshot"], header
    rows = result[1:]
    for row in rows:
        assert row["kind"] == "row" and row["reason"] is None, row
        assert all(row[key] == header[key] for key in (*HEADER, "scope_kind", "scope_id", "from", "to")), (header, row)
        assert all(row[key] is not None for key in DATA) and int(row["billable"]) >= 0 and int(row["diagnostic"]) >= 0, row
        assert start <= row["hour"] < end and (organization is None or row["org"] == organization), row
    return rows


def unavailable(result: list[dict[str, Any]], reason: str, start: int, end: int, organization: str | None = None) -> None:
    assert len(result) == 1, result
    row = result[0]
    assert (row["kind"], row["reason"], row["from"], row["to"]) == ("unavailable", reason, start, end), row
    assert (row["scope_kind"], row["scope_id"]) == (("All", None) if organization is None else ("One", organization)), row
    assert all(row[key] is None for key in (*DATA, *HEADER)), row


def per_hour(rows: list[dict[str, Any]]) -> dict[int, int]:
    totals: dict[int, int] = {}
    for row in rows:
        totals = {**totals, row["hour"]: totals.get(row["hour"], 0) + int(row["billable"])}
    return totals


def case_r5_initial_e1_covered(db: Any) -> None:
    now = initial(db)
    h1, h2 = now - 2 * HOUR, now - HOUR
    usage(db, [(s.ORG_A, 1, 1, 1, h1, 10), (s.ORG_A, 1, 1, 2, h1, 4), (s.ORG_A, 1, 1, 3, h1, 3),
               (s.ORG_A, 2, 2, 1, h2, 5), (s.ORG_A, 1, 1, 2, h2, 9), (s.ORG_A, 1, 1, 1, now - 5 * HOUR, 99)])
    rows = covered(db, hourly(db, now - 3 * HOUR, now, role="ledger_journal"), now - 3 * HOUR, now)
    actual = sorted((row["hour"], row["env"], row["source"], row["billable"], row["diagnostic"]) for row in rows)
    # bill_class split into billable/diagnostic; a bot-only group is not a data row; out-of-scope hour excluded.
    assert actual == [(h1, "production", "public_browser", "10", "3"), (h2, "staging", "trusted_server", "5", "0")], actual


def case_r5_hourly_distribution_not_total(db: Any) -> None:
    now = initial(db)
    h1, h2 = now - 2 * HOUR, now - HOUR
    # Journal truth is asymmetric 4k+0: a provider that spread the window total
    # over hours (2k+2k) would match the first CP candidate and fail here.
    usage(db, [(s.ORG_A, 1, 1, 1, h1, 4000)])
    journal = per_hour(covered(db, hourly(db, h1, now), h1, now))
    assert journal == {h1: 4000}, journal
    # Both equal-total CP vectors stay (2k+2k, 3k+1k); the journal total is
    # asserted once instead of being re-checked inside a loop per CP constant.
    assert sum(journal.values()) == 4000
    for control_plane in ({h1: 2000, h2: 2000}, {h1: 3000, h2: 1000}):
        assert sum(control_plane.values()) == 4000, control_plane
        wrong = sorted(hour for hour in control_plane if journal.get(hour, 0) != control_plane[hour])
        assert wrong == [h1, h2], (control_plane, journal)
    print("journal-e2-r5_hourly: per-hour truth comes from the function output; the CP comparison itself is 3-03 (hand-off)", flush=True)


def case_r5_cp40h_j30h_full_hourly(db: Any) -> None:
    now = initial(db)
    usage(db, [(s.ORG_A, 1, 1, 1, now - hour * HOUR, 1) for hour in range(1, 31)])
    rows = covered(db, hourly(db, now - 40 * HOUR, now), now - 40 * HOUR, now)
    hours = per_hour(rows)
    # Hours 31..40 have no journal rows: Covered zero only because the header proves the whole scope.
    assert len(hours) == 30 and all(hours.get(now - hour * HOUR, 0) == (1 if hour <= 30 else 0) for hour in range(1, 41))
    start = now - 62 * 24 * HOUR - HOUR
    unavailable(hourly(db, start, start + 40 * HOUR), "insufficient_evidence", start, start + 40 * HOUR)


def case_r5_folded_only_seed(db: Any) -> None:
    now = initial(db)
    usage(db, [(s.ORG_A, 1, 1, 1, now - HOUR, 7)])
    s.run(db, "UPDATE journal.budget_snapshot SET seeded_epoch=1")
    unavailable(hourly(db, now - 2 * HOUR, now), "folded_only", now - 2 * HOUR, now)
    s.run(db, "UPDATE journal.budget_snapshot SET seeded_epoch=NULL")
    s.run(db, f"UPDATE journal.budget_snapshot SET seed_op_id='{s.uuid_for('s', 'seed')}',seed_phase='held_old_source',"
              f"seed_target_dataset_id='{s.dataset(db)}',seed_target_activation_id='{s.activation(db)}',seed_target_epoch=1,"
              "seed_old_source_sha256=decode(repeat('ab',32),'hex')")
    unavailable(hourly(db, now - 2 * HOUR, now), "folded_only", now - 2 * HOUR, now)


def case_r5_two_seeds_generation(db: Any) -> None:
    now = initial(db)
    usage(db, [(s.ORG_A, 1, 1, 1, now - HOUR, 7)])
    s.run(db, f"INSERT INTO journal.budget_snapshot(scope,organization_id,unprocessed_bytes,organization_unprocessed_bytes,"
              f"side_pool_bytes,organization_side_bytes,key_bytes,organization_key_bytes,free_bytes,mode,n_live,horizon_lag_ms,"
              f"written_at,seeded_epoch) VALUES ('organization','{s.ORG_A}',0,0,0,0,0,0,0,'synchronous',0,0,now(),1);"
              "UPDATE journal.budget_snapshot SET seeded_epoch=1 WHERE scope='global'")
    unavailable(hourly(db, now - 2 * HOUR, now), "folded_only", now - 2 * HOUR, now)
    s.run(db, "UPDATE journal.budget_snapshot SET seeded_epoch=NULL; DELETE FROM journal.budget_snapshot WHERE scope='organization'")
    s.promote(db, label="hourly-fork", slot="slot_b", incarnation=s.INCARNATION_B)
    meta = s.record(db, "journal_meta")
    s.run(db, f"UPDATE journal.sampler_cursor SET activation_id='{meta['activation_id']}',epoch=2")
    # A new activation without an independent hourly source is folded: no rows, no guessed distribution.
    unavailable(hourly(db, now - 2 * HOUR, now), "folded_only", now - 2 * HOUR, now)


def case_r5_missing_body_gap(db: Any) -> None:
    now = int(s.value(db, "SELECT extract(epoch FROM date_trunc('hour', now(), 'UTC'))::bigint"))
    unavailable(hourly(db, now - HOUR, now), "insufficient_evidence", now - HOUR, now)
    s.bootstrap(db)
    unavailable(hourly(db, now - HOUR, now), "insufficient_evidence", now - HOUR, now)
    sibling = s.uuid_for("x", "sampler-sibling")
    s.run(db, f"INSERT INTO journal.sampler_cursor(dataset_id,activation_id,epoch) VALUES ('{s.dataset(db)}','{sibling}',1)")
    s.run(db, SNAPSHOT)
    unavailable(hourly(db, now - HOUR, now), "insufficient_evidence", now - HOUR, now)
    s.run(db, f"UPDATE journal.sampler_cursor SET activation_id='{s.activation(db)}'; DELETE FROM journal.budget_snapshot")
    unavailable(hourly(db, now - HOUR, now), "insufficient_evidence", now - HOUR, now)
    s.run(db, SNAPSHOT)
    covered(db, hourly(db, now - HOUR, now), now - HOUR, now)


def case_r5_scope_all_one(db: Any) -> None:
    now = initial(db)
    usage(db, [(s.ORG_A, 1, 1, 1, now - HOUR, 3)])
    one_a = covered(db, hourly(db, now - 2 * HOUR, now, s.ORG_A), now - 2 * HOUR, now, s.ORG_A)
    one_b = covered(db, hourly(db, now - 2 * HOUR, now, s.ORG_B), now - 2 * HOUR, now, s.ORG_B)
    every = covered(db, hourly(db, now - 2 * HOUR, now), now - 2 * HOUR, now)
    assert [row["org"] for row in one_a] == [s.ORG_A] and one_b == [] and len(every) == 1
    s.run(db, "UPDATE journal.budget_snapshot SET seeded_epoch=1")
    unavailable(hourly(db, now - 2 * HOUR, now, s.ORG_B), "folded_only", now - 2 * HOUR, now, s.ORG_B)


def case_r5_empty_not_zero(db: Any) -> None:
    now = initial(db)
    result = hourly(db, now - HOUR, now)
    assert len(result) == 1 and covered(db, result, now - HOUR, now) == [], "Covered zero rows carries exactly one header"
    s.run(db, "DELETE FROM journal.sampler_cursor")
    result = hourly(db, now - HOUR, now)
    unavailable(result, "insufficient_evidence", now - HOUR, now)
    assert not any(row["kind"] == "row" for row in result)


def case_r5_window_not_applicable_or_unavailable(db: Any) -> None:
    now = initial(db)
    usage(db, [(s.ORG_A, 1, 1, 1, now - HOUR, 3)])
    # NotApplicable: unchanged initial activation without a seed is the hourly source itself.
    header = hourly(db, now - HOUR, now)[0]
    meta = s.record(db, "journal_meta")
    assert (header["kind"], header["activation"], meta["operation_id"]) == ("header", meta["activation_id"], None)
    # VerifiedSeed: a CP-derived seed is not an independent hourly source -> Unavailable.
    s.run(db, f"UPDATE journal.budget_snapshot SET seed_op_id='{s.uuid_for('s', 'verified')}',seed_phase='verified',"
              f"seed_target_dataset_id='{s.dataset(db)}',seed_target_activation_id='{s.activation(db)}',seed_target_epoch=1,"
              "seed_old_source_sha256=decode(repeat('ab',32),'hex'),seed_input_sha256=decode(repeat('cd',32),'hex'),"
              f"seed_cut_dataset_id='{s.dataset(db)}',seed_cut_activation_id='{s.activation(db)}',seed_cut_epoch=1,"
              f"ledger_final_receipt_id='{s.uuid_for('s', 'receipt')}',seeded_epoch=1")
    unavailable(hourly(db, now - HOUR, now), "folded_only", now - HOUR, now)
    print("journal-e2-r5_window: VerifiedSeed -> Unavailable here; the window comparison itself is 3-03/4-07 (hand-off)", flush=True)


def case_r5_interval_errors(db: Any) -> None:
    now = initial(db)
    for start, end in ((now - HOUR + 1, now), (now - HOUR, now - 1), (now, now), (now, now - HOUR),
                       (now - 62 * 24 * HOUR - HOUR, now)):
        s.fails(db, f"SELECT * FROM journal.quota_usage_hourly(to_timestamp({start}),to_timestamp({end}))", "quota_usage_hourly: invalid hour interval")
    s.fails(db, "SELECT * FROM journal.quota_usage_hourly(NULL,now())", "quota_usage_hourly: invalid hour interval")
    start = now - 62 * 24 * HOUR + 2 * HOUR
    covered(db, hourly(db, start, now), start, now)
    # Exactly 62 days is a valid interval; its newest hour is not yet complete.
    unavailable(hourly(db, start, start + 62 * 24 * HOUR), "insufficient_evidence", start, start + 62 * 24 * HOUR)


def case_r5_retention_boundary_utc_hours(db: Any) -> None:
    """Covered starts no earlier than now-62d+1h in absolute hours, whatever the session TimeZone/DST."""
    now = initial(db)
    safe, edge = now - (62 * 24 - 2) * HOUR, now - (62 * 24 - 1) * HOUR
    for zone in ("UTC", "Europe/Berlin", "America/New_York", "Australia/Lord_Howe"):
        session = f"\\set QUIET on\nSET TimeZone='{zone}';\n"
        covered(db, hourly(db, safe, now, session=session), safe, now)
        # The edge hour may already be deletable by the sampler once now passes its start.
        unavailable(hourly(db, edge, now, session=session), "insufficient_evidence", edge, now)


def case_r5_future_to_hour_unavailable(db: Any) -> None:
    now = initial(db)
    usage(db, [(s.ORG_A, 1, 1, 1, now - HOUR, 5), (s.ORG_A, 1, 1, 1, now, 7)])
    covered(db, hourly(db, now - HOUR, now), now - HOUR, now)
    # The current hour and later have no proven sampler coverage: never Covered-without-rows.
    for end in (now + HOUR, now + 3 * HOUR):
        unavailable(hourly(db, now - HOUR, end), "insufficient_evidence", now - HOUR, end)


def case_r5_bottom_sampler_header(db: Any) -> None:
    now = initial(db)
    header = hourly(db, now - HOUR, now)[0]
    assert (header["kind"], header["cut_txid"], header["cut_seq"]) == ("header", None, None), header
    s.fails(db, "UPDATE journal.sampler_cursor SET seq=101", "sampler_cursor_position_pair_check")
    txid = s.value(db, "SELECT pg_current_xact_id()::text")
    s.run(db, f"UPDATE journal.sampler_cursor SET txid='{txid}',seq=101")
    header = hourly(db, now - HOUR, now)[0]
    assert (header["cut_txid"], header["cut_seq"]) == (txid, "101"), header


def case_signed_int64_mappings(db: Any) -> None:
    now = initial(db, cut=("5", s.WIDTH))
    usage(db, [(s.ORG_A, 1, 1, 1, now - HOUR, s.MAX_I64), (s.ORG_A, 1, 1, 3, now - HOUR, 0)])
    s.run(db, f"INSERT INTO journal.budget_snapshot(scope,organization_id,env_kind,source_class,bill_class,window_count,"
              "window_start,unprocessed_bytes,organization_unprocessed_bytes,side_pool_bytes,organization_side_bytes,key_bytes,"
              f"organization_key_bytes,free_bytes,mode,n_live,horizon_lag_ms,written_at) VALUES ('quota','{s.ORG_A}',1,1,1,"
              f"{s.MIN_I64},date_trunc('month',now()),0,0,0,0,0,0,0,'synchronous',0,0,now())")
    rows = covered(db, hourly(db, now - HOUR, now), now - HOUR, now)
    assert [(row["billable"], row["diagnostic"]) for row in rows] == [(str(s.MAX_I64), "0")], rows
    assert hourly(db, now - HOUR, now)[0]["cut_seq"] == str(s.WIDTH), "largest R(1) cut survives the body unchanged"
    # A signed cut outside R(1..e) passes no Covered header through the body.
    for seq in (-5, s.MIN_I64, s.WIDTH + 1):
        s.run(db, f"UPDATE journal.sampler_cursor SET seq={seq}")
        unavailable(hourly(db, now - HOUR, now), "insufficient_evidence", now - HOUR, now)
    assert s.value(db, "SELECT window_count FROM journal.budget_snapshot WHERE scope='quota'") == str(s.MIN_I64)
    s.fails(db, f"UPDATE journal.quota_usage SET count=-1", "quota_usage_count_check")
    s.fails(db, f"SELECT ({s.MAX_I64}::numeric + 1)::bigint", "out of range")


CASES = [(name.removeprefix("case_"), function) for name, function in list(globals().items()) if name.startswith("case_")]
