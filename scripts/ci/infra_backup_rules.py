"""Backup rules of infra-policy on a rendered node (4-09 S15b; ADR-0008 п. 4).

  pg-archive  control-pg runs images.control_pg with pgBackRest, archives
              WAL (archive_mode=on, archive-push of the values' stanza,
              archive_timeout=60s) and mounts the options' directory
              /etc/metrilark/pgbackrest (outside the release directory;
              host/apply.sh installs the render there), its secrets file and
              a host spool, and binds no other file into /etc/pgbackrest;
              the journal never archives
              (ADR-0001: it is not copied). The rendered pgbackrest.conf
              holds the stand's options (config/pgbackrest/pgbackrest.conf.tmpl)
              option for option, except where the repositories and the data
              are, verifies TLS, names buckets.pg and buckets.repo2 and never
              the exports or evidence bucket, and holds no key or cipher
              password: those are exactly the options of
              scripts/release_secrets.py's secrets file.
  backup-schedule
              main alone copies until the replica exists (S9*): pgBackRest at
              04:30 UTC and ClickHouse at 03:30 UTC (ADR-0008 пп. 4, 6), each
              timer Persistent and its service running host/backup.sh for its
              store, the metrics every 5 minutes; the ClickHouse sidecar runs
              images.ch_backup, never with `up` (profile backup), and writes
              to buckets.ch; host/backup.env names buckets.pg and buckets.ch,
              and repo1 is in the backup project.

Loaded by scripts/ci/infra_compose_policy.py; tested in
scripts/ci/tests/infra_backup_test.py.
"""
from __future__ import annotations

import re
from collections.abc import Mapping, Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
STAND_TEMPLATE = ROOT / "config/pgbackrest/pgbackrest.conf.tmpl"
CONTROL_CONF = "postgresql/control.conf"
JOURNAL_CONF = "postgresql/journal.conf"
PGBACKREST_CONF = "pgbackrest/pgbackrest.conf"
SERVICE = "control-pg"
SECRETS_MOUNT = "/etc/metrilark/secrets/pgbackrest-secrets.conf:/etc/pgbackrest/conf.d/secrets.conf:ro"
# The directory, from outside the release directory (5-03): a file bind would
# keep a running container on the file of an earlier release, which the
# release's rename of the deploy directory deletes. host/apply.sh installs the
# render there (APPLY_INSTALL).
CONF_DIR = "/etc/metrilark/pgbackrest"
CONF_MOUNT = f"{CONF_DIR}:/etc/pgbackrest:ro"
APPLY = ROOT / "infra/hosts/apply.sh"
APPLY_INSTALL = (f"PGBACKREST_DIR={CONF_DIR}", 'local rendered="$NODE_DIR/pgbackrest/pgbackrest.conf"',
                 'mv -f "$temp" "$PGBACKREST_DIR/pgbackrest.conf"', 'bash "$HOST/backup.sh" repo-reapply')
SPOOL = "/var/spool/pgbackrest"
# Where the repositories and the data are: the only options a node may set
# otherwise than the stand.
PLACE_OPTIONS = frozenset({
    "repo1-s3-endpoint", "repo1-s3-bucket", "repo1-s3-region", "repo1-storage-verify-tls",
    "repo2-s3-endpoint", "repo2-s3-bucket", "repo2-s3-region", "repo2-storage-verify-tls",
    "pg1-path", "backup-standby",
})
SECTION = re.compile(r"^\[(?P<name>[^\]]+)\]$")


def options(text: str) -> dict[str, dict[str, str]]:
    """section -> option -> value; comments and blank lines dropped."""
    sections: dict[str, dict[str, str]] = {}
    current = ""
    for line in (raw.strip() for raw in text.splitlines()):
        if not line or line.startswith("#"):
            continue
        match = SECTION.match(line)
        if match:
            current = match.group("name")
            sections.setdefault(current, {})
            continue
        name, _, value = line.partition("=")
        sections.setdefault(current, {})[name.strip()] = value.strip()
    return sections


def flat(sections: Mapping[str, Mapping[str, str]]) -> dict[str, str]:
    return {name: value for section in sections.values() for name, value in section.items()}


def postgres_settings(text: str) -> dict[str, str]:
    found = {}
    for line in text.splitlines():
        name, separator, value = line.partition("=")
        if separator and not name.strip().startswith("#"):
            found[name.strip()] = value.strip()
    return found


def check_archive_settings(label: str, files: Mapping[str, str], stanza: str) -> list[str]:
    control = postgres_settings(files.get(CONTROL_CONF, ""))
    want = {"archive_mode": "on", "archive_command": f"'pgbackrest --stanza={stanza} archive-push %p'",
            "archive_timeout": "60s"}
    problems = [f"{label}: control-pg {name} = {control.get(name)}, not {value}"
                for name, value in want.items() if control.get(name) != value]
    journal = postgres_settings(files.get(JOURNAL_CONF, ""))
    if JOURNAL_CONF in files and (journal.get("archive_mode", "off") != "off" or "archive_command" in journal):
        problems.append(f"{label}: the journal never archives (ADR-0001), archive_mode must stay off")
    return problems


def check_service(label: str, services: Mapping[str, Mapping], image: str, spool_dir: str) -> list[str]:
    service = services.get(SERVICE)
    if service is None:
        return [f"{label}: no {SERVICE} service"]
    problems = [] if service.get("image") == image else [f"{label}: {SERVICE} runs {service.get('image')}, not {image}"]
    volumes = [str(volume) for volume in service.get("volumes") or []]
    # The config and the secrets are fixed host paths: an exact match, so a
    # source that merely ends the same way (a release-relative path) fails.
    for mount in (SECRETS_MOUNT, CONF_MOUNT):
        if mount not in volumes:
            problems.append(f"{label}: {SERVICE} lacks the mount {mount}")
    spool = f"{spool_dir}:{SPOOL}"
    if not any(volume.endswith(spool) for volume in volumes):
        problems.append(f"{label}: {SERVICE} lacks the mount {spool}")
    # Only the config directory may be bound onto /etc/pgbackrest and only the
    # secrets file into it: any other bind there (a file again, or a second
    # source for the directory) would pin a release's file or shadow the
    # installed config.
    stray = [volume for volume in volumes if volume not in (SECRETS_MOUNT, CONF_MOUNT)
             and pgbackrest_target(volume)]
    if stray:
        problems.append(f"{label}: {SERVICE} binds onto /etc/pgbackrest besides {CONF_DIR} and the secrets: {stray}")
    return problems


def pgbackrest_target(volume: str) -> bool:
    """Whether a short-syntax volume lands on /etc/pgbackrest or below it."""
    parts = volume.split(":")
    target = parts[1] if len(parts) > 1 else parts[0]
    return target.rstrip("/") == "/etc/pgbackrest" or target.startswith("/etc/pgbackrest/")


def check_install(label: str, apply_text: str) -> list[str]:
    """host/apply.sh puts the render where control-pg mounts it."""
    return [f"{label}: host/apply.sh lacks `{line}`: the rendered {PGBACKREST_CONF} would never reach {CONF_DIR}"
            for line in APPLY_INSTALL if line not in apply_text]


def check_pgbackrest_conf(label: str, text: str, stand_text: str, buckets: Mapping[str, str], stanza: str,
                          secret_options: Sequence[str]) -> list[str]:
    if not text:
        return [f"{label}: no {PGBACKREST_CONF}"]
    node, stand = options(text), options(stand_text)
    problems = []
    if set(node) != {"global", stanza}:
        problems.append(f"{label}: sections {sorted(node)}, not global and the stanza {stanza}")
    node_flat, stand_flat = flat(node), flat(stand)
    leaked = sorted(set(node_flat) & set(secret_options))
    if leaked:
        problems.append(f"{label}: {PGBACKREST_CONF} holds {leaked}, which only conf.d/secrets.conf may")
    if set(stand_flat) - PLACE_OPTIONS != (set(node_flat) | set(secret_options)) - PLACE_OPTIONS:
        problems.append(f"{label}: options differ from the stand's: "
                        f"{sorted(set(stand_flat) ^ (set(node_flat) | set(secret_options)))}")
    changed = sorted(name for name in set(stand_flat) & set(node_flat) - PLACE_OPTIONS
                     if "@" not in stand_flat[name] and stand_flat[name] != node_flat[name])
    if changed:
        problems.append(f"{label}: {changed} differ from the stand's values")
    for repo, bucket in (("repo1", buckets["pg"]), ("repo2", buckets["repo2"])):
        if node_flat.get(f"{repo}-s3-bucket") != bucket:
            problems.append(f"{label}: {repo} must be bucket {bucket}, not {node_flat.get(f'{repo}-s3-bucket')}")
        if node_flat.get(f"{repo}-storage-verify-tls") != "y":
            problems.append(f"{label}: {repo} must verify TLS")
    targets = {node_flat.get("repo1-s3-bucket"), node_flat.get("repo2-s3-bucket")}
    forbidden = targets & {buckets["exports"], buckets["evidence"]}
    if forbidden:
        problems.append(f"{label}: pgBackRest writes to {sorted(forbidden)}")
    if "journal" in stanza:
        problems.append(f"{label}: the journal is never copied (ADR-0001 §4)")
    return problems


def check_archive(label: str, files: Mapping[str, str], services: Mapping[str, Mapping], values: Mapping[str, str],
                  secret_options: Sequence[str]) -> list[str]:
    stanza = values["pgbackrest.stanza"]
    buckets = {name: values[f"buckets.{name}"] for name in ("pg", "repo2", "exports", "evidence")}
    return (check_archive_settings(label, files, stanza)
            + check_service(label, services, values["images.control_pg"], values["data.pgbackrest_spool_dir"])
            + check_install(label, APPLY.read_text())
            + check_pgbackrest_conf(label, files.get(PGBACKREST_CONF, ""), STAND_TEMPLATE.read_text(), buckets,
                                    stanza, secret_options))


UNITS = "host/etc/systemd/system"
TIMERS = {"pg": "*-*-* 04:30:00 UTC", "ch": "*-*-* 03:30:00 UTC"}
SIDECAR = "clickhouse-backup"


def unit_settings(text: str) -> dict[str, list[str]]:
    found: dict[str, list[str]] = {}
    for line in text.splitlines():
        name, separator, value = line.partition("=")
        if separator and not line.startswith(("#", ";")):
            found.setdefault(name.strip(), []).append(value.strip())
    return found


def check_timers(label: str, node: str, files: Mapping[str, str]) -> list[str]:
    ours = sorted(path for path in files if path.startswith(f"{UNITS}/metrilark-backup-"))
    if node != "main":
        return [f"{label}: copies run on main until the replica exists (S9*), not {ours}"] if ours else []
    problems = []
    for store, calendar in (*TIMERS.items(), ("metrics", None)):
        timer = unit_settings(files.get(f"{UNITS}/metrilark-backup-{store}.timer", ""))
        service = unit_settings(files.get(f"{UNITS}/metrilark-backup-{store}.service", ""))
        if calendar is not None and (timer.get("OnCalendar") != [calendar] or timer.get("Persistent") != ["true"]):
            problems.append(f"{label}: metrilark-backup-{store}.timer must be OnCalendar={calendar}, Persistent")
        if calendar is None and timer.get("OnUnitActiveSec") != ["5min"]:
            problems.append(f"{label}: metrilark-backup-metrics.timer must run every 5min")
        exec_start = service.get("ExecStart", [""])
        if len(exec_start) != 1 or not exec_start[0].endswith(f"/host/backup.sh {store}"):
            problems.append(f"{label}: metrilark-backup-{store}.service must run host/backup.sh {store}, not {exec_start}")
    return problems


def check_sidecar(label: str, services: Mapping[str, Mapping], values: Mapping[str, str]) -> list[str]:
    service = services.get(SIDECAR)
    if service is None:
        return [f"{label}: no {SIDECAR} service"]
    problems = []
    if service.get("image") != values["images.ch_backup"]:
        problems.append(f"{label}: {SIDECAR} runs {service.get('image')}, not {values['images.ch_backup']}")
    if service.get("profiles") != ["backup"]:
        problems.append(f"{label}: {SIDECAR} must stay out of `up` (profiles: [backup])")
    url = str((service.get("environment") or {}).get("CH_S3_BUCKET_URL", ""))
    if url != f"{values['s3.backup_endpoint']}/{values['buckets.ch']}":
        problems.append(f"{label}: {SIDECAR} writes to {url}, not bucket {values['buckets.ch']} of the backup project")
    return problems


def check_backup_env(label: str, text: str, values: Mapping[str, str]) -> list[str]:
    settings = {name: value[-1].strip('"') for name, value in unit_settings(text).items()}
    want = {"PG_BUCKET": values["buckets.pg"], "CH_BUCKET": values["buckets.ch"],
            "BACKUP_ENDPOINT": values["s3.backup_endpoint"], "EVIDENCE_BUCKET": values["buckets.evidence"]}
    problems = [f"{label}: host/backup.env {name} is {settings.get(name)!r}, not {value!r}"
                for name, value in want.items() if settings.get(name) != value]
    if values["s3.backup_endpoint"] != f"https://{values['pgbackrest.repo1_host']}":
        problems.append(f"{label}: pgBackRest repo1 must be in the backup project ({values['s3.backup_endpoint']})")
    return problems


def check_schedule(label: str, node: str, files: Mapping[str, str], services: Mapping[str, Mapping],
                   values: Mapping[str, str]) -> list[str]:
    problems = check_timers(label, node, files)
    if node == "main":
        problems += check_sidecar(label, services, values) + check_backup_env(label, files.get("host/backup.env", ""),
                                                                              values)
    elif SIDECAR in services:
        problems.append(f"{label}: the ClickHouse sidecar belongs on main")
    return problems
