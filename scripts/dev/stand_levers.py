"""Harness levers of the live stack: states a journey needs that the stand
reaches only after hours or days, or only through an operator (4-14 D-5: no
`test-hooks` on the stand). `live_stack.py` exposes each as a subcommand.

- `unpaid` (4-05 B3): a fresh trial that ended N days ago, never paid.
- `registry-run` (4-13 B1): the worker's registry pass now, through the
  stand's own `metrilark registry run` with the worker's two logins.
- `registry-hold` / `registry-release` (4-13 B2): an open `registry_hold`
  of kind `property_key` on one key of one project, as a restore leaves it,
  and its removal; 4-13 S9 adds the kinds `project` and `organization` for
  the hold screens of a whole project or organization.
- `export-expire` (4-13 B4): a ready export whose week has passed, as the
  clock would leave it; `downloadExport` answers it 410 `export_expired`.
- `export-pause` / `export-resume` (4-13 B3): a superuser session that holds
  both slots of the export runner, so new jobs stay `queued` and a third
  `createExport` of the organization answers 429; and its end.

The SQL levers write as the PostgreSQL superuser inside the control-plane
container; psql binds every value with `-v` and `:'name'`, nothing is pasted
into the statement.
"""
from __future__ import annotations

import os
import re
import subprocess
import time
from pathlib import Path
from types import ModuleType
from typing import Mapping

DATABASE = "metrilark"
TYPEID_ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz"
TRIAL_DAYS = 30
UNPAID_DAYS = range(0, 90)
CONTAINER_NAME = re.compile(r"[A-Za-z0-9_.-]+")
# A key the SDK could have sent: no control characters, within the SDK's length.
PROPERTY_KEY = re.compile(r"[^\x00-\x1f\x7f]{1,128}")
REGISTRY_RUN_TIMEOUT_SECONDS = 180
REGISTRY_RUN_DONE = "registry run completed:"


# --- unpaid (4-05 B3) ----------------------------------------------------------

# A fresh trial without a subscription moves `shift` into the past as one
# piece: its trial, its plan versions and the moment it lost the right to
# ingest, which the subscription timer would materialize the same way.
UNPAID_SQL = """\\set ON_ERROR_STOP on
BEGIN;
UPDATE public.plan_version v
   SET effective_from=v.effective_from-:'shift'::interval,
       limits_effective_at=v.limits_effective_at-:'shift'::interval
  FROM public.organization o
 WHERE v.organization_id=o.id AND o.id=:'org' AND o.trial_started_at IS NOT NULL AND o.unpaid_since IS NULL
   AND NOT EXISTS (SELECT 1 FROM public.subscription s WHERE s.organization_id=o.id);
UPDATE public.organization o
   SET created_at=o.created_at-:'shift'::interval,
       trial_started_at=o.trial_started_at-:'shift'::interval,
       unpaid_since=o.trial_started_at-:'shift'::interval+interval '30 days'
 WHERE o.id=:'org' AND o.trial_started_at IS NOT NULL AND o.unpaid_since IS NULL
   AND NOT EXISTS (SELECT 1 FROM public.subscription s WHERE s.organization_id=o.id)
RETURNING 'unpaid_since|' || o.unpaid_since;
COMMIT;
"""


def typeid_uuid(typeid: str, prefix: str, flag: str) -> str:
    """`<prefix>_<26 letters>` (the API's id) as the UUID the database stores."""
    found, _, encoded = typeid.partition("_")
    if found != prefix or len(encoded) != 26 or any(letter not in TYPEID_ALPHABET for letter in encoded) \
            or encoded[0] > "7":
        raise RuntimeError(f"{flag} must be an id {prefix}_<26 letters>")
    value = 0
    for letter in encoded:
        value = value * 32 + TYPEID_ALPHABET.index(letter)
    raw = f"{value:032x}"
    return f"{raw[:8]}-{raw[8:12]}-{raw[12:16]}-{raw[16:20]}-{raw[20:]}"


def organization_uuid(typeid: str) -> str:
    return typeid_uuid(typeid, "org", "--organization")


def psql_command(state: Mapping[str, str], **variables: str) -> list[str]:
    container = state.get("METRILARK_LIVE_PG_CONTAINER")
    if not container or not CONTAINER_NAME.fullmatch(container):
        raise RuntimeError("no control-plane PostgreSQL container recorded in this stack")
    bound = [argument for name, value in variables.items() for argument in ("-v", f"{name}={value}")]
    return ["docker", "exec", "-i", container, "psql", "-X", "-q", "-At", "-U", "postgres", "-d", DATABASE, *bound]


def psql(state: Mapping[str, str], sql: str, **variables: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(psql_command(state, **variables), input=sql, capture_output=True, text=True, timeout=60)


def marked_lines(result: subprocess.CompletedProcess[str], mark: str) -> list[str]:
    return [line for line in result.stdout.splitlines() if line.startswith(mark)]


def unpaid(state: Mapping[str, str], organization: str, days: int) -> None:
    if days not in UNPAID_DAYS:
        raise RuntimeError(f"--days must be within {UNPAID_DAYS.start}..{UNPAID_DAYS.stop - 1}")
    result = psql(state, UNPAID_SQL, org=organization_uuid(organization), shift=f"{TRIAL_DAYS + days} days")
    marked = marked_lines(result, "unpaid_since|")
    if result.returncode or len(marked) != 1:
        raise RuntimeError(f"{organization} is not a fresh trial without a subscription: "
                           f"{result.stderr.strip() or 'no row changed'}")
    print(f"{organization}: trial ended, {marked[0].replace('|', ' ')}")


# --- registry pass now (4-13 B1) -----------------------------------------------

def registry_run(state: Mapping[str, str], stand: ModuleType, inherited: Mapping[str, str], log: Path) -> None:
    """`metrilark registry run` of the stand's build with the worker's logins
    only: the light stack has no worker, so it has no registry pass either.
    Its JSON log goes to `log` beside the stand's other process logs."""
    services_file = state.get("METRILARK_LIVE_SERVICES_FILE")
    if not services_file:
        raise RuntimeError("registry-run needs the staging-local stand: this stack runs no worker")
    services = stand.read_services(Path(services_file))
    binary = Path(services["STAND_BIN_DIR"]) / "metrilark"
    if not os.access(binary, os.X_OK):
        raise RuntimeError(f"no stand build of the CLI at {binary}; run staging-up.sh without --no-build")
    env = stand.process_env(stand.registry_run_settings(services), inherited)
    result = subprocess.run([str(binary), "registry", "run"], env=env, capture_output=True, text=True,
                            timeout=REGISTRY_RUN_TIMEOUT_SECONDS)
    log.parent.mkdir(mode=0o700, exist_ok=True)
    with open(log, "a", opener=lambda name, flags: os.open(name, flags, 0o600)) as sink:
        sink.write(result.stdout + result.stderr)
    done = [line for line in result.stdout.splitlines() if line.startswith(REGISTRY_RUN_DONE)]
    if result.returncode or len(done) != 1:
        # The CLI writes only a static code on stderr (crates/cli/tests/registry_boundary.rs).
        raise RuntimeError(f"metrilark registry run failed: {result.stderr.strip() or 'no summary'}")
    print(done[0])


# --- property key hold (4-13 B2) -----------------------------------------------

# One open hold per key: a second `registry-hold` of the same key changes nothing.
# registry_seq comes from the registry's own sequence, as a restore's hold would.
HOLD_SQL = """\\set ON_ERROR_STOP on
BEGIN;
INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id,key_name)
SELECT nextval('public.deletion_registry_seq'),'property_key',p.organization_id,p.id,:'key'
  FROM public.project p
 WHERE p.id=:'project'
   AND NOT EXISTS (SELECT 1 FROM public.registry_hold h
                    WHERE h.kind='property_key' AND h.project_id=p.id AND h.key_name=:'key'
                      AND h.confirmed_at IS NULL AND h.voided_at IS NULL)
RETURNING 'held_at|' || held_at;
COMMIT;
"""

RELEASE_SQL = """\\set ON_ERROR_STOP on
BEGIN;
DELETE FROM public.registry_hold h
 WHERE h.kind='property_key' AND h.project_id=:'project' AND h.key_name=:'key'
   AND h.confirmed_at IS NULL AND h.voided_at IS NULL
RETURNING 'released|' || h.registry_seq;
COMMIT;
"""


def property_key(key: str) -> str:
    if not PROPERTY_KEY.fullmatch(key):
        raise RuntimeError("--key must be 1..128 characters without control characters")
    return key


def registry_hold(state: Mapping[str, str], project: str, key: str) -> None:
    result = psql(state, HOLD_SQL, project=typeid_uuid(project, "prj", "--project"), key=property_key(key))
    marked = marked_lines(result, "held_at|")
    if result.returncode or len(marked) != 1:
        raise RuntimeError(f"{project}: no new hold: the project is missing or the key is already held "
                           f"({result.stderr.strip() or 'no row inserted'})")
    print(f"{project}: property key held, {marked[0].replace('|', ' ')}")


def registry_release(state: Mapping[str, str], project: str, key: str) -> None:
    result = psql(state, RELEASE_SQL, project=typeid_uuid(project, "prj", "--project"), key=property_key(key))
    released = marked_lines(result, "released|")
    if result.returncode or not released:
        raise RuntimeError(f"{project}: no open hold of that key to release "
                           f"({result.stderr.strip() or 'no row removed'})")
    print(f"{project}: property key hold released ({len(released)})")


# --- project and organization hold (4-13 S9) ------------------------------------

# The same shape as a key's hold: one open hold per entity, registry_seq from the
# registry's sequence, and the release removes only open holds of that entity.
ENTITY_HOLD_SQL = {
    "project": """\\set ON_ERROR_STOP on
BEGIN;
INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id)
SELECT nextval('public.deletion_registry_seq'),'project',p.organization_id,p.id
  FROM public.project p
 WHERE p.id=:'entity'
   AND NOT EXISTS (SELECT 1 FROM public.registry_hold h
                    WHERE h.kind='project' AND h.project_id=p.id
                      AND h.confirmed_at IS NULL AND h.voided_at IS NULL)
RETURNING 'held_at|' || held_at;
COMMIT;
""",
    "organization": """\\set ON_ERROR_STOP on
BEGIN;
INSERT INTO public.registry_hold (registry_seq,kind,organization_id)
SELECT nextval('public.deletion_registry_seq'),'organization',o.id
  FROM public.organization o
 WHERE o.id=:'entity'
   AND NOT EXISTS (SELECT 1 FROM public.registry_hold h
                    WHERE h.kind='organization' AND h.organization_id=o.id
                      AND h.confirmed_at IS NULL AND h.voided_at IS NULL)
RETURNING 'held_at|' || held_at;
COMMIT;
""",
}

ENTITY_RELEASE_SQL = {
    "project": """\\set ON_ERROR_STOP on
BEGIN;
DELETE FROM public.registry_hold h
 WHERE h.kind='project' AND h.project_id=:'entity'
   AND h.confirmed_at IS NULL AND h.voided_at IS NULL
RETURNING 'released|' || h.registry_seq;
COMMIT;
""",
    "organization": """\\set ON_ERROR_STOP on
BEGIN;
DELETE FROM public.registry_hold h
 WHERE h.kind='organization' AND h.organization_id=:'entity'
   AND h.confirmed_at IS NULL AND h.voided_at IS NULL
RETURNING 'released|' || h.registry_seq;
COMMIT;
""",
}

ENTITY_PREFIXES = {"project": ("prj", "--project"), "organization": ("org", "--organization")}


def entity_uuid(kind: str, entity: str) -> str:
    if kind not in ENTITY_PREFIXES:
        raise RuntimeError(f"no hold of kind {kind!r}: project or organization")
    prefix, flag = ENTITY_PREFIXES[kind]
    return typeid_uuid(entity, prefix, flag)


def entity_hold(state: Mapping[str, str], kind: str, entity: str) -> None:
    uuid = entity_uuid(kind, entity)
    result = psql(state, ENTITY_HOLD_SQL[kind], entity=uuid)
    marked = marked_lines(result, "held_at|")
    if result.returncode or len(marked) != 1:
        raise RuntimeError(f"{entity}: no new hold: the {kind} is missing or already held "
                           f"({result.stderr.strip() or 'no row inserted'})")
    print(f"{entity}: {kind} held, {marked[0].replace('|', ' ')}")


def entity_release(state: Mapping[str, str], kind: str, entity: str) -> None:
    uuid = entity_uuid(kind, entity)
    result = psql(state, ENTITY_RELEASE_SQL[kind], entity=uuid)
    released = marked_lines(result, "released|")
    if result.returncode or not released:
        raise RuntimeError(f"{entity}: no open hold of the {kind} to release "
                           f"({result.stderr.strip() or 'no row removed'})")
    print(f"{entity}: {kind} hold released ({len(released)})")


# --- export expiry (4-13 B4) ---------------------------------------------------

# Only a ready export inside its week moves: its `expires_at` goes one second
# into the past, the state stays `ready`, as on the morning after the week.
# The nightly janitor later marks it `expired` and removes the object; the API
# answers 410 either way.
EXPORT_EXPIRE_SQL = """\\set ON_ERROR_STOP on
BEGIN;
UPDATE public.export e SET expires_at=now()-interval '1 second'
 WHERE e.id=:'export' AND e.state='ready' AND e.expires_at>now()
RETURNING 'expires_at|' || e.expires_at;
COMMIT;
"""


def export_expire(state: Mapping[str, str], export: str) -> None:
    result = psql(state, EXPORT_EXPIRE_SQL, export=typeid_uuid(export, "exp", "--export"))
    marked = marked_lines(result, "expires_at|")
    if result.returncode or len(marked) != 1:
        raise RuntimeError(f"{export} is not a ready export inside its week: "
                           f"{result.stderr.strip() or 'no row changed'}")
    print(f"{export}: export expired, {marked[0].replace('|', ' ')}")


# --- export runner pause (4-13 B3) ----------------------------------------------

# The runner's two slots are session advisory locks (SLOT_LOCKS in
# crates/storage/src/export/job.rs). A session holding both leaves every job
# `queued`; the orphan sweep, which needs every slot free, waits too. Queued
# jobs count toward the organization's two at a time, so a third createExport
# answers 429 while the pause lasts.
EXPORT_SLOT_LOCKS = (-0x2350_0000_0000_0005, -0x2350_0000_0000_0006)
EXPORT_PAUSE_APPLICATION = "metrilark-export-pause"
# A job running now keeps its slot until it ends: the pause waits that long.
EXPORT_PAUSE_LOCK_TIMEOUT = "60s"
EXPORT_PAUSE_WAIT_SECONDS = 70.0
EXPORT_PAUSE_POLL_SECONDS = 0.5
# A pause nobody resumes ends by itself; `down` ends it with the container.
EXPORT_PAUSE_HOLD_SECONDS = 3600
EXPORT_PAUSE_SQL = """\\set ON_ERROR_STOP on
SET application_name = :'application';
SET lock_timeout = :'lock_timeout';
SELECT pg_advisory_lock(:'first_slot'::bigint), pg_advisory_lock(:'second_slot'::bigint);
SELECT pg_sleep(:'hold'::double precision);
"""
# Each session of the pause with the number of advisory locks it holds.
EXPORT_PAUSE_SESSIONS_SQL = """\\set ON_ERROR_STOP on
SELECT 'pause|' || a.pid || '|' || count(l.pid) FILTER (WHERE l.locktype='advisory' AND l.granted)
  FROM pg_stat_activity a LEFT JOIN pg_locks l ON l.pid=a.pid
 WHERE a.application_name=:'application' AND a.datname=current_database()
 GROUP BY a.pid;
"""
EXPORT_RESUME_SQL = """\\set ON_ERROR_STOP on
SELECT 'resumed|' || count(*) FILTER (WHERE pg_terminate_backend(a.pid))
  FROM pg_stat_activity a
 WHERE a.application_name=:'application' AND a.datname=current_database();
"""


def export_pause_sessions(state: Mapping[str, str]) -> dict[str, int]:
    result = psql(state, EXPORT_PAUSE_SESSIONS_SQL, application=EXPORT_PAUSE_APPLICATION)
    if result.returncode:
        raise RuntimeError(f"cannot read the export pause: {result.stderr.strip()}")
    rows = (line.split("|") for line in marked_lines(result, "pause|"))
    return {pid: int(held) for _, pid, held in rows}


def end_export_pause(state: Mapping[str, str]) -> int:
    result = psql(state, EXPORT_RESUME_SQL, application=EXPORT_PAUSE_APPLICATION)
    marked = marked_lines(result, "resumed|")
    if result.returncode or len(marked) != 1:
        raise RuntimeError(f"cannot end the export pause: {result.stderr.strip() or 'no answer'}")
    return int(marked[0].split("|")[1])


def export_pause(state: Mapping[str, str], log: Path, wait_seconds: float = EXPORT_PAUSE_WAIT_SECONDS) -> None:
    """Starts the holding session detached (it outlives this command) and
    returns once it holds both slots; its psql output goes to `log`."""
    if sessions := export_pause_sessions(state):
        print(f"export runner already paused by backend {', '.join(sessions)}")
        return
    command = psql_command(state, application=EXPORT_PAUSE_APPLICATION, lock_timeout=EXPORT_PAUSE_LOCK_TIMEOUT,
                           first_slot=str(EXPORT_SLOT_LOCKS[0]), second_slot=str(EXPORT_SLOT_LOCKS[1]),
                           hold=str(EXPORT_PAUSE_HOLD_SECONDS))
    log.parent.mkdir(mode=0o700, exist_ok=True)
    with open(log, "a", opener=lambda name, flags: os.open(name, flags, 0o600)) as sink:
        session = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=sink, stderr=sink, text=True,
                                   start_new_session=True)
    with session.stdin as script:
        script.write(EXPORT_PAUSE_SQL)
    deadline = time.monotonic() + wait_seconds
    while True:
        held = [pid for pid, locks in export_pause_sessions(state).items() if locks == len(EXPORT_SLOT_LOCKS)]
        if held:
            print(f"export runner paused: backend {held[0]} holds both slots until export-resume")
            return
        if session.poll() is not None or time.monotonic() >= deadline:
            # Never leave one slot taken: end whatever the session got.
            end_export_pause(state)
            session.kill()
            raise RuntimeError(f"the export pause did not take both slots; see {log}")
        time.sleep(EXPORT_PAUSE_POLL_SECONDS)


def export_resume(state: Mapping[str, str]) -> None:
    ended = end_export_pause(state)
    print("export runner resumed" if ended else "export runner was not paused")
