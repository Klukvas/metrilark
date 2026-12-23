"""3-02 S4 SQL-level E4 checks on real journal PostgreSQL (journal-schema).

Covers CAS false without H/bytes side effects, exact retry, worker_restart
point lookup without DELETE, bottom-aware SELECT shapes as static SQL, a cheap
CAS80→H150 monotone-H smoke via Rust `commit_processing`, and (when ClickHouse
is reachable) the full Rust `run_once` journal+CH live test.

E4 vectors J150/purge100/restoreJ50/CAS80→H150 and H cleanup 2fork are covered
by E2 2-01 in journal-live (`journal_e2_highwater.case_commit_h_monotone_cursor_rewind`
and maint/lineage cases). They are producer-side SQL properties of
`commit_processing` / H provenance, not of the Rust cycle loop; this quick path
adds an explicit CAS80→H150 smoke so a Rust-shaped helper call is exercised
without waiting for journal-live.

The processing job is registered in the worker binary (3-02 S5).
"""
from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
WORKER = "worker_reader"
CYCLE_SRC = ROOT / "crates/processing/src/journal"
CYCLE_CARGO = ["cargo", "test", "-p", "metrilark-processing", "--test", "cycle_live", "--locked"]
# Full test paths, run one by one with --exact, each on its own clone of the
# journal database: what one test leaves in the cursor, highwater or restart row
# cannot break the next (the read path skips records more than 5 minutes behind
# the cursor). ClickHouse is shared; each test keeps to its own event ids.
# The other cycle_live tests run in `integration`.
CYCLE_TESTS = (
    "run_once_journal_ch_bottom_empty_advance_and_crash_replay",
    "stop_between_raw_checkpoint_cas_keeps_final_sums",
    "bisect_quarantines_bad_row_advances_cursor",
    # Gate 3-08 M2/m2: crash restarts → single row → crash quarantine.
    "restart::crash_restarts_go_single_row_then_quarantine_the_record",
    # Review 3-07 M3: the leader lock stays off the pool.
    "leader::leader_session_keeps_the_lock_across_ticks_and_the_builder",
    # 4-07 S18: replay below the highwater after a cursor rollback.
    "replay::full_replay_from_start_matches_reference",
    "replay::unclean_clickhouse_refuses_start_rollback_replay_no_loss",
)
# A renamed or deleted test makes `--exact` match nothing and exit 0; require
# the one test to have run and passed.
PASSED = re.compile(r"test result: ok\. 1 passed; 0 failed; 0 ignored;")


def listed_cycle_tests(env: dict[str, str]) -> set[str]:
    result = subprocess.run([*CYCLE_CARGO, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=600)
    assert result.returncode == 0, f"cycle_live --list failed: {result.stderr[-4000:]}"
    return {line.removesuffix(": test") for line in result.stdout.splitlines() if line.endswith(": test")}


def check_listed(listed: set[str]) -> None:
    missing = sorted(set(CYCLE_TESTS) - listed)
    assert not missing, f"journal-processing: cycle_live tests not registered: {missing}"


def check_one_passed(name: str, returncode: int, stdout: str) -> None:
    assert returncode == 0 and PASSED.search(stdout), f"{name} failed or did not run: exit={returncode}"


def cycle_database(index: int) -> str:
    """The journal clone of the `index`-th CYCLE_TESTS entry."""
    return f"journal_s4_cycle_{index}"


def outcome(pg: Any, role: str, sql: str) -> tuple[int, str, str]:
    result = subprocess.run(
        pg.cluster.command(role, pg.name),
        input=sql,
        text=True,
        capture_output=True,
        timeout=35,
    )
    return result.returncode, result.stdout, result.stderr


def load_sibling(name: str) -> Any:
    import importlib.util

    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def sources_forbid_cursor_update_and_restart_delete() -> None:
    texts = []
    for path in CYCLE_SRC.rglob("*.rs"):
        code = path.read_text().split("#[cfg(test)]", 1)[0]
        texts.append(code)
    joined = "\n".join(texts)
    assert "UPDATE journal.journal_cursor" not in joined
    assert "UPDATE journal.processing_highwater" not in joined
    assert "DELETE FROM journal.worker_restart" not in joined
    assert "journal.commit_processing" in joined
    assert "processing_leader_try" in joined
    assert "validate_snapshot_origins" in joined
    cycle = (CYCLE_SRC / "cycle.rs").read_text().split("#[cfg(test)]", 1)[0]
    assert "trim_packet(&fetched, deps.profile)" in cycle
    assert "PacketAccumulator::new(BatchProfile::default())" not in cycle
    cas = (CYCLE_SRC / "cas.rs").read_text().split("#[cfg(test)]", 1)[0]
    assert ".take(100)" not in cas
    assert "TooManyOrgs" in cas
    print("journal-processing: sources use commit_processing; no direct cursor/H UPDATE; no restart DELETE PASS", flush=True)


def bottom_sql_shapes() -> None:
    read = (CYCLE_SRC / "read.rs").read_text()
    assert "LowerShape::Bottom" in read and "LowerShape::MissingTimestamp" in read
    assert "LowerShape::KnownTimestamp" in read
    assert "interval '5 minutes'" in read
    assert "validate_snapshot_origins" in read
    bottom_arm = read.split("LowerShape::Bottom =>", 1)[1].split("LowerShape::MissingTimestamp =>", 1)[0]
    assert "e.txid < $1::xid8" in bottom_arm
    assert "(e.txid, e.seq) >" not in bottom_arm
    missing_arm = read.split("LowerShape::MissingTimestamp =>", 1)[1].split("LowerShape::KnownTimestamp =>", 1)[0]
    assert "(e.txid, e.seq) >" in missing_arm
    assert "accepted_at >=" not in missing_arm
    known_arm = read.split("LowerShape::KnownTimestamp =>", 1)[1].split("pub async fn", 1)[0]
    assert "(e.txid, e.seq) >" in known_arm and "accepted_at >=" in known_arm
    print("journal-processing: bottom/missing/known SQL shapes PASS", flush=True)


def cas_false_leaves_no_bytes(pg: Any) -> None:
    """Empty CAS then exact retry → false; no H/bytes side effects; DELETE restart denied."""
    support = load_sibling("journal_e2_support")
    highwater = load_sibling("journal_e2_highwater")
    highwater.ready(pg)
    cycle = highwater.planned(pg, "empty", "s4-empty", until=highwater.at("00:03"))
    assert support.commit(pg, cycle, after="") is True
    snapshot = (
        "SELECT COALESCE((SELECT sum(bytes) FROM journal.org_processed_bytes),0)::text, "
        "COALESCE((SELECT exposure_seq::text FROM journal.processing_highwater), 'null'), "
        "COALESCE((SELECT seq::text FROM journal.journal_cursor), 'null')"
    )
    before = pg.run(snapshot)
    bytes0, hseq, cseq = before.split("\t")
    assert bytes0 == "0", before
    assert support.commit(pg, cycle, after="") is False
    after = pg.run(snapshot)
    assert after == before, (before, after)
    assert after.split("\t") == [bytes0, hseq, cseq]

    code, _, err = outcome(pg, WORKER, "DELETE FROM journal.worker_restart")
    assert code != 0 and "permission denied" in err, err
    print("journal-processing: empty CAS / exact retry false / bytes untouched / restart no DELETE PASS", flush=True)


def cas80_stays_h150_smoke(pg: Any) -> None:
    """Cheap E4 vector: advance H high, rewind cursor, CAS mid → H stays high (CAS80→H150).

    Same monotone property as journal-live E2 `case_commit_h_monotone_cursor_rewind`,
    exercised here so quick journal-schema covers the producer SQL side without
    journal-live. Uses Rust-callable `journal.commit_processing` via worker_reader.

    Clones the already-ready parent (cas_false called ready); do not bootstrap again.
    Restore rewind needs synthetic failover LOGIN/grants (same as E2 run_cases).
    future_logins must not touch product LOGIN roles (ledger_journal / worker_reader).
    """
    support = load_sibling("journal_e2_support")
    highwater = load_sibling("journal_e2_highwater")
    with support.future_logins(pg):
        db = pg.clone("journal_s4_cas80")
        try:
            support.grant_future(db)
            # Parent already has e1 + leaf + counters from cas_false → ready(); copy e1 ids.
            db.e1 = {
                "dataset_id": support.dataset(pg),
                "activation_id": support.activation(pg),
                "incarnation": support.incarnation(pg),
            }
            events = [highwater.event(db, f"00:0{index}", f"cas80-{index}") for index in range(4)]
            assert highwater.advance(db, "cas80-high", events, highwater.at("00:05"))
            high = support.record(db, "processing_highwater")
            assert high["seq"] == events[-1][0][1], high
            # Restore rewinds cursor only (failover named fields); H stays.
            (txid, seq), stamp = events[0]
            support.run(
                db,
                f"UPDATE journal.journal_cursor SET txid='{txid}',seq={seq},accepted_at='{stamp}',"
                f"certificate_kind='restore_floor',prefix_receipt_id='{support.uuid_for('r', 'cas80')}'",
                "failover",
            )
            # Mid CAS (events[1]) like CAS80 while H is at events[-1] (~H150).
            replay = highwater.planned(
                db,
                "already_covered",
                "cas80-mid",
                to=events[1][0],
                next_at=events[1][1],
                until=highwater.at("00:05"),
            )
            assert support.commit(db, replay) is True
            after = support.record(db, "processing_highwater")
            assert after["seq"] == high["seq"] == events[-1][0][1], (high, after)
            assert after["txid"] == high["txid"]
        finally:
            pg.cluster.run(f'DROP DATABASE "{db.name}" WITH (FORCE)')
            pg.harness_databases.discard(db.name)
    print(
        "journal-processing: CAS80→H150 monotone smoke (commit_processing) PASS; "
        "full J150/purge100/restoreJ50/2fork remain E2 journal-live",
        flush=True,
    )


def _clickhouse_reachable() -> bool:
    url = os.environ.get("METRILARK__CLICKHOUSE__URL")
    if not url:
        return False
    try:
        import urllib.request

        urllib.request.urlopen(url, timeout=2).close()
        return True
    except Exception:
        return False


def run_cycle_test(pg: Any, e1: dict[str, Any], env: dict[str, str], index: int, name: str) -> None:
    """One cycle_live test on a fresh clone of the journal, dropped after it."""
    db = pg.clone(cycle_database(index))
    try:
        db.e1 = e1
        result = subprocess.run([*CYCLE_CARGO, name, "--", "--ignored", "--exact", "--nocapture"], cwd=ROOT,
                                env={**env, "METRILARK_S4_JOURNAL_DATABASE": db.name}, text=True,
                                capture_output=True, timeout=600)
        sys.stdout.write(result.stdout[-8000:])
        sys.stderr.write(result.stderr[-4000:])
        check_one_passed(name, result.returncode, result.stdout)
    finally:
        pg.cluster.run(f'DROP DATABASE "{db.name}" WITH (FORCE)')
        pg.harness_databases.discard(db.name)


def run_once_rust_live(pg: Any) -> None:
    """Full Rust run_once on a disposable journal fixture + compose ClickHouse.

    Fail-closed (3-02 S5): journal-schema expects ClickHouse (step_journal_schema
    calls ensure_services). An unreachable warehouse is a FAIL, never a SKIP
    that looks green.
    """
    assert _clickhouse_reachable(), (
        "journal-processing: ClickHouse unreachable; run_once live must FAIL "
        "(not SKIP) when journal-schema expects CH"
    )
    support = load_sibling("journal_e2_support")
    # Inherit ready() state from parent; do not bootstrap again.
    e1 = {
        "dataset_id": support.dataset(pg),
        "activation_id": support.activation(pg),
        "incarnation": support.incarnation(pg),
    }
    env = os.environ.copy()
    env["METRILARK_S4_JOURNAL_HOST"] = "127.0.0.1"
    env["METRILARK_S4_JOURNAL_PORT"] = str(pg.cluster.port)
    env["SQLX_OFFLINE"] = "true"
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))
    # rustup toolchain bin must be visible inside the journal-schema subprocess.
    cargo_home = Path.home() / ".rustup" / "toolchains"
    toolchain_bins = sorted(cargo_home.glob("*/bin"))
    if toolchain_bins:
        env["PATH"] = os.pathsep.join(
            [str(p) for p in toolchain_bins] + [env.get("PATH", "")]
        )
    check_listed(listed_cycle_tests(env))
    for index, name in enumerate(CYCLE_TESTS):
        run_cycle_test(pg, e1, env, index, name)
    print("journal-processing: Rust run_once + E5 bisect/stop-between live PASS", flush=True)


def run(pg: Any) -> None:
    sources_forbid_cursor_update_and_restart_delete()
    bottom_sql_shapes()
    cas_false_leaves_no_bytes(pg)
    cas80_stays_h150_smoke(pg)
    run_once_rust_live(pg)
