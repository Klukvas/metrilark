"""Journal-guard rule of infra-policy (4-08 S5b), on the rendered nodes.

  journal-guards  each journal-guard-<slot> keeps `network_mode: none` and no
                  published port; its mounts are exactly its PGDATA (read-only),
                  its socket directory and ONE writable directory of its own,
                  <data.textfile_dir>/journal_guard_<slot>, where it writes its
                  metrics file for node_exporter (4-08 decision on prod guard
                  metrics: no new network, port or firewall rule); its
                  environment names that file and its slot; node_exporter
                  reads that directory, read-only.

  single-journal  the single host (stage 6): both slots run production's
                  journal.conf with no other command-line setting, and slot B
                  replicates with a passfile in tmpfs (check_single_journal).

Loaded by infra_compose_policy.py; the functions take plain data so the tests
need no render.
"""
from __future__ import annotations

from collections.abc import Mapping

SLOTS = ("a", "b")
PGDATA_ENV = "METRILARK__JOURNAL_GUARD__PGDATA_PATH"
TEXTFILE_ENV = "METRILARK__JOURNAL_GUARD__METRICS_TEXTFILE"
SLOT_ENV = "METRILARK__JOURNAL_GUARD__METRICS_SLOT"
CONTAINER_TEXTFILE_DIR = "/run/textfile"
EXPORTER = "node-exporter"
EXPORTER_TEXTFILE_ROOT = "/var/lib/node_exporter/textfile"
EXPORTER_FLAG = "--collector.textfile.directory="


SERVER_CONFIG = "./postgresql/journal.conf:/etc/postgresql/postgresql.conf:ro"
CONFIG_FILE_OPTION = "config_file=/etc/postgresql/postgresql.conf"
STANDBY = "journal-pg-b"
STANDBY_PASSFILE = "/tmp/pgpass"
STANDBY_SECRET = "/etc/metrilark/secrets/journal-replicator:/run/secrets/journal-replicator:ro"
STANDBY_OPTIONS = {
    "primary_conninfo": "host=journal-pg port=5432 user=replicator application_name=journal_standby "
                        f"passfile={STANDBY_PASSFILE}",
    "primary_slot_name": "journal_standby",
}


# The standby's wrapper, word for word: it writes the passfile and runs the
# server; any other line (a setting appended to postgresql.auto.conf, an extra
# flag) would change the commit path without a trace in the -c options.
STANDBY_PASSFILE_LINE = (r"sed -e 's/[\\:]/\\&/g' -e 's/^/journal-pg:5432:replication:replicator:/' "
                         f"/run/secrets/journal-replicator > {STANDBY_PASSFILE}")
SHELL_WRAPPER = ["/bin/bash", "-euo", "pipefail", "-c"]


def server_argv(journal_root: str, slot: str) -> list[str]:
    """A slot's whole server command line: its PGDATA, production's
    journal.conf and, for the standby, exactly its two replication settings."""
    argv = ["postgres", "-D", f"{journal_root}/slot_{slot}/pgdata", "-c", CONFIG_FILE_OPTION]
    if f"journal-pg-{slot}" == STANDBY:
        argv += [word for name, value in STANDBY_OPTIONS.items() for word in ("-c", f"{name}={value}")]
    return argv


def standby_entrypoint(journal_root: str) -> list[str]:
    """journal-pg-b's entrypoint, exactly: umask, the passfile, the server."""
    words = server_argv(journal_root, STANDBY.removeprefix("journal-pg-"))
    server = " ".join(word if " " not in word else f"'{word}'" for word in words)
    return [*SHELL_WRAPPER, "\n".join(["umask 077", STANDBY_PASSFILE_LINE, f"exec {server}", ""])]


def check_single_journal(label: str, services: Mapping[str, Mapping], argv_of, journal_root: str) -> list[str]:
    """single-journal (stage 6): both slots run on the single host with the
    production journal.conf and a command line equal to server_argv, so no
    flag (-F, -c) can lower it; slot B's entrypoint is standby_entrypoint word
    for word: the synchronous standby logs in to the primary with a password
    from a passfile in its tmpfs, never with password= in primary_conninfo, and
    nothing else runs before the server. argv_of(service) is the server's
    command line (infra_compose_policy.postgres_argv)."""
    problems = []
    for slot in SLOTS:
        name = f"journal-pg-{slot}"
        server = services.get(name)
        if server is None:
            problems.append(f"{label}: {name} is required")
            continue
        argv, wanted = argv_of(server), server_argv(journal_root, slot)
        if argv != wanted or server.get("command"):
            problems.append(f"{label} {name}: runs {argv} with command {server.get('command')}, exactly {wanted}")
        if SERVER_CONFIG not in [str(volume) for volume in server.get("volumes") or []]:
            problems.append(f"{label} {name}: must run production's journal.conf ({SERVER_CONFIG})")
        if server.get("profiles"):
            problems.append(f"{label} {name}: both slots run on the single host, no profile")
    standby = services.get(STANDBY) or {}
    if standby.get("entrypoint") != standby_entrypoint(journal_root):
        problems.append(f"{label} {STANDBY}: the entrypoint must be exactly the passfile wrapper "
                        "(infra_guard_rules.standby_entrypoint)")
    if "/tmp" not in (standby.get("tmpfs") or []):
        problems.append(f"{label} {STANDBY}: {STANDBY_PASSFILE} must be on its tmpfs /tmp")
    if STANDBY_SECRET not in [str(volume) for volume in standby.get("volumes") or []]:
        problems.append(f"{label} {STANDBY}: must mount its password read-only ({STANDBY_SECRET})")
    return problems


def guard_dir_name(slot: str) -> str:
    return f"journal_guard_{slot}"


def check_guards(label: str, services: Mapping[str, Mapping], journal_root: str, textfile_dir: str) -> list[str]:
    problems = []
    present = []
    for slot in SLOTS:
        name = f"journal-guard-{slot}"
        guard = services.get(name)
        if guard is None:
            continue  # journal-slots reports a missing guard
        present.append(slot)
        where = f"{label} {name}"
        environment = guard.get("environment") or {}
        slot_root = f"{journal_root}/slot_{slot}"
        wanted = {
            f"{slot_root}/pgdata:{slot_root}/pgdata:ro",
            f"{slot_root}/run:/var/run/postgresql",
            f"{textfile_dir}/{guard_dir_name(slot)}:{CONTAINER_TEXTFILE_DIR}",
        }
        got = [str(volume) for volume in guard.get("volumes") or []]
        failures = {
            "network_mode must be none": guard.get("network_mode") != "none",
            "must not publish ports": bool(guard.get("ports")),
            "must not join a network": bool(guard.get("networks")),
            f"{TEXTFILE_ENV} must be {CONTAINER_TEXTFILE_DIR}/{guard_dir_name(slot)}.prom":
                environment.get(TEXTFILE_ENV) != f"{CONTAINER_TEXTFILE_DIR}/{guard_dir_name(slot)}.prom",
            f"{SLOT_ENV} must be {slot}": environment.get(SLOT_ENV) != slot,
            f"volumes must be exactly {sorted(wanted)}, found {sorted(got)}":
                len(got) != len(set(got)) or set(got) != wanted,
        }
        problems += [f"{where}: {message}" for message, failed in failures.items() if failed]
    exporter = services.get(EXPORTER)
    if exporter is not None and present:
        flags = {str(word) for word in exporter.get("command") or [] if str(word).startswith(EXPORTER_FLAG)}
        mounts = [str(volume) for volume in exporter.get("volumes") or []]
        problems += [f"{label} {EXPORTER}: must read {EXPORTER_TEXTFILE_ROOT}/{guard_dir_name(slot)}"
                     for slot in present
                     if f"{EXPORTER_FLAG}{EXPORTER_TEXTFILE_ROOT}/{guard_dir_name(slot)}" not in flags]
        problems += [f"{label} {EXPORTER}: the textfile directory must be mounted read-only"
                     for mount in mounts
                     if mount.split(":")[1:2] == [EXPORTER_TEXTFILE_ROOT] and not mount.endswith(":ro")]
    return problems
