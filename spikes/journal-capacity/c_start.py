"""Start only the three already-created saved services, with recorded CI/ownership gates."""
from __future__ import annotations

import json
import time

from c_runtime import NamedPg, gate, save
from diagnose_c import COMPOSE, validate_saved_runtime
from runtime import command, execute, wait_sync


def main() -> None:
    ci = gate("before-C-compose-start")
    ids = command(COMPOSE + ["ps", "-aq"]).split()
    existing = json.loads(command(["docker", "inspect", *ids]))
    validate_saved_runtime(existing)
    save("environment-before", {"containers": existing, "ci": ci,
                                "docker": command(["docker", "info", "--format", "{{.NCPU}} {{.MemTotal}}"]),
                                "disk": command(["df", "-h", "/"])})
    print("WIP | role=DEVELOPER | phase=verify | action=compose start (saved volumes, no recreate)", flush=True)
    output = command(COMPOSE + ["start"], timeout=60)
    deadline = time.monotonic() + 30
    while True:
        try:
            with NamedPg() as admin:
                before = admin.bound("SELECT rolconfig::text FROM pg_roles WHERE rolname='ingest_writer'", [])
                execute(admin, "ALTER ROLE ingest_writer SET jit=off")
                after = admin.bound("SELECT rolconfig::text FROM pg_roles WHERE rolname='ingest_writer'", [])
            break
        except (EOFError, OSError):
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.2)
    with NamedPg("ingest_writer") as writer:
        settings = writer.bound("SELECT name,setting FROM pg_settings WHERE name IN ('TimeZone','jit','plan_cache_mode','statement_timeout','transaction_timeout','lock_timeout','synchronous_commit') ORDER BY name", [])
    save("start", {"command": COMPOSE + ["start"], "stdout": output, "role_before": before,
                   "role_after": after, "writer_settings": settings, "sync": wait_sync()})
    print(json.dumps({"status": "STARTED", "writer_settings": settings}), flush=True)


if __name__ == "__main__":
    main()
