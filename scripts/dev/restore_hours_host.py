#!/usr/bin/env python3
"""Exercise the private registered host after step 9 and worker replay.

Run with python3 -I scripts/dev/restore_hours_host.py. Add --ledger for live analytics and a local versioned object fixture. Combine --ledger with --lost to interrupt the audit after publication, or
with --changed-org to add an organization during the worker query. The only writable
paths are tmpfs mounts inside a network-isolated, disposable Linux runner.
Use --selected by itself to test the original pair of registered roots and
a database replacement on Linux, including a supervised archive with
separate writer and publisher identities and a post-replay comparison with ClickHouse.
The restarted reader runs under a separate UID with neither node directory
accessible. A local adapter relays fixed SSH commands through a
private socket. Add --openssh to --selected or --ordered to run the step 9
preflight, four replay phases, archive pin, hourly collection and independent
recheck over loopback OpenSSH using the image described in restore_openssh.py.
With --ordered and --openssh the verifier also loses and regains its
server without replacing the installed profile or the client.
The hourly check uses the installed host and real services.
The selected mode also checks the frozen cut before opening ingestion,
then runs a separate checkpoint resume with one real processing cycle.
Use --ordered instead for the installed steps 12 through 16. The parent
also controls the isolated analytics fixture, removes builder write grants
before verification and checks missing, damaged and corrected data. Both
paths restart the disposable journal without replacing the data directory.
"""
from __future__ import annotations

from datetime import datetime, timedelta, timezone
import argparse
from contextlib import contextmanager, nullcontext
import json
import os
from pathlib import Path
import runpy
import secrets
import subprocess
import uuid
import time

HERE = Path(__file__).resolve().parent
services = runpy.run_path(str(HERE / "restore_services_live.py"))
step = runpy.run_path(str(HERE / "restore_step9_live.py"))


def runner_args() -> list[str]:
    args = services["runner_args"]()
    # The isolated operator fixture also needs the 2 GiB emergency reserve.
    args = [v.replace("/tmp:rw,exec,nosuid,nodev,size=280m", "/tmp:rw,exec,nosuid,nodev,size=3g")
            for v in args]
    mounts = []
    for path in ["/etc/metrilark", "/srv/journal", "/var/lib/metrilark-host", "/run/metrilark-archive"]:
        mounts.extend(["--tmpfs", f"{path}:rw,noexec,nosuid,nodev,size=2m,mode=0755"])
    mounts.extend(["--tmpfs", "/opt/metrilark-archive:rw,exec,nosuid,nodev,size=640m,mode=0755",
                   "--tmpfs", "/usr/local/bin:rw,exec,nosuid,nodev,size=256m,mode=0755",
                   "--tmpfs", "/held:rw,noexec,nosuid,nodev,size=3g,mode=0700,uid=2101,gid=2101"])
    return [*mounts, *args]


# Invoked only by docker exec in the read-only runner above. No host paths,
# interpolation of fixture credentials, or privileged Docker options.
OPERATOR = r"""
set -eu
install -m 755 /work/target/debug/metrilark /usr/local/bin/metrilark
if test "${METRILARK_TEST_STEP9_CASE}" = selected; then
    install -m 755 /work/target/debug/metrilark-host /usr/local/bin/metrilark-host
    # The later recovery service shares a UID with the archive writer.
    # Keep its unrelated credentials out of reach throughout the archive job.
    chmod 0700 /run/secrets
    # Two distinct root-owned inodes, each running only its fixed test entrypoint.
    install -m 0555 "$1" /opt/metrilark-archive/writer
    install -m 0555 "$1" /opt/metrilark-archive/publisher
fi
mkdir -m 700 /var/lib/metrilark-host/slot_a
mkdir -m 755 /srv/journal/slot_a /etc/metrilark/slot_a
# journal-init's lock, owned by the slot account: root never creates it.
install -o 2101 -g 2101 -m 0600 /dev/null /srv/journal/slot_a/host.lock
printf 'journal-a\n' >/etc/metrilark/compose-profiles
# metrilark-host runs recovery steps only where root's own file says test.
printf 'test\n' >/etc/metrilark/node-environment
chown 0:0 /etc/metrilark/node-environment
chmod 0644 /etc/metrilark/node-environment
printf 'root=/held\nproducer_uid=65532\n' >/etc/metrilark/slot_a/seed-sink.conf
chmod 0600 /etc/metrilark/slot_a/seed-sink.conf
chown 2101:2101 /etc/metrilark/slot_a/seed-sink.conf
"$1" --exact "$2" --ignored --nocapture --test-threads=1 &
test_pid=$!
wait_for() {
    until test -f "$1"; do
        if ! kill -0 "$test_pid" 2>/dev/null; then wait "$test_pid"; exit 1; fi
        sleep 0.05
    done
}
until compgen -G "/tmp/step9-*/host-install.ready" >/dev/null; do
    if ! kill -0 "$test_pid" 2>/dev/null; then wait "$test_pid"; exit 1; fi
    sleep 0.05
done
cd /tmp/step9-*
if test "${METRILARK_TEST_STEP9_CASE}" = selected; then
    test -z "$(ls -A /run/metrilark-archive)"
    chmod 0755 /run/secrets
fi
install -m 0600 recovery.json /etc/metrilark/recovery.json
record=/srv/journal/slot_a/host.record
install -m 0600 host.record "$record"
cp -R staged/. /held/
chmod 0700 /held /held/* /held/*/*
chmod 0600 /held/*/*/*
chown -R 2101:2101 /held
touch host-install.done
if test "${METRILARK_TEST_LOST_RECEIPT:-}" = yes; then
    wait_for host-lost.ready
    if test "${METRILARK_TEST_CHANGED_ORG:-}" = yes; then test -f organization-changed; fi
    body=$(echo /held/*/*/seed_verification.body)
    receipt=$(echo /held/*/*/seed_verification.receipt)
    test -s "$body" && test -s "$receipt" || exit 1
    inventory=$(echo /held/*/*/hours_inventory.body)
    reserve=$(echo /held/*/*/hours_inventory.reserve)
    test -s "$inventory" && test -s "$reserve" || exit 1
    sha256sum "$body" "$receipt" "$inventory" "$reserve" > pair.sha256
    stat -c '%i %y' "$body" "$receipt" "$inventory" "$reserve" > pair.stat
    touch host-lost.done
    wait_for host-orphan.ready
    sha256sum -c pair.sha256 >/dev/null
    stat -c '%i %y' "$body" "$receipt" "$inventory" "$reserve" | cmp pair.stat -
    touch host-orphan.done
    wait "$test_pid"
    exit 0
fi
wait_for host-read.ready
mv /run/secrets/control-pg-ledger-writer /run/secrets/disabled
body=$(echo /held/*/*/seed_verification.body)
test -s "$body"
if test "${METRILARK_TEST_STEP9_CASE}" = selected; then
    held=(/held/*/*/seed_verification.{body,receipt} /held/*/*/hours_inventory.{body,reserve})
    test "${#held[@]}" -eq 4
    sha256sum "${held[@]}" > pair.sha256
    stat -c '%i %y' "${held[@]}" > pair.stat
    touch host-read.done
    for stage in drift compare; do
        wait_for "host-$stage.ready"
        install -m 0644 compare.json /etc/metrilark/recovery-compare.json
        touch "host-$stage.done"
    done
    stages=(candidate volume cursor activation mirror history append restart publication)
    if test "$METRILARK_TEST_RESTORE_PATH" = ordered; then stages+=(verify damage dimensions repair ledger-drift ledger-repair stalled-resume stalled-pause); fi
    for stage in "${stages[@]}"; do
        if test "$stage" = publication && test "$METRILARK_TEST_RESTORE_PATH" = tamper; then
            # The ordinary reopen had no writer available. Only the dedicated
            # worker receives its original fixture login for a fresh observation.
            wait_for host-recheck.ready
            mv /run/secrets/disabled /run/secrets/control-pg-ledger-writer
            touch host-recheck.done
        fi
        if test "$stage" = repair; then
            # The ordered worker rebuilt metrilark. The earlier comparison
            # profile points at the original fixture and cannot attest it.
            mv /run/secrets/disabled /run/secrets/control-pg-ledger-writer
            sed 's/"database":"normal"/"database":"metrilark"/' compare.json > restored.json
            grep -q '"database":"metrilark"' restored.json
            install -m 0644 restored.json /etc/metrilark/recovery-compare.json
        fi
        changes=("$stage")
        case "$stage" in restart|verify|damage|dimensions|repair|ledger-drift|ledger-repair) ;; *) changes+=("undo-$stage") ;; esac
        for change in "${changes[@]}"; do
            wait_for "host-journal-$change.ready"
            printf '\njournal-fixture %s\n' "$change"
            read -r reply
            test "$reply" = done
            touch "host-journal-$change.done"
        done
    done
    wait_for host-checked.ready
    sha256sum -c pair.sha256 >/dev/null
    stat -c '%i %y' "${held[@]}" | cmp pair.stat -
    touch host-checked.done
    wait "$test_pid"
    exit 0
fi
touch host-read.done
inventory=$(echo /held/*/*/hours_inventory.body)
reserve=$(echo /held/*/*/hours_inventory.reserve)
test -s "$inventory" && test -s "$reserve" || exit 1
sha256sum "$inventory" "$reserve" > inventory.sha256
wait_for host-inventory.ready
mv "$inventory" /held/saved-inventory
mv "$reserve" /held/saved-reserve
touch host-inventory.done
wait_for host-digest.ready
cp -p /held/saved-inventory "$inventory"
cp -p /held/saved-reserve "$reserve"
printf x >>"$inventory"
touch host-digest.done
wait_for host-receipt.ready
mv /held/saved-inventory "$inventory"
printf x >>"$reserve"
touch host-receipt.done
wait_for host-inventory-back.ready
mv /held/saved-reserve "$reserve"
sha256sum -c inventory.sha256 >/dev/null
touch host-inventory-back.done
wait_for host-missing.ready
mv "$body" /held/original
touch host-missing.done
wait_for host-damaged.ready
cp -p /held/original "$body"
printf x >>"$body"
touch host-damaged.done
wait_for host-volume.ready
mv /held/original "$body"
sed -i '/^volume_incarnation=/s/004d$/004e/' "$record"
! cmp -s host.record "$record"
touch host-volume.done
wait_for host-restore.ready
install -m 0600 host.record "$record"
touch host-restore.done
if test -n "${METRILARK_TEST_ANALYTICS_PORT:-}"; then
    for stage in collision drift compare swap back; do
        wait_for "host-$stage.ready"
        install -m 0644 compare.json /etc/metrilark/recovery-compare.json
        touch "host-$stage.done"
    done
fi
wait "$test_pid"
"""


def service_secrets(docker: list[str], runner: str, control: str, sampler: str) -> None:
    for name, uid, password in [("control-pg-ledger-writer", 65532, control),
                                ("journal-budget-sampler", 22002, sampler)]:
        subprocess.run(
            [*docker, "exec", "-i", runner, "bash", "-euC", "-c",
             'umask 077; cat > "$1"; chmod 0400 "$1"; chown "$2:$2" "$1"',
             "prepare", "/run/secrets/" + name, str(uid)],
            input=password, text=True, timeout=10, check=True,
        )


def comparison_secret(docker: list[str], runner: str, password: str) -> None:
    keys = dict(access=secrets.token_hex(16), secret=secrets.token_hex(24),
                analytics=password)
    subprocess.run(
        [*docker, "exec", "-i", runner, "bash", "-euC", "-c",
         'umask 077; cat > "$1"; chmod 0400 "$1"; chown 22003:22003 "$1"',
         "prepare", "/run/secrets/recovery-compare"],
        input=json.dumps(keys), text=True, timeout=10, check=True,
    )


def hourly_counts(day: str, *, paired: bool) -> str:
    # Independent sampler input for both source classes of the retained hour.
    sql = """
INSERT INTO journal.quota_usage
SELECT '00000000-0000-0000-0000-000000000007',
       '00000000-0000-0000-0000-000000000008',1,kind,1,'2026-01-01T12:00:00Z'::timestamptz,n
FROM (VALUES (1,9),(2,5)) rows(kind,n);
"""
    if paired:
        sql += """
INSERT INTO journal.quota_usage
VALUES ('00000000-0000-0000-0000-000000000007',
        '00000000-0000-0000-0000-000000000012',1,1,1,'2026-01-01T12:00:00Z'::timestamptz,4);
"""
    return sql.replace("2026-01-01", day)


@contextmanager
def restartable_journal(docker: list[str], runner: str, database: str, password: str):
    """Keep the original tmpfs and WAL across a real postmaster restart."""
    args = [
        "--network", f"container:{runner}",
        "--tmpfs", "/var/lib/postgresql:rw,nosuid,nodev,size=640m",
        "-e", "POSTGRES_PASSWORD", "-e", f"POSTGRES_DB={database}",
        "--entrypoint", "bash", services["POSTGRES"], "-eu", "-c",
        "docker-entrypoint.sh postgres -p 5444 -c listen_addresses=127.0.0.1; exec sleep 200",
    ]
    with services["temporary"](docker, args, POSTGRES_PASSWORD=password) as node:
        for _ in range(60):
            ready = subprocess.run(
                [*docker, "exec", node, "pg_isready", "-h", "127.0.0.1", "-p", "5444",
                 "-U", "postgres", "-d", database],
                stdout=subprocess.DEVNULL, timeout=10,
            )
            if ready.returncode == 0:
                yield node
                return
            time.sleep(0.5)
        raise RuntimeError("disposable journal failed to start")


def journal_changes(day: str) -> dict[str, str]:
    return {
        "candidate": "UPDATE journal.journal_meta SET assignment_id=gen_random_uuid();",
        "undo-candidate": "UPDATE journal.journal_meta SET assignment_id='00000000-0000-0000-0000-00000000004f';",
        "volume": "UPDATE journal.journal_meta SET incarnation=gen_random_uuid();",
        "undo-volume": "UPDATE journal.journal_meta SET incarnation='00000000-0000-0000-0000-00000000004d';",
        "cursor": "UPDATE journal.journal_cursor SET seq=201;",
        "undo-cursor": "UPDATE journal.journal_cursor SET seq=202;",
        "activation": "UPDATE journal.journal_cursor SET activation_id=gen_random_uuid();",
        "undo-activation": "UPDATE journal.journal_cursor SET activation_id='00000000-0000-0000-0000-000000000052';",
        "mirror": "UPDATE journal.ledger_position SET seq=201;",
        "undo-mirror": "UPDATE journal.ledger_position SET seq=202;",
        "history": ("CREATE TABLE public.saved_mirrors AS TABLE journal.ledger_position_history; "
                    "DELETE FROM journal.ledger_position_history;"),
        "undo-history": ("INSERT INTO journal.ledger_position_history SELECT * FROM public.saved_mirrors; "
                         "DROP TABLE public.saved_mirrors;"),
        "append": step["events"](203, 203).replace("2026-01-01", day),
        "undo-append": "DELETE FROM journal.event WHERE txid='203'::xid8 AND seq=203;",
        "restart": "",
        "publication": ("UPDATE journal.budget_snapshot SET written_at=clock_timestamp()-interval '31 seconds' "
                        "WHERE scope='global' AND mode='degraded';"),
        "undo-publication": ("UPDATE journal.budget_snapshot SET written_at=clock_timestamp() "
                             "WHERE scope='global' AND mode='degraded';"),
    }


def exercise_selected(docker: list[str], runner: str, binary: str, node: str,
                      database: str, day: str, env: dict[str, str], verify=None, *, openssh: bool = False) -> str:
    # Only the supervisor injects faults into the local servers. The child can
    # signal the next barrier, never supply SQL, a container or a command.
    flags = [opt for key in env for opt in ("-e", key)]
    args = [*docker, "exec", "-i", *flags, runner, "timeout", "220" if openssh else "155", "bash", "-c",
            OPERATOR, "operator", binary, step["TEST"]]
    output = []
    changes = list(journal_changes(day).items())
    if verify is not None:
        changes.extend((case, None) for case in ("verify", "damage", "dimensions", "repair", "ledger-drift", "ledger-repair"))
        # A skipped update is not a successful retry. The fixture never
        # changes grants on a service role or touches a real journal.
        for phase in ("stalled-resume", "stalled-pause"):
            condition = "IS NULL" if phase == "stalled-resume" else "IS NOT NULL"
            changes.extend([
                (phase, f"""
                    CREATE FUNCTION public.skip_fixture_pause() RETURNS trigger
                    LANGUAGE plpgsql AS $$ BEGIN RETURN NULL; END $$;
                    CREATE TRIGGER skip_fixture_pause BEFORE UPDATE OF maint_paused_at
                    ON journal.journal_meta FOR EACH ROW WHEN (NEW.maint_paused_at {condition})
                    EXECUTE FUNCTION public.skip_fixture_pause();
                """),
                ("undo-" + phase, """
                    DROP TRIGGER skip_fixture_pause ON journal.journal_meta;
                    DROP FUNCTION public.skip_fixture_pause();
                """),
            ])
    with subprocess.Popen(args, env=dict(os.environ, **env), text=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        assert child.stdout is not None and child.stdin is not None
        try:
            for line in child.stdout:
                output.append(line)
                # scripts/ci/restore_live.py reads the child markers from here.
                print(line, end="", flush=True)
                if not line.startswith("journal-fixture "):
                    continue
                if not changes or line.strip() != "journal-fixture " + changes[0][0]:
                    raise RuntimeError("unexpected journal barrier")
                case, sql = changes.pop(0)
                if sql is None:
                    verify(case)
                    sql = runpy.run_path(str(HERE / "restore_verify_fixture.py"))["journal_fixture"](step["events"], day, case)
                if case == "restart":
                    subprocess.run(
                        [*docker, "exec", "-u", "postgres", node, "pg_ctl", "restart",
                         "-w", "-t", "12", "-m", "fast", "-l", "/tmp/restart.log"],
                        timeout=15, check=True, stdout=subprocess.DEVNULL,
                    )
                elif sql:
                    subprocess.run(
                        [*docker, "exec", "-i", node, "psql", "-XqAtw", "-v", "ON_ERROR_STOP=1",
                         "-p", "5444", "-U", "postgres", "-d", database],
                        input=sql, text=True, timeout=10, check=True, stdout=subprocess.DEVNULL,
                    )
                child.stdin.write("done\n")
                child.stdin.flush()
            if child.wait(timeout=10) != 0 or changes:
                raise RuntimeError("isolated journal checks did not finish")
        finally:
            if child.poll() is None:
                child.kill()
    return "".join(output)


def selected(docker: list[str], runner: str, binary: str, *, ordered: bool = False,
             openssh: bool = False) -> None:
    """Same selection, node-loss and replacement test as the native runner."""
    if openssh:
        runpy.run_path(str(HERE / "restore_openssh.py"))["prepare"](docker, runner)
    control, journal, failover, observer = (secrets.token_hex(24) for _ in range(4))
    database = "step9_" + uuid.uuid4().hex
    day = (datetime.now(timezone.utc).date() - timedelta(days=4)).isoformat()
    reader = secrets.token_hex(24)
    # Both original rows must pass the production mapper on replay.
    noon = datetime.fromisoformat(day + "T12:00:00+00:00")
    payload = json.dumps({
        "name": "pageview", "occurred_at": int(noon.timestamp()) * 1000,
        "project_tz": "UTC", "day_start": day + "T00:00:00Z", "config_version": 4,
        "redacted_rules": {}, "redacted_keys": {}, "removed_keys": [],
        "device_type": "desktop", "properties": {"plan": "pro"},
    }).encode()
    observer_sql = f"""
ALTER ROLE worker_reader PASSWORD '{reader}';
UPDATE journal.event SET payload=decode('{payload.hex()}','hex'), record_bytes={len(payload) + 120}
 WHERE seq IN (201,202);
CREATE ROLE archive_observer LOGIN PASSWORD '{observer}';
GRANT CONNECT ON DATABASE "{database}" TO archive_observer;
GRANT USAGE ON SCHEMA journal TO archive_observer;
GRANT SELECT ON journal.journal_meta, journal.journal_cursor, journal.ledger_position
    TO archive_observer;
GRANT SELECT (txid, seq) ON journal.event TO archive_observer;
"""
    postgres = services["postgres"]
    fixture = runpy.run_path(str(HERE / "restore_ledger_live.py"))
    with (postgres(docker, runner, 5432, "metrilark", control),
          restartable_journal(docker, runner, database, journal) as node,
          fixture["analytics"](docker, day, runner, restore=True, rebuild=ordered) as analytics):
        if ordered:
            maint = secrets.token_hex(24)
            observer_sql += f"ALTER ROLE journal_maint PASSWORD '{maint}';"
            subprocess.run(
                [*docker, "exec", "-i", runner, "bash", "-euC", "-c",
                 'umask 077; cat > "$1"; chmod 0400 "$1"; chown 22006:22006 "$1"',
                 "prepare", "/run/secrets/verify-maint"],
                input=maint, text=True, timeout=10, check=True,
            )
        subprocess.run(
            [*docker, "exec", "-i", node, "psql", "-XqAtw", "-v", "ON_ERROR_STOP=1",
             "-p", "5444", "-U", "postgres", "-d", database],
            input=step["selected_setup"](failover, day) + hourly_counts(day, paired=True) + observer_sql, text=True, timeout=60,
            stdout=subprocess.DEVNULL, check=True,
        )
        env = {
            "METRILARK_TEST_RESTORE_PATH": "ordered" if ordered else "tamper",
            "METRILARK_TEST_STEP9_CASE": "selected", "METRILARK_TEST_STEP9_DAY": day,
            "METRILARK_TEST_STEP9_DATABASE": database, "METRILARK_TEST_STEP9_PORT": "5444",
            "METRILARK_TEST_STEP9_PASSWORD": failover,
            "METRILARK_TEST_ISOLATED_ARCHIVE": "yes",
            "METRILARK__CONTROL_DB__HOST": "127.0.0.1", "METRILARK__CONTROL_DB__PORT": "5432",
            "METRILARK__CONTROL_DB__DATABASE": "metrilark", "METRILARK__CONTROL_DB__USER": "postgres",
            "METRILARK__CONTROL_DB__PASSWORD": control,
        }
        subprocess.run(
            [*docker, "exec", "-i", runner, "bash", "-euC", "-c",
             'umask 077; cat > "$1"; chmod 0400 "$1"; chown 22004:22004 "$1"',
             "prepare", "/run/metrilark-archive/journal-archive-observer"],
            input=observer, text=True, timeout=10, check=True,
        )
        subprocess.run(
            [*docker, "exec", "-i", runner, "bash", "-euC", "-c",
             'umask 077; cat > "$1"; chmod 0400 "$1"',
             "prepare", "/run/secrets/replay-reader"],
            input=reader, text=True, timeout=10, check=True,
        )
        service_secrets(docker, runner, control, failover)
        comparison_secret(docker, runner, analytics["METRILARK_TEST_ANALYTICS_KEY"])
        env["METRILARK_TEST_ANALYTICS_PORT"] = analytics["METRILARK_TEST_ANALYTICS_PORT"]
        output = exercise_selected(docker, runner, binary, node, database, day, env,
                                   analytics.get("verification"), openssh=openssh)
        if output.count("loopback OpenSSH Verify restart passed") != int(ordered and openssh):
            raise RuntimeError("unexpected verifier restart result count")
        if output.count("ordered restore verified and released") != int(ordered):
            raise RuntimeError("unexpected release result count")
        # Supervisor, preparer, operator and three independent retries.
        if output.count("test result: ok. 1 passed; 0 failed") != 6:
            raise RuntimeError("expected all six selection and recovery processes")
        if output.count("isolated archive checks passed") != 1:
            raise RuntimeError("expected separate supervised archive processes")
        if output.count("lost hourly reservation reply passed") != 1:
            raise RuntimeError("missing hourly reservation interruption")
        if output.count("lost hourly completion reply passed") != int(ordered):
            raise RuntimeError("unexpected hourly completion interruption count")
        if output.count("installed hourly collection passed") != 1:
            raise RuntimeError("installed hourly collection missing")
        if output.count("registered hours replay passed") != 1:
            raise RuntimeError("registered hourly replay missing")
        for phase in ("preflight", "Before", "Load", "Capture", "Apply", "Archive", "Hours", "Recheck"):
            if output.count(f"loopback OpenSSH {phase} passed") != int(openssh):
                raise RuntimeError(f"unexpected OpenSSH {phase} count")
        if output.count("installed capture retry passed") != 1:
            raise RuntimeError("installed capture retry missing")
        if output.count("installed apply retry passed") != 1:
            raise RuntimeError("installed apply retry missing")
        if output.count("installed archive load retry passed") != 1:
            raise RuntimeError("installed archive load retry missing")
        if output.count("installed before retry passed") != 1:
            raise RuntimeError("installed first checkpoint retry missing")
        if output.count("installed source preflight passed") != 1:
            raise RuntimeError("installed source preflight missing")
        if output.count("installed archive pin retry passed") != 1:
            raise RuntimeError("installed archive pin retry missing")
        if output.count("installed hourly recheck passed") != 1:
            raise RuntimeError("installed hourly recheck missing")
        if output.count("fresh operator checks passed") != 1:
            raise RuntimeError("fresh operator checks missing")
        if output.count("restore checkpoint resume passed") != 1:
            raise RuntimeError("missing checkpoint resume and retry")
        if output.count("restore steps 13 and 14 passed") != 1:
            raise RuntimeError("missing floor and gap command retries")
    if ordered:
        print("Linux isolated restore commands 12 through 16 OK, release rolled back, retried and confirmed")
    else:
        print("Linux isolated archive, replacement, hourly comparison, restarts, checkpoint resume, worker cycle and steps 13/14 OK")


def exercise(docker: list[str], runner: str, binary: str, *, ledger: bool = False, lost: bool = False,
             changed_org: bool = False) -> None:
    if changed_org and (not ledger or lost):
        raise ValueError("the organization race requires --ledger without --lost")
    control, journal, sampler = (secrets.token_hex(24) for _ in range(3))
    database = "step9_" + uuid.uuid4().hex
    postgres = services["postgres"]
    with (postgres(docker, runner, 5432, "metrilark", control),
          postgres(docker, runner, 5444, database, journal) as node):
        service_secrets(docker, runner, control, sampler)
        day = (datetime.now(timezone.utc).date() - timedelta(days=3)).isoformat()
        sql = step["journal_setup"](sampler) + step["hourly_setup"](sampler) + hourly_counts(day, paired=ledger)
        schema, fixture = sql.split("CREATE TABLE journal.event_test", 1)
        sql = schema + "CREATE TABLE journal.event_test" + fixture.replace("2026-01-01", day)
        subprocess.run(
            [*docker, "exec", "-i", node, "psql", "-XqAtw", "-v", "ON_ERROR_STOP=1",
             "-p", "5444", "-U", "postgres", "-d", database],
            input=sql, text=True, timeout=60, stdout=subprocess.DEVNULL, check=True,
        )
        env = {
            "METRILARK_TEST_HOURS_HOST": "isolated-linux", "METRILARK_TEST_STEP9_CASE": "hourly",
            "METRILARK_TEST_STEP9_PORT": "5444", "METRILARK_TEST_STEP9_DATABASE": database,
            "METRILARK_TEST_STEP9_PASSWORD": sampler, "METRILARK_TEST_STEP9_DAY": day,
            "METRILARK__CONTROL_DB__HOST": "127.0.0.1", "METRILARK__CONTROL_DB__PORT": "5432",
            "METRILARK__CONTROL_DB__DATABASE": "metrilark", "METRILARK__CONTROL_DB__USER": "postgres",
            "METRILARK__CONTROL_DB__PASSWORD": control,
        }
        if changed_org:
            env["METRILARK_TEST_CHANGED_ORG"] = "yes"
        if lost or changed_org:
            env["METRILARK_TEST_LOST_RECEIPT"] = "yes"
        fixture = runpy.run_path(str(HERE / "restore_ledger_live.py")) if ledger else None
        with (fixture["analytics"](docker, day, runner) if fixture else nullcontext({})) as extra:
            env.update(extra)
            if ledger:
                comparison_secret(docker, runner, env["METRILARK_TEST_ANALYTICS_KEY"])
            flags = [opt for key in env for opt in ("-e", key)]
            subprocess.run(
                [*docker, "exec", *flags, runner, "timeout", "155", "bash", "-c",
                 OPERATOR, "operator", binary, step["TEST"]],
                env=dict(os.environ, **env), check=True, timeout=165,
            )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    parser.add_argument("--ledger", action="store_true", help="include archived totals and analytics")
    modes.add_argument("--ordered", action="store_true", help="run steps 12 through 16 in sequence after database replacement")
    modes.add_argument("--selected", action="store_true", help="test paired selection, database replacement and a separate read-only operator")
    modes.add_argument("--lost", action="store_true", help="fail the final audit insert after publication")
    modes.add_argument("--changed-org", action="store_true", help="change the organization set during --ledger capture")
    parser.add_argument("--openssh", action="store_true", help="run registered step 9 commands over isolated OpenSSH")
    args = parser.parse_args()
    if args.openssh and not (args.selected or args.ordered):
        parser.error("--openssh requires --selected or --ordered")
    if (args.selected or args.ordered) and args.ledger:
        parser.error("--selected or --ordered runs separately from the hourly --ledger scenario")
    if args.changed_org and not args.ledger:
        parser.error("--changed-org requires --ledger")
    docker = services["local_docker"]()
    options = runner_args()
    if args.openssh:
        options[options.index(services["RUST"])] = runpy.run_path(str(HERE / "restore_openssh.py"))["IMAGE"]
    with services["temporary"](docker, options) as runner:
        # The ssh fixture needs the CLI's test hooks; OpenSSH runs the release build.
        binary = services["build"](docker, runner, hooks=not args.openssh)
        if args.selected or args.ordered:
            selected(docker, runner, binary, ordered=args.ordered, openssh=args.openssh)
            return
        exercise(docker, runner, binary, ledger=args.ledger, lost=args.lost, changed_org=args.changed_org)


if __name__ == "__main__":
    main()
