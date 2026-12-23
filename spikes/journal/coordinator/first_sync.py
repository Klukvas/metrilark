"""Earliest actual SyncRep/xmin observation; expected ADR assertion kept explicit."""

from __future__ import annotations

import time
from runtime import owned, receiver_signal, save, sync_ready, waiting
from wire import Pg
from runtime import resume_receiver_after


@resume_receiver_after
def run() -> dict[str, object]:
    sync_ready()
    primary, standby = owned("primary"), owned("standby")
    with Pg() as observer:
        system = observer.scalar(
            "SELECT system_identifier::text FROM pg_control_system()"
        )
    writer = Pg("ingest_writer")
    evidence: dict[str, object] = {
        "requirement": "sync_visibility_xmin",
        "version": "180006",
        "primary_container": primary,
        "standby_container": standby,
        "system_identifier": system,
        "run_id": time.time_ns(),
        "expected": "invisible AND xmin<=writer_xid",
    }
    try:
        receiver = receiver_signal("STOP")
        writer.query("BEGIN")
        xid = int(writer.scalar("SELECT pg_current_xact_id()::text") or "0")
        marker = f"first_{time.time_ns()}"
        writer.query(f"INSERT INTO journal.marker(id) VALUES ('{marker}')")
        writer.send("COMMIT")
        state = waiting(writer.pid)
        with Pg() as observer:
            during = observer.query(
                f"SELECT count(*),(SELECT pg_snapshot_xmin(pg_current_snapshot())::text),pg_current_wal_flush_lsn()::text,(SELECT flush_lsn::text FROM pg_stat_replication WHERE application_name='journal_standby') FROM journal.marker WHERE id='{marker}'"
            )["rows"][0]
        with Pg("unrelated") as later:
            later_xid = later.scalar(
                "INSERT INTO journal.marker(id) VALUES ('later_'||clock_timestamp()::text) RETURNING txid::text"
            )
        evidence.update(
            {
                "writer_pid": writer.pid,
                "writer_xid": xid,
                "receiver_pid": receiver,
                "confirmed_wait": state,
                "fresh_observer_during": during,
                "later_committed_xid": later_xid,
            }
        )
        receiver_signal("CONT")
        evidence["wire_after_release"] = writer.receive()
        with Pg() as observer:
            evidence["fresh_observer_after"] = observer.query(
                f"SELECT count(*),pg_snapshot_xmin(pg_current_snapshot())::text FROM journal.marker WHERE id='{marker}'"
            )["rows"]
        evidence["outcome"] = (
            "PASS" if during[0] == "0" and int(during[1]) <= xid else "CONTRADICTED"
        )
        return evidence
    finally:
        receiver_signal("CONT")
        writer.close()


if __name__ == "__main__":
    result = run()
    save("first-sync", result)
    print(result, flush=True)
