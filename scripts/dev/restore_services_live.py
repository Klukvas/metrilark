#!/usr/bin/env python3
"""Check supervised hourly capture, restart and refusal on isolated Linux.

Run with python3 -I scripts/dev/restore_services_live.py. Requires local Docker,
cached Rust 1.99.1 and PostgreSQL 18.6 images, and cached Cargo dependencies.
Use --installed for registered capture, audit and confirmation on the disposable node.
Add --openssh with the isolated test image described in restore_openssh.py to
transport the capture and recheck over loopback and interrupt the connection.
Only --installed without --openssh builds the CLI with `test-hooks` (the ssh
fixture on the program path); --openssh runs the release-built CLI over the
real sshd. No host database, published ports, external network or persistent test volume.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import secrets
import re
import runpy
import uuid
import subprocess
import time

ROOT = Path(__file__).resolve().parents[2]
TEST = "held::remote::process::hours::pair::supervised::live_pair_across_service_restarts"
RUST = "rust:1.99.1-slim-bookworm@sha256:f2c004e3d2d8b547e8cf7ffbc29205385f4e71d23e53e4e383065db5e9f822cd"
POSTGRES = "postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5"
# The inner launches of `exercise()`, in the order supervised_fixture.rs makes
# them; each `launch` prints "<kind> launch <case> passed" after its own
# assertions (supervised.rs, supervised_retained.rs). Both passes (service
# handlers and the private binary) make the same 17.
LAUNCHES = (
    "retained launch first passed", "retained launch repeat passed",
    "retained launch applied passed",
    "pair launch hold passed", "pair launch repeat passed", "pair launch capture passed",
    "pair launch hold passed", "pair launch repeat passed",
    "pair launch changed passed", "pair launch lost passed",
    "retained launch reopen passed",
    "retained launch advanced passed", "pair launch advanced passed",
    "retained launch regressed passed", "pair launch regressed passed",
    "retained launch restored passed", "pair launch restored passed",
)
LAUNCH_LINE = re.compile(r"(?:pair|retained) launch \S+ passed")


def check_launches(output: str) -> None:
    """Every inner case ran and passed, in order; a dropped case fails."""
    seen = tuple(line for line in output.splitlines() if LAUNCH_LINE.fullmatch(line))
    if seen != LAUNCHES:
        raise RuntimeError(f"expected {len(LAUNCHES)} inner launches in order, saw {len(seen)}: {seen}")


def local_docker() -> list[str]:
    host = subprocess.check_output(
        ["docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"],
        text=True,
    ).strip()
    if not host.startswith("unix:///"):
        raise RuntimeError("local Docker socket required")
    return ["docker", "--host", host]


def step9() -> dict:
    return runpy.run_path(str(Path(__file__).with_name("restore_step9_live.py")))


@contextmanager
def temporary(docker: list[str], args: list[str], **variables: str):
    node = step9()["detached"](
        docker, ["--pull=never", "--rm", "-d", *args], dict(os.environ, **variables), timeout=60,
    )
    try:
        yield node
    finally:
        subprocess.run([*docker, "stop", "--time", "2", node], check=True,
                       stdout=subprocess.DEVNULL, timeout=30)


def runner_args() -> list[str]:
    args = [
        "--network", "none", "--read-only", "--memory", "6800m", "--cpus", "3.5",
        "--pids-limit", "380",
        "--tmpfs", "/work:rw,exec,nosuid,nodev,size=4900m,mode=1777",
        "--tmpfs", "/tmp:rw,exec,nosuid,nodev,size=280m,mode=1777",
        "--tmpfs", "/vault:rw,noexec,nosuid,nodev,size=3g,mode=0700,uid=22000,gid=22000",
        "--tmpfs", "/run/secrets:rw,noexec,nosuid,nodev,size=1m,mode=0755",
        "-e", "CARGO_HOME=/work", "-e", "CARGO_TARGET_DIR=/work/target",
        "-e", "SQLX_OFFLINE=true", "-e", "CARGO_NET_OFFLINE=true",
        "-e", "CARGO_INCREMENTAL=0", "-e", "CARGO_PROFILE_DEV_DEBUG=0",
        "-e", "CARGO_BUILD_JOBS=3", "-w", "/src",
    ]
    # Cargo reads the manifests of all workspace members. It only builds the
    # requested ops test and its dependencies. The checkout stays read-only.
    for name in [
        "Cargo.lock", "Cargo.toml", "crates", ".sqlx", "migrations", "config/default.toml",
        "config/timezones.allow", "vendor/uap-core/regexes.yaml", "scripts/ci/tracing-lint",
        "docs/contracts/event.schema.json", "docs/contracts/referrer-sources.json",
        "docs/contracts/fixtures",
    ]:
        args += ["--mount", f"type=bind,src={ROOT / name},dst=/src/{name},readonly"]
    registry = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry"
    for name in ["index", "cache"]:
        args += ["--mount", f"type=bind,src={registry / name},dst=/work/registry/{name},readonly"]
    return [*args, RUST, "sleep", "1500"]


def build(docker: list[str], runner: str, *, hooks: bool) -> str:
    """Build the `metrilark` CLI and the live test; return the test binary.

    With `hooks` the CLI gets `test-hooks`: its recovery steps then reach the
    `ssh` fixture through the program path, as `--installed` needs. Without
    it the CLI is a release build that runs only `/usr/bin/ssh`: the plain
    mode uses the CLI only as node-side services, and `--openssh` runs it
    against the real sshd, the end-to-end proof of the release path.
    """
    features = ["--features", "test-hooks"] if hooks else []
    subprocess.run(
        [*docker, "exec", runner, "cargo", "build", "--offline", "--locked",
         "-p", "metrilark-cli", *features, "--bin", "metrilark"],
        check=True, timeout=900,
    )
    output = subprocess.check_output(
        [*docker, "exec", runner, "cargo", "test", "--offline", "--locked", "--all-features",
         "-p", "metrilark-ops", "-p", "metrilark-ingestion", "--test", "restore_step9_live",
         "--no-run", "--message-format=json-render-diagnostics"],
        text=True, timeout=900,
    )
    binaries = []
    for line in output.splitlines():
        obj = json.loads(line)
        if (obj.get("reason") == "compiler-artifact" and obj.get("executable")
                and obj["target"]["name"] == "restore_step9_live"):
            binaries.append(obj["executable"])
    binary, = binaries
    return binary


@contextmanager
def postgres(docker: list[str], runner: str, port: int, database: str, password: str):
    args = [
        "--network", f"container:{runner}",
        "--tmpfs", "/var/lib/postgresql:rw,nosuid,nodev,size=640m",
        "-e", "POSTGRES_PASSWORD", "-e", f"POSTGRES_DB={database}",
        POSTGRES, "-p", str(port), "-c", "listen_addresses=127.0.0.1",
    ]
    with temporary(docker, args, POSTGRES_PASSWORD=password) as node:
        for _ in range(60):
            result = subprocess.run(
                [*docker, "exec", node, "pg_isready", "-h", "127.0.0.1", "-p", str(port),
                 "-U", "postgres", "-d", database], stdout=subprocess.DEVNULL, timeout=10,
            )
            if result.returncode == 0:
                yield node
                return
            time.sleep(0.5)
        raise RuntimeError("disposable PostgreSQL failed to start")


def service_credentials(docker: list[str], runner: str, writer: str, sampler: str) -> None:
    # Test-only tmpfs in the runner, never a host or application mount.
    for name, uid, value in [
        ("control-pg-ledger-writer", 65532, writer),
        ("journal-budget-sampler", 22002, sampler),
    ]:
        subprocess.run(
            [*docker, "exec", "-i", runner, "bash", "-euC", "-c",
             'umask 077; cat > "$1"; chmod 0400 "$1"; chown "$2:$2" "$1"',
             "prepare", "/run/secrets/" + name, str(uid)],
            input=value, text=True, check=True, timeout=10,
        )


def exercise(docker: list[str], runner: str, binary: str, *, cli: bool = False) -> None:
    listing = subprocess.check_output(
        [*docker, "exec", runner, binary, "--list", "--ignored", "--exact", TEST],
        text=True, timeout=15,
    )
    if f"{TEST}: test" not in listing.splitlines():
        raise RuntimeError("Linux integration test missing")
    hour = (datetime.now(timezone.utc) - timedelta(hours=24)).replace(
        minute=0, second=0, microsecond=0,
    ).isoformat()
    control, journal, sampler, writer, observer = (secrets.token_hex(24) for _ in range(5))
    reader = secrets.token_hex(24)
    end = (datetime.fromisoformat(hour) + timedelta(hours=1)).isoformat()
    if cli:
        service_credentials(docker, runner, writer, sampler)
    with (postgres(docker, runner, 5432, "metrilark", control),
          postgres(docker, runner, 5444, "metrilark_journal", journal) as node):
        statements = []
        for path in sorted((ROOT / "migrations/journal").glob("*.up.sql")):
            statements.extend(["BEGIN;", path.read_text(), "COMMIT;"])
        statements.append(f"""
            ALTER ROLE budget_sampler PASSWORD '{sampler}';
            ALTER ROLE failover PASSWORD '{observer}';
            ALTER ROLE ledger_journal PASSWORD '{reader}';
            CREATE TABLE journal.event_test PARTITION OF journal.event
                FOR VALUES FROM ('{hour}') TO ('{end}');
            INSERT INTO journal.event
                (txid,seq,accepted_at,organization_id,project_id,environment_id,env_kind,source_class,
                 bill_class,event_id,generation,analytic_date,tariff_rules_version,schema_version,
                 cleaner_version,payload_format,batch_index,record_bytes,late,clock_skew,has_business_key,payload)
            OVERRIDING SYSTEM VALUE
            SELECT n::text::xid8,n,'{hour}','00000000-0000-0000-0000-000000000007',
                   '00000000-0000-0000-0000-000000000008','00000000-0000-0000-0000-000000000009',
                   1,CASE WHEN n < 144 THEN 2 ELSE 1 END,1,'service-test-'||n,1,'{hour[:10]}',
                   1,1,1,1,0,121,false,false,false,'x'::bytea
            FROM (SELECT generate_series(139,150) UNION ALL SELECT generate_series(201,202)) t(n);
            INSERT INTO journal.journal_meta
                (dataset_id,generation,epoch,activation_id,phase,active_slot,incarnation,
                 operation_id,maint_paused_at,maint_pause_reason)
            VALUES ('00000000-0000-0000-0000-000000000051',1,1,
                    '00000000-0000-0000-0000-000000000052','active','slot_a',
                    '00000000-0000-0000-0000-00000000004d',NULL,now(),'test');
            INSERT INTO journal.journal_cursor
                (dataset_id,activation_id,epoch,txid,seq,certificate_kind,closed_h,
                 timestamp_state,accepted_at,processed_until)
            SELECT dataset_id,activation_id,epoch,'202'::xid8,202,'processed','203'::xid8,
                   'known','{hour}'::timestamptz,'{hour}'::timestamptz + interval '1 second'
            FROM journal.journal_meta;
            INSERT INTO journal.ledger_position(dataset_id,activation_id,epoch,txid,seq,at)
            SELECT dataset_id,activation_id,epoch,'150'::xid8,150,now() FROM journal.journal_meta;
            INSERT INTO journal.processing_highwater
                (dataset_id,origin_activation_id,epoch,txid,seq,closed_h,cycle_id,exposure_state,
                 exposure_dataset_id,exposure_activation_id,exposure_epoch,exposure_txid,exposure_seq,
                 qualified_floor_p,exposure_continuity_id,exposure_continuity_sha256)
            SELECT dataset_id,activation_id,1,'150'::xid8,150,'155'::xid8,gen_random_uuid(),'known_clear',
                   dataset_id,activation_id,1,'150'::xid8,150,'{hour}',
                   '00000000-0000-0000-0000-000000000066',decode(repeat('a2',32),'hex')
            FROM journal.journal_meta;
            INSERT INTO journal.sampler_cursor(dataset_id,activation_id,epoch,txid,seq)
            SELECT dataset_id,activation_id,epoch,'202'::xid8,202 FROM journal.journal_meta;
            INSERT INTO journal.budget_snapshot
                (scope,unprocessed_bytes,organization_unprocessed_bytes,side_pool_bytes,
                 organization_side_bytes,key_bytes,organization_key_bytes,free_bytes,mode,
                 n_live,horizon_lag_ms,written_at)
            VALUES ('global',0,0,0,0,0,0,0,'degraded',1,0,now());
            INSERT INTO journal.quota_usage
            SELECT '00000000-0000-0000-0000-000000000007',
                   '00000000-0000-0000-0000-000000000008',1,kind,1,'{hour}'::timestamptz,n
            FROM (VALUES (1,9),(2,5)) rows(kind,n);
        """)
        subprocess.run(
            [*docker, "exec", "-i", node, "psql", "-XqAtw", "-v", "ON_ERROR_STOP=1",
             "-p", "5444", "-U", "postgres", "-d", "metrilark_journal"],
            input="\n".join(statements), text=True, check=True, timeout=60,
            stdout=subprocess.DEVNULL,
        )
        variables = {
            "PAIR_FIXTURE": "linux-private-v1", "PAIR_HOUR": hour,
            "PAIR_CLI": "yes" if cli else "no",
            "PAIR_OBSERVER": observer, "PAIR_ADMIN": journal, "PAIR_LEDGER_JOURNAL": reader,
            "PAIR_JOURNAL_PASSWORD": sampler, "PAIR_WRITER_PASSWORD": writer,
            "METRILARK__CONTROL_DB__HOST": "127.0.0.1", "METRILARK__CONTROL_DB__PORT": "5432",
            "METRILARK__CONTROL_DB__DATABASE": "metrilark", "METRILARK__CONTROL_DB__USER": "postgres",
            "METRILARK__CONTROL_DB__PASSWORD": control,
        }
        flags = [arg for name in variables for arg in ("-e", name)]
        result = subprocess.run(
            [*docker, "exec", *flags, runner, "timeout", "140", binary, "--exact", TEST,
             "--ignored", "--nocapture", "--test-threads=1"],
            env=dict(os.environ, **variables), check=False, timeout=150,
            stdout=subprocess.PIPE, text=True,
        )
        print(result.stdout, end="", flush=True)
        result.check_returncode()
        step9()["check_result"](result.stdout, "private binary" if cli else "service handlers")
        check_launches(result.stdout)


# Only executed inside restore_hours_host's read-only image. The test owns
# the service mounts and the two temporary PG instances for this invocation.
REGISTERED = r"""
set -eu
test "$PAIR_FIXTURE" = linux-retained-v1
test "$PAIR_INSTALLED" = yes
test ! -e /etc/metrilark/recovery.json
test ! -e /held/retained
if test "${PAIR_SSH:-}" = yes; then
    install -m 755 /work/target/debug/metrilark-host /usr/local/bin/metrilark-host
fi
install -m 755 /work/target/debug/metrilark /usr/local/bin/metrilark
mkdir -m 700 /var/lib/metrilark-host/slot_a
mkdir -m 755 /srv/journal/slot_a /etc/metrilark/slot_a
# journal-init's lock, owned by the slot account: root never creates it.
install -o 2101 -g 2101 -m 0600 /dev/null /srv/journal/slot_a/host.lock
printf 'journal-a\n' >/etc/metrilark/compose-profiles
# Recovery steps run only where root's own file says test.
printf 'test\n' >/etc/metrilark/node-environment
chown 0:0 /etc/metrilark/node-environment
chmod 0644 /etc/metrilark/node-environment
cfg=/etc/metrilark/slot_a/seed-sink.conf
printf 'root=/held/retained\nproducer_uid=65532\n' >"$cfg"
chmod 0600 "$cfg"
chown 2101:2101 "$cfg"
"$@" &
pid=$!
alive() {
    if ! kill -0 "$pid" 2>/dev/null; then wait "$pid"; exit 1; fi
    sleep 0.05
}
until compgen -G "/tmp/step9-*/retained-capture.ready" >/dev/null; do alive; done
cd /tmp/step9-*
stage() {
    until test -f "retained-$1.ready"; do alive; done
}
record=/srv/journal/slot_a/host.record
expected=$(mktemp -d)
cp active registration "$expected/"
install -m 600 active "$record"
install -m 600 registration /etc/metrilark/recovery.json
install -d -o 2101 -g 2101 -m 700 /held/retained
sampler=/run/secrets/journal-budget-sampler
mv "$sampler" "$sampler.disabled"
touch retained-capture.done
stage sampler
mv "$sampler.disabled" "$sampler"
touch retained-sampler.done
stage absent
mv /etc/metrilark/recovery.json "$expected/disabled"
# Confirmation must work with no ledger worker credential available.
mv /run/secrets/control-pg-ledger-writer /run/secrets/disabled
touch retained-absent.done
stage wrong-volume
install -m 600 other "$record"
install -m 600 registration /etc/metrilark/recovery.json
touch retained-wrong-volume.done
stage incomplete
install -m 600 active "$record"
files=(/held/retained/*/*/seed_overlap.receipt)
test "${#files[@]}" = 1
mv "${files[0]}" /held/removed
touch retained-incomplete.done
stage restored
test ! -e "${files[0]}"
mv /held/removed "${files[0]}"
touch retained-restored.done
if test "${PAIR_SSH:-}" = yes; then
    # Change only the isolated node's test records between the two audit reads.
    stage volume
    install -m 600 other "$record"
    touch retained-volume.done
    stage volume-ok
    install -m 600 active "$record"
    touch retained-volume-ok.done
    stage registration
    mv /etc/metrilark/recovery.json /etc/metrilark/paused
    touch retained-registration.done
    stage registration-ok
    mv /etc/metrilark/paused /etc/metrilark/recovery.json
    touch retained-registration-ok.done
fi
stage offline
mv "$sampler" "$sampler.disabled"
touch retained-offline.done
stage online
mv "$sampler.disabled" "$sampler"
touch retained-online.done
cd "$expected"
wait "$pid"
cmp -s active "$record"
cmp -s registration /etc/metrilark/recovery.json
"""


def audited_retained(docker: list[str], runner: str, binary: str, *,
                     installed: bool = False, openssh: bool = False) -> None:
    """Commit through the restore operator, interrupt its reply and retry."""
    if openssh:
        if not installed:
            raise ValueError("OpenSSH requires the isolated installation")
        runpy.run_path(str(Path(__file__).with_name("restore_openssh.py")))["prepare"](docker, runner)
    step = runpy.run_path(str(Path(__file__).with_name("restore_step9_live.py")))
    database = "step9_" + uuid.uuid4().hex
    day = (datetime.now(timezone.utc).date() - timedelta(days=4)).isoformat()
    control, journal, sampler, writer, observer, audit = (secrets.token_hex(24) for _ in range(6))
    with (postgres(docker, runner, 5432, "metrilark", control),
          postgres(docker, runner, 5444, database, journal) as node):
        reader = secrets.token_hex(24)
        setup = step["recent_setup"](secrets.token_hex(24), day, retained=True)
        setup += f"\nALTER ROLE ledger_journal PASSWORD '{reader}';"
        setup += f"\nALTER ROLE budget_sampler PASSWORD '{sampler}';"
        setup += f"\nALTER ROLE failover PASSWORD '{observer}';"
        step["execute"](docker, node, database, setup, port=5444)
        variables = {
            # Registered cut files require the 2 GiB emergency reserve.
            "TMPDIR": "/work",
            "PAIR_LEDGER_JOURNAL": reader,
            "PAIR_FIXTURE": "linux-retained-v1", "PAIR_WRITER_PASSWORD": writer,
            "METRILARK_TEST_STEP9_DAY": day, "METRILARK_TEST_STEP9_CASE": "retained",
            "METRILARK_TEST_STEP9_PORT": "5444", "METRILARK_TEST_STEP9_DATABASE": database,
            "METRILARK_TEST_STEP9_PASSWORD": sampler,
            "METRILARK_TEST_STEP9_OBSERVER_PASSWORD": observer,
            "METRILARK_TEST_STEP9_AUDIT_PASSWORD": audit,
            "METRILARK__CONTROL_DB__HOST": "127.0.0.1", "METRILARK__CONTROL_DB__PORT": "5432",
            "METRILARK__CONTROL_DB__DATABASE": "metrilark", "METRILARK__CONTROL_DB__USER": "postgres",
            "METRILARK__CONTROL_DB__PASSWORD": control,
        }
        if openssh:
            variables["PAIR_SSH"] = "yes"
        wrapper = []
        if installed:
            service_credentials(docker, runner, writer, sampler)
            variables.update(PAIR_INSTALLED="yes", TMPDIR="/tmp")
            wrapper = ["bash", "-c", REGISTERED, "retained"]
        flags = [arg for name in variables for arg in ("-e", name)]
        result = subprocess.run(
            [*docker, "exec", *flags, runner, "timeout", "140", *wrapper, binary, "--exact", step["TEST"],
             "--ignored", "--nocapture", "--test-threads=1"],
            env=dict(os.environ, **variables), check=False, timeout=150,
            stdout=subprocess.PIPE, text=True,
        )
        print(result.stdout, end="", flush=True)
        result.check_returncode()
        step["check_result"](result.stdout, "retained")
        if "retained cut and worker retry passed" not in result.stdout:
            raise RuntimeError("retained replay test missing")
        if installed and "installed reader refusals passed" not in result.stdout:
            raise RuntimeError("registered reader test missing")
        if installed and "installed journal-only retry passed" not in result.stdout:
            raise RuntimeError("registered source retry missing")
        if openssh:
            if "retained OpenSSH restart passed" not in result.stdout:
                raise RuntimeError("retained OpenSSH retry missing")
            if "retained remote audit rollback passed" not in result.stdout:
                raise RuntimeError("retained audit interruption missing")
            if "step15 remote reservation passed" not in result.stdout:
                raise RuntimeError("step 15 retained reservation missing")
            if "installed retained verify passed" not in result.stdout:
                raise RuntimeError("installed retained verification missing")
            print("Retained OpenSSH capture, audit rollback, restart and installed step 15 passed", flush=True)
        print("Registered capture, reader and journal-only restart passed" if installed else "Audited retained restart passed", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--installed", action="store_true", help="exercise registered capture, audit and confirmation")
    parser.add_argument("--openssh", action="store_true", help="test the installed services over loopback SSH")
    args = parser.parse_args()
    if args.openssh and not args.installed:
        parser.error("--openssh requires --installed")
    docker = local_docker()
    if args.installed:
        host = runpy.run_path(str(Path(__file__).with_name("restore_hours_host.py")))
        options = host["runner_args"]()
        if args.openssh:
            options[options.index(RUST)] = runpy.run_path(str(Path(__file__).with_name("restore_openssh.py")))["IMAGE"]
        with temporary(docker, options) as runner:
            binary = build(docker, runner, hooks=not args.openssh)
            audited_retained(docker, runner, binary, installed=True, openssh=args.openssh)
        return
    with temporary(docker, runner_args()) as runner:
        binary = build(docker, runner, hooks=False)
        audited_retained(docker, runner, binary)
        for cli in (False, True):
            print("Private service binary" if cli else "Service handlers", flush=True)
            exercise(docker, runner, binary, cli=cli)


if __name__ == "__main__":
    main()
