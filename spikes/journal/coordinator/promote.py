"""Fenced local journal promote and fake-sink replay policy; run after timings."""

from __future__ import annotations

import time
from typing import Any
from partitions import execute
from runtime import (
    ROOT,
    docker,
    owned,
    receiver_signal,
    save,
    sync_ready,
    until,
)
from wire import Pg
from replay_policy import model_case


def checkpoint_cases(rows: list[list[str]]) -> list[dict[str, Any]]:
    # Actual PG rows remain cursor facts; synthetic accepted identity is policy-only.
    return [
        model_case(
            (int(rows[ch][0]), int(rows[ch][1])),
            (int(rows[ledger][0]), int(rows[ledger][1])),
            rows[2:],
        )
        for ch, ledger in ((1, 3), (3, 1))
    ]


def run() -> dict[str, Any]:
    sync_ready()
    primary, standby = owned("primary"), owned("standby")
    with Pg() as admin:
        execute(
            admin,
            "CREATE TABLE journal.promote_meta(epoch int); INSERT INTO journal.promote_meta VALUES(1)",
        )
        execute(
            admin,
            "CREATE TABLE journal.promote_event(txid xid8 DEFAULT pg_current_xact_id(),seq bigint GENERATED ALWAYS AS IDENTITY,accepted_at timestamptz DEFAULT clock_timestamp(),marker text)",
        )
        execute(
            admin,
            "INSERT INTO journal.promote_event(marker) SELECT 'stable_'||i::text FROM generate_series(1,6)i",
        )
        stable = admin.query(
            "SELECT txid::text,seq::text,accepted_at::text,marker FROM journal.promote_event ORDER BY txid,seq"
        )["rows"]
        before_timeline = admin.scalar(
            "SELECT timeline_id::text FROM pg_control_checkpoint()"
        )
        system_identifier = admin.scalar(
            "SELECT system_identifier::text FROM pg_control_system()"
        )
    sync_ready()
    receiver_pid = receiver_signal("STOP")
    receiver_state = docker(
        "exec",
        standby,
        "bash",
        "-c",
        'while IFS=: read -r name value; do case "$name" in State|Pid|Name) printf "%s:%s\n" "$name" "$value";; esac; done < "/proc/$1/status"',
        "state",
        str(receiver_pid),
    )
    assert "T (stopped)" in receiver_state
    with Pg(port=26433) as replica, Pg() as admin:
        baseline_lsn = replica.query(
            "SELECT pg_last_wal_receive_lsn()::text,pg_last_wal_replay_lsn()::text"
        )["rows"]
        baseline_flush = admin.scalar(
            "SELECT flush_lsn::text FROM pg_stat_replication WHERE application_name='journal_standby'"
        )
    save(
        "promote-precondition",
        {
            "receiver_pid": receiver_pid,
            "receiver_proc_state": receiver_state,
            "baseline_receive_replay": baseline_lsn,
            "baseline_flush": baseline_flush,
            "outcome": "PASS",
        },
    )
    with Pg() as admin:
        execute(
            admin, "INSERT INTO journal.promote_event(marker) VALUES('lost_local_tail')"
        )
        old_issued = admin.query(
            "SELECT seq::text,txid::text FROM journal.promote_event ORDER BY seq"
        )["rows"]
        old_last = admin.scalar(
            "SELECT last_value::text FROM journal.promote_event_seq_seq"
        )
        old_lsn = admin.scalar("SELECT pg_current_wal_flush_lsn()::text")
    with Pg(port=26433) as replica:
        replica_before = replica.query(
            "SELECT pg_last_wal_replay_lsn()::text,(SELECT count(*) FROM journal.promote_event)::text"
        )["rows"]
        assert (
            replica.scalar(
                "SELECT count(*) FROM journal.promote_event WHERE marker='lost_local_tail'"
            )
            == "0"
        )
    # Fence exact owned old primary before allowing the receiver to resume or promoting.
    docker("stop", primary)
    state = __import__("json").loads(docker("inspect", primary))[0]["State"]
    assert state["Running"] is False
    save(
        "promote-fence",
        {
            "old_primary_container": primary,
            "Running": state["Running"],
            "FinishedAt": state["FinishedAt"],
            "receiver_pid": receiver_pid,
            "old_primary_flush_lsn": old_lsn,
            "standby_before_fence": replica_before,
            "outcome": "PASS",
        },
    )
    # Discard a stopped receiver's old TCP buffer only after fencing, before restart.
    assert receiver_signal("TERM") == receiver_pid
    assert receiver_signal("CONT") == receiver_pid
    with Pg(port=26433) as replica:
        until(
            lambda: replica.scalar(
                f"SELECT count(*) FROM pg_stat_wal_receiver WHERE pid={receiver_pid}"
            )
            == "0"
        )
        tail_before_promote = replica.scalar(
            "SELECT count(*) FROM journal.promote_event WHERE marker='lost_local_tail'"
        )
    process_exit = docker(
        "exec",
        standby,
        "bash",
        "-c",
        'if test -e "/proc/$1/status"; then echo present; else echo exited; fi',
        "state",
        str(receiver_pid),
    )
    save(
        "promote-tail-check",
        {
            "receiver_pid": receiver_pid,
            "process_state": process_exit,
            "oldtail_count_before_promote": tail_before_promote,
            "outcome": "PASS"
            if tail_before_promote == "0" and process_exit == "exited"
            else "CONTRADICTED",
        },
    )
    assert tail_before_promote == "0" and process_exit == "exited"
    override = ROOT / "promoted.yml"
    override.write_text(
        "services:\n  standby:\n    mem_limit: 3g\n    command:\n      - |\n        exec gosu postgres postgres -D /var/lib/postgresql/18/docker -c max_connections=60 -c max_locks_per_transaction=1024 -c shared_buffers=1GB -c synchronous_standby_names= -c hot_standby_feedback=off\n"
    )
    docker(
        "compose",
        "--env-file",
        "/dev/null",
        "-f",
        str(ROOT / "compose.yml"),
        "-f",
        str(override),
        "up",
        "-d",
        "--no-deps",
        "standby",
    )
    deadline = time.monotonic() + 30
    while True:
        try:
            promoted = Pg(port=26433)
            break
        except (OSError, EOFError, RuntimeError):
            if time.monotonic() > deadline:
                raise
            time.sleep(0.1)
    try:
        assert promoted.scalar("SHOW shared_buffers") == "1GB"
        assert promoted.scalar("SELECT pg_is_in_recovery()") == "t"
        execute(promoted, "SELECT pg_promote(true,30)")
        assert promoted.scalar("SELECT pg_is_in_recovery()") == "f"
        assert (
            promoted.scalar("SELECT system_identifier::text FROM pg_control_system()")
            == system_identifier
        )
        last_replay = promoted.scalar("SELECT pg_last_wal_replay_lsn()::text")
        sequence_before = int(
            promoted.scalar(
                "SELECT last_value::text FROM journal.promote_event_seq_seq"
            )
            or "0"
        )
        # Literal ADR §4: last_value + 10^9. No LSN-derived replacement formula.
        execute(promoted, "BEGIN")
        execute(promoted, "UPDATE journal.promote_meta SET epoch=epoch+1")
        execute(
            promoted,
            f"SELECT setval('journal.promote_event_seq_seq',{sequence_before + 1_000_000_000})",
        )
        execute(promoted, "COMMIT")
        next_value = int(
            promoted.scalar(
                "INSERT INTO journal.promote_event(marker) VALUES('new_timeline') RETURNING seq::text"
            )
            or "0"
        )
        assert next_value > max(int(row[0]) for row in old_issued)
        timeline = promoted.scalar(
            "SELECT timeline_id::text FROM pg_control_checkpoint()"
        )
        # The live timeline appears in WAL filename before a new checkpoint updates control.
        wal_file = promoted.scalar("SELECT pg_walfile_name(pg_current_wal_lsn())")
        assert int(str(wal_file)[:8], 16) > int(before_timeline or "0")
        lost = promoted.scalar(
            "SELECT count(*) FROM journal.promote_event WHERE marker='lost_local_tail'"
        )
        assert lost == "0"
        restored = promoted.query(
            "SELECT txid::text,seq::text,accepted_at::text,marker FROM journal.promote_event WHERE marker LIKE 'stable_%' ORDER BY txid,seq"
        )["rows"]
        replay = checkpoint_cases(restored)
        missing_cursor = (int(stable[0][0]), 0)
        exact_cursor_row = promoted.scalar(
            f"SELECT count(*) FROM journal.promote_event WHERE txid='{missing_cursor[0]}'::xid8 AND seq={missing_cursor[1]}"
        )
        assert exact_cursor_row == "0"
        fallback = promoted.query(
            f"SELECT seq::text FROM journal.promote_event WHERE (txid,seq)>('{missing_cursor[0]}'::xid8,{missing_cursor[1]}) ORDER BY txid,seq"
        )["rows"]
        assert len(fallback) == 7
        return {
            "run_id": time.time_ns(),
            "version": "180006",
            "old_primary_fenced_container": primary,
            "fence_state": {
                "Running": state["Running"],
                "FinishedAt": state["FinishedAt"],
            },
            "new_primary_container": owned("standby"),
            "system_identifier": system_identifier,
            "old_issued": old_issued,
            "old_sequence_last": old_last,
            "old_primary_flush_lsn": old_lsn,
            "receiver_pid": receiver_pid,
            "receiver_proc_state": receiver_state,
            "baseline_receive_replay": baseline_lsn,
            "baseline_flush": baseline_flush,
            "receiver_exit_after_fence": process_exit,
            "oldtail_before_promote": tail_before_promote,
            "replica_before_fence": replica_before,
            "last_replayed_lsn": last_replay,
            "sequence_before_shift": sequence_before,
            "shift": 1_000_000_000,
            "new_seq": next_value,
            "epoch": promoted.scalar("SELECT epoch FROM journal.promote_meta"),
            "old_timeline": before_timeline,
            "control_timeline_after": timeline,
            "new_wal_filename": wal_file,
            "lost_local_tail_count": lost,
            "checkpoint_orderings": replay,
            "missing_cursor_fallback": {
                "position": missing_cursor,
                "row_count": exact_cursor_row,
                "first_cycle_partition_cutoff": None,
                "selected": fallback,
            },
            "resource_promote": {
                "mem_limit_bytes": __import__("json").loads(
                    docker("inspect", owned("standby"))
                )[0]["HostConfig"]["Memory"],
                "shared_buffers": promoted.scalar("SHOW shared_buffers"),
            },
            "limits": "fake sink proves policy ordering and replay identity only; actual ClickHouse restored dedup owned by3-07; control-plane promote not implemented",
            "outcome": "PASS",
        }
    finally:
        promoted.close()


if __name__ == "__main__":
    try:
        result = run()
        save("promote", result)
        print("promote", result["outcome"], flush=True)
    finally:
        container = owned("standby")
        if __import__("json").loads(docker("inspect", container))[0]["State"][
            "Running"
        ]:
            docker(
                "exec",
                container,
                "bash",
                "-c",
                'for f in /proc/[0-9]*/status; do p=${f#/proc/}; p=${p%/status}; if [ "$p" -gt 1 ] && test -r "$f" && grep -q "State:.*T" "$f"; then kill -CONT "$p"; fi; done',
            )
