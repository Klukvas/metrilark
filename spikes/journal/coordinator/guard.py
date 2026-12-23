"""Prototype guard process: measured policy, not the future product command."""

from __future__ import annotations

import json
import time
import sys
from wire import Pg


def tick(guard: Pg) -> dict[str, object]:
    victims = guard.query(
        "SELECT pid,usename,backend_xid::text,extract(epoch FROM clock_timestamp()-xact_start)::text,wait_event FROM pg_stat_activity WHERE (usename='journal_maint' AND backend_xid IS NOT NULL OR usename='ingest_writer' AND wait_event='SyncRep') AND clock_timestamp()-xact_start > interval '20 seconds'"
    )["rows"]
    for victim in victims:
        guard.query(f"SELECT pg_terminate_backend({int(victim[0])})")
    return {"at": time.monotonic(), "victims": victims}


if __name__ == "__main__":
    with Pg("journal_guard") as connection:
        print(json.dumps({"ready_pid": connection.pid}), flush=True)
        degraded = False
        bad_since = None
        while True:
            record = tick(connection)
            if "--degrade" in sys.argv and not degraded:
                healthy = (
                    connection.scalar(
                        "SELECT count(*) FROM pg_stat_replication WHERE application_name='journal_standby' AND state='streaming' AND sync_state='sync'"
                    )
                    == "1"
                )
                bad_since = (
                    None
                    if healthy
                    else (bad_since if bad_since is not None else time.monotonic())
                )
                stuck = (
                    connection.scalar(
                        "SELECT count(*) FROM pg_stat_activity WHERE usename='ingest_writer' AND wait_event='SyncRep' AND clock_timestamp()-xact_start>interval '10 seconds'"
                    )
                    != "0"
                )
                if stuck or (
                    bad_since is not None and time.monotonic() - bad_since > 10
                ):
                    changed = connection.query(
                        "ALTER SYSTEM SET synchronous_standby_names=''"
                    )
                    reload = connection.query("SELECT pg_reload_conf()")
                    assert not changed["errors"] and not reload["errors"]
                    degraded = True
                    record = {
                        **record,
                        "transition": "degraded",
                        "reason": "SyncRep>10s" if stuck else "standby_missing>10s",
                    }
            print(json.dumps(record), flush=True)
            time.sleep(1)
