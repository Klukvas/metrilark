"""Fresh maintenance process: recover immutable deadlines and finish only the interrupted leaf."""
from __future__ import annotations

import json
from pathlib import Path
import sys

from c_runtime import MINUTE, SCHEMA, NamedPg, now
from runtime import execute


def main() -> None:
    state = json.loads(Path(sys.argv[1]).read_text())
    assert state["leaf"] == "physical_event_due"
    assert state["round_deadline_us"] == state["round_start_us"] + 25 * MINUTE
    assert now() < min(state["leaf_deadline_us"], state["round_deadline_us"])
    with NamedPg("journal_maint", application="c210-fresh-finalize-process") as maint:
        execute(maint, "SELECT pg_advisory_lock(210,210)")
        print(json.dumps({"phase": "lock_acquired", "pid": maint.pid,
                          "state_read_from_disk": state, "observed_us": now()}), flush=True)
        assert sys.stdin.readline().strip() == "FINALIZE"
        assert now() < min(state["leaf_deadline_us"], state["round_deadline_us"])
        result = execute(maint, f"ALTER TABLE {SCHEMA}.physical_event DETACH PARTITION {SCHEMA}.physical_event_due FINALIZE")
        print(json.dumps({"phase": "finalized", "pid": maint.pid, "observed_us": now(),
                          "result": result, "original_deadlines": state}), flush=True)
        execute(maint, "SELECT pg_advisory_unlock(210,210)")


if __name__ == "__main__":
    main()
