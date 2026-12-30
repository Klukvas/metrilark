#!/usr/bin/env python3
"""Render the node configuration of one environment (4-09 S6, D-5).

Inputs, all in git:
  infra/envs/<env>/values.toml           the environment's values;
  deploy/main.yml, deploy/secondary.yml  the Compose files of the two nodes;
  infra/templates/common/**              rendered for both nodes;
  infra/templates/<node>/**              rendered for that node only;
  COPIED, COPIED_TREES                   repository files and directories copied unchanged.

Output (`python3 infra/render.py <env> [--release <sha>]`): build/infra/<env>/<node>/compose.json
and the rendered templates. Staging and production share every input except
values.toml; the step infra-parity compares their renders. For scripts/release.sh
and deploy/images/build.sh, without writing anything:
  python3 infra/render.py <env> --release <sha> --image <name>        the released images.<name>
  python3 infra/render.py single [--size <size>] --budget              the host size's memory budget in MiB
  python3 infra/render.py <env> --release <sha> --identity <node>/<service>
                                                image, config hash label, PostgreSQL major
  python3 infra/render.py content-tag <caddy|control-pg>                the content tag of an image set

control-pg and Caddy carry CONFIG_HASH_LABEL, a hash of the node files they
mount: Compose recreates them when that configuration changes, and only then.

Values become variables named METRILARK_<DOTTED_KEY> (nodes.main.public_ipv4
-> METRILARK_NODES_MAIN_PUBLIC_IPV4). A node's templates also see its own
nodes.<node>.* as METRILARK_SELF_* and the other node's as METRILARK_PEER_*
(S13), so one host template serves both nodes. Compose strings may use ${NAME} and
${NAME:?message}; templates use $NAME or ${NAME} (string.Template). A name
without a value fails the render: no default may hide a missing value, so
`${NAME:-default}` and bare `$NAME` in Compose are refused. `$$` is a literal $.

Compose interpolation is done here rather than by `docker compose config`:
the result must not depend on the Compose version of the machine (the local
one is not the pinned 5.7.0), and the step needs no Docker.

The single-host profile (stage 6, docs/plans/stage-6/single-host.md п. 2):
`python3 infra/render.py single [--release <sha>]` renders one node, `single`,
into build/infra/single/single/ from infra/envs/single/values.toml
(environment.name = production). Its compose.json is generated from
deploy/main.yml by the spec of infra/single-allowlist.yml (rewired, absent,
added); its templates are common/, main/ and single/, plus the standby's
memory file from secondary/; SELF is nodes.main, PEER nodes.secondary. The
real domains, buckets, sender, SMTP host and registry namespace are not in
git: with --release each key of OVERRIDABLE comes from the environment
variable METRILARK_OVERRIDE__<KEY> (domains.app -> METRILARK_OVERRIDE__DOMAINS_APP),
and the Metrilark images get the registry namespace as a prefix. The error
reporting DSN (sentry.dsn_backend) and the Google client id (google.client_id) are
optional: unset or empty is `off`.
`--size small` renders the single host for a smaller server (п. 16): the
[memory] values and the budget of infra/sizes/small/size.toml, and its
database memory files; release.yml passes it from the variable HOST_SIZE.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import re
import shutil
import string
import sys
import tomllib
from collections.abc import Callable, Mapping
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[1]
NODES = ("main", "secondary")
SINGLE = "single"
# Render profile -> (environment.name its values must carry, the nodes it renders).
PROFILES: Mapping[str, tuple[str, tuple[str, ...]]] = {
    "staging": ("staging", NODES),
    "production": ("production", NODES),
    SINGLE: ("production", (SINGLE,)),
}
OUTPUT = "build/infra"
CREDENTIAL_FILES_DIR = "/etc/metrilark/secrets/"
# Host directories that hold a node's data; host/apply.sh creates them.
DATA_ROOTS = ("/srv/", "/var/lib/metrilark/", "/etc/metrilark/prometheus-targets")
# Written by root's tools on the host (the backup scripts' *.prom files, the
# operator's probe targets, release.sh's tracker scripts) and only read by containers.
# A service's own writable directory that node_exporter reads (4-08 S5b: a
# journal guard's metrics file): its owner writes, everyone reads.
SERVICE_WRITTEN_WORLD_READABLE = ("/var/lib/metrilark/textfile/",)
ROOT_WRITTEN = ("/var/lib/metrilark/", "/etc/metrilark/prometheus-targets", "/srv/tracker")
TEMPLATE_SUFFIX = ".tmpl"
# The images scripts/release.sh builds; values.toml names them with a tag
# that exists nowhere, and `--release <sha>` puts the commit's (S14).
RELEASED_IMAGES = ("images.journal", "images.app", "images.web", "images.caddy", "images.control_pg",
                   "images.ch_backup")
UNRELEASED_TAG = "unreleased"
# Of those, the images tagged by their content instead (5, release data step):
# what goes into them does not change between releases, and a new tag on every
# release made Compose recreate control-pg and Caddy under running services.
# Each names its Dockerfile and exactly the pins of VERSIONS_FILE that
# deploy/images/build.sh passes to it (scripts/ci/tests/release_identity_test.py
# holds the two lists equal). IMAGE_REBUILD_EPOCH is in both: a new date
# rebuilds them with current packages and gives them new tags.
VERSIONS_FILE = "scripts/ci/versions.sh"
CONTENT_TAGGED: Mapping[str, tuple[str, tuple[str, ...]]] = {
    "images.caddy": ("deploy/images/caddy.Dockerfile",
                     ("CADDY_BUILDER_IMAGE", "CADDY_RUNTIME_IMAGE", "CADDY_VERSION", "CADDY_DNS_MODULE",
                      "CADDY_DNS_MODULE_CLOUDFLARE",
                      "IMAGE_REBUILD_EPOCH")),
    "images.control_pg": ("deploy/images/control-pg.Dockerfile",
                          ("JOURNAL_RUNTIME_IMAGE", "PGBACKREST_VERSION", "PGBACKREST_PACKAGE",
                           "IMAGE_REBUILD_EPOCH")),
}
# deploy/images/build.sh names its image sets so.
CONTENT_TAGGED_SETS: Mapping[str, str] = {"caddy": "images.caddy", "control-pg": "images.control_pg"}
# Part of the hashed text: a change of how the tag is computed changes every tag.
CONTENT_TAG_SCHEME = "metrilark content tag v1"
CONTENT_TAG_PREFIX = "content-"
CONTENT_TAG_HEX = 24
# control-pg runs this PostgreSQL base; its major is the PGDATA format it opens.
CONTROL_PG_POSTGRES_PIN = "JOURNAL_RUNTIME_IMAGE"
# Services whose mounted configuration under the node directory takes effect only
# when the container is created: a hash of exactly those files goes into this
# label, so that a change of them, and only a change, recreates the container.
CONFIG_HASH_LABEL = "org.metrilark.config-hash"
CONFIG_LABELLED = ("control-pg", "caddy")
CONFIG_HASH_HEX = 24
# Stands in installimage.conf for the LUKS passphrase, which install.sh asks
# for in the rescue system: it is never in git or on a disk (K-3).
CRYPT_PASSPHRASE_PLACEHOLDER = "ASKED-BY-INSTALL-SH"
# Repository files every environment uses unchanged, copied into a node's
# output: one source for dev, the stand and the deployed nodes.
COPIED: Mapping[str, str] = {
    "main/clickhouse/server.xml": "config/clickhouse/server.xml",
    "main/clickhouse/users.xml": "config/clickhouse/users.xml",
    "main/caddy/Caddyfile.common": "config/caddy/Caddyfile",
    "secondary/caddy/Caddyfile.common": "config/caddy/Caddyfile",
    "main/observability/alloy/config.alloy": "ops/observability/alloy/config.alloy",
    "secondary/observability/alloy/config.alloy": "ops/observability/alloy/config.alloy",
    "main/observability/postgres-exporter/queries.yml": "ops/observability/postgres-exporter/queries.yml",
    "secondary/observability/postgres-exporter/queries.yml": "ops/observability/postgres-exporter/queries.yml",
    "secondary/observability/loki.yml": "ops/observability/loki.yml",
    "secondary/observability/blackbox.yml": "ops/observability/blackbox.yml",
    # The status page builder and what it imports, run by a timer on main (S13).
    "main/ops/status-page/build.py": "ops/status-page/build.py",
    "main/ops/status-page/maintenance.json": "ops/status-page/maintenance.json",
    "main/ops/observability/maintenance.py": "ops/observability/maintenance.py",
    "main/ops/observability/prometheus_api.py": "ops/observability/prometheus_api.py",
    "main/host/apply.sh": "infra/hosts/apply.sh",
    "secondary/host/apply.sh": "infra/hosts/apply.sh",
    # The disks and the unlock path (S13b): install.sh in the rescue system,
    # unlock.sh once on the installed node; tang-check.sh behind main's timer.
    "main/host/install.sh": "infra/hosts/install.sh",
    "secondary/host/install.sh": "infra/hosts/install.sh",
    "main/host/unlock.sh": "infra/hosts/unlock.sh",
    "secondary/host/unlock.sh": "infra/hosts/unlock.sh",
    "main/host/tang-check.sh": "infra/hosts/tang-check.sh",
    # The backup timers' entry point (S15c).
    "main/host/backup.sh": "infra/hosts/backup.sh",
    # Compose with the node's journal slot profile, for release.sh and the operator (S14).
    "main/host/compose.sh": "infra/hosts/compose.sh",
    "secondary/host/compose.sh": "infra/hosts/compose.sh",
}
# Repository directories copied the same way, every file under them (S12).
COPIED_TREES: Mapping[str, str] = {
    "secondary/observability/rules/recording": "ops/observability/rules/recording",
    "secondary/observability/grafana/provisioning": "ops/observability/grafana/provisioning",
    "secondary/observability/grafana/dashboards": "ops/observability/grafana/dashboards",
    # The backup wrappers of 4-07, run by main's timers and its sidecar (S15c).
    "main/backup": "scripts/backup",
}
COMPOSE_TOKEN = re.compile(r"\$(?:(?P<escaped>\$)|\{(?P<name>[A-Z][A-Z0-9_]*)(?P<required>:\?[^}]*)?\}|(?P<other>.?))")


# Junk that tools write into a checkout (.gitignore lists the same): never an input
# of the render, never shipped to a node. Nothing else is skipped.
JUNK_DIRECTORIES = frozenset({"__pycache__"})
JUNK_SUFFIXES = (".pyc", ".pyo")
JUNK_NAMES = frozenset({".DS_Store"})


class RenderError(ValueError):
    """A render that cannot be trusted: a missing value or a forbidden form."""


def is_junk(path: Path, base: Path) -> bool:
    """Whether `path` (under `base`) is a bytecode cache or another file the repository ignores."""
    parts = path.relative_to(base).parts
    return (any(part in JUNK_DIRECTORIES for part in parts[:-1])
            or parts[-1] in JUNK_NAMES or parts[-1].endswith(JUNK_SUFFIXES))


def tree_files(base: Path, pattern: str = "*") -> list[Path]:
    """The files under `base` matching `pattern`, sorted, without the junk of is_junk."""
    return [path for path in sorted(base.rglob(pattern)) if path.is_file() and not is_junk(path, base)]


def read_text(path: Path) -> str:
    """The text of a render input; a file that is not UTF-8 fails with its path."""
    try:
        return path.read_text()
    except UnicodeDecodeError as invalid:
        raise RenderError(f"{path}: not UTF-8 text ({invalid.reason} at byte {invalid.start})") from None


def flatten(table: Mapping[str, object], prefix: str = "") -> dict[str, str]:
    flat: dict[str, str] = {}
    for key, value in table.items():
        dotted = f"{prefix}{key}"
        if isinstance(value, Mapping):
            flat.update(flatten(value, f"{dotted}."))
        elif isinstance(value, (str, int)) and not isinstance(value, bool):
            flat[dotted] = str(value)
        else:
            raise RenderError(f"{dotted}: only strings and integers are values, not {type(value).__name__}")
    return flat


ACME_DNS_PROVIDERS = ("hetzner", "cloudflare")


def load_values(profile: str, root: Path = ROOT) -> dict[str, str]:
    """The values of a render profile; their environment.name is the profile's
    environment (`single` is production's)."""
    if profile not in PROFILES:
        raise RenderError(f"{profile!r} is not a render profile ({', '.join(PROFILES)})")
    path = root / "infra/envs" / profile / "values.toml"
    values = flatten(tomllib.loads(path.read_text()))
    environment = PROFILES[profile][0]
    if values.get("environment.name") != environment:
        raise RenderError(f"{path}: environment.name must be {environment!r}")
    # The Caddyfile template splices this word into a directive, and the policy check only searches
    # for one good line: a value with a newline would add directives. Whole-value match, no pattern.
    provider = values.get("domains.acme_dns_provider")
    if provider not in ACME_DNS_PROVIDERS:
        raise RenderError(f"{path}: domains.acme_dns_provider must be one of {', '.join(ACME_DNS_PROVIDERS)}, not {provider!r}")
    return values


def profile_values(profile: str, release: str | None, environ: Mapping[str, str],
                   root: Path = ROOT, size: str = "") -> dict[str, str]:
    """What one profile renders with: its values, for single the size's memory
    values, the overrides, the release's image tags and error-report release
    name and, for single, the registry namespace."""
    if size and profile != SINGLE:
        raise RenderError(f"--size applies to the single profile only, not {profile}")
    values = with_size(load_values(profile, root), size, root) if size else load_values(profile, root)
    values = with_overrides(values, environ, profile, release is not None)
    if release is not None:
        values = {**released(values, release, root), "sentry.release": f"metrilark@{release}"}
    return with_registry_namespace(values) if profile == SINGLE else values


def pins(root: Path = ROOT) -> dict[str, str]:
    """The NAME="value" lines of VERSIONS_FILE."""
    return dict(re.findall(r'^([A-Z0-9_]+)="([^"$]*)"$', (root / VERSIONS_FILE).read_text(), re.MULTILINE))


def content_tag(key: str, root: Path = ROOT) -> str:
    """The tag of a CONTENT_TAGGED image: a hash of its Dockerfile and of its
    own pins, so equal on every release that builds the same image, and
    unmoved by any other pin."""
    if key not in CONTENT_TAGGED:
        raise RenderError(f"{key}: not an image tagged by its content ({sorted(CONTENT_TAGGED)})")
    dockerfile, names = CONTENT_TAGGED[key]
    known = pins(root)
    missing = [name for name in names if name not in known]
    if missing:
        raise RenderError(f"{key}: {VERSIONS_FILE} has no {missing}")
    digest = hashlib.sha256(f"{CONTENT_TAG_SCHEME}\n".encode())
    digest.update(f"{dockerfile}\n".encode() + (root / dockerfile).read_bytes() + b"\n")
    for name in sorted(names):
        digest.update(f"{name}={known[name]}\n".encode())
    return CONTENT_TAG_PREFIX + digest.hexdigest()[:CONTENT_TAG_HEX]


def postgres_major(root: Path = ROOT) -> str:
    """The PostgreSQL major of control-pg's pinned base (postgres:18.6-… -> 18)."""
    match = re.fullmatch(r"postgres:(\d+)\.[^@]*@sha256:[0-9a-f]{64}", pins(root).get(CONTROL_PG_POSTGRES_PIN, ""))
    if match is None:
        raise RenderError(f"{VERSIONS_FILE}: {CONTROL_PG_POSTGRES_PIN} is not postgres:<major>.<minor>…@sha256:<digest>")
    return match.group(1)


def released(values: Mapping[str, str], sha: str, root: Path = ROOT) -> dict[str, str]:
    """values with the Metrilark images of RELEASED_IMAGES at tag `sha` instead
    of `unreleased` (S14): scripts/release.sh builds and ships them under the
    commit's sha; the CONTENT_TAGGED ones under their content tag. Nothing else
    of the render changes."""
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise RenderError(f"--release takes a full git sha, not {sha!r}")
    result = dict(values)
    for key in RELEASED_IMAGES:
        name, _, tag = values[key].partition(":")
        if tag != UNRELEASED_TAG:
            raise RenderError(f"{key}: {values[key]!r} must carry the tag {UNRELEASED_TAG!r} in values.toml")
        result[key] = f"{name}:{content_tag(key, root) if key in CONTENT_TAGGED else sha}"
    return result


def variable_name(key: str) -> str:
    return "METRILARK_" + key.upper().replace(".", "_").replace("-", "_")


def variables(values: Mapping[str, str]) -> dict[str, str]:
    names: dict[str, str] = {}
    for key, value in values.items():
        name = variable_name(key)
        if name in names:
            raise RenderError(f"{key}: variable {name} is taken by another key")
        names[name] = value
    return names


def interpolate(text: str, names: Mapping[str, str], where: str) -> str:
    def replace(match: re.Match[str]) -> str:
        if match.group("escaped"):
            return "$"
        name = match.group("name")
        if name is None:
            raise RenderError(f"{where}: only ${{NAME}} or ${{NAME:?message}} may be used, found ${match.group('other')}")
        if name not in names:
            raise RenderError(f"{where}: no value for {name}")
        return names[name]

    return COMPOSE_TOKEN.sub(replace, text)


def interpolate_tree(node: object, names: Mapping[str, str], where: str) -> object:
    if isinstance(node, str):
        return interpolate(node, names, where)
    if isinstance(node, list):
        return [interpolate_tree(item, names, f"{where}[{index}]") for index, item in enumerate(node)]
    if isinstance(node, dict):
        return {key: interpolate_tree(value, names, f"{where}.{key}") for key, value in node.items()}
    return node


def load_yaml(text: str) -> object:
    import yaml  # the CI venv has PyYAML (scripts/ci/requirements.txt)

    return yaml.safe_load(text)


def render_compose(path: Path, names: Mapping[str, str], load: Callable[[str], object] = load_yaml) -> str:
    document = load(path.read_text())
    if not isinstance(document, dict):
        raise RenderError(f"{path}: a Compose file is a mapping")
    rendered = interpolate_tree(document, names, path.name)
    return json.dumps(rendered, indent=2, sort_keys=True) + "\n"


def render_template(path: Path, names: Mapping[str, str]) -> str:
    text = read_text(path)
    try:
        return string.Template(text).substitute(names)
    except KeyError as missing:
        raise RenderError(f"{path}: no value for {missing.args[0]}") from None
    except ValueError as invalid:
        raise RenderError(f"{path}: {invalid}") from None


def templates_of(node: str, root: Path) -> dict[str, Path]:
    return templates_in(("common", node), root)


def templates_in(scopes: tuple[str, ...], root: Path) -> dict[str, Path]:
    """The templates of these scopes by their path in the node directory; a
    path two scopes define is an error, never an override."""
    found: dict[str, Path] = {}
    owner: dict[str, str] = {}
    for scope in scopes:
        base = root / "infra/templates" / scope
        for path in tree_files(base, f"*{TEMPLATE_SUFFIX}") if base.is_dir() else []:
            relative = path.relative_to(base).as_posix().removesuffix(TEMPLATE_SUFFIX)
            if relative in found:
                raise RenderError(f"{relative}: both {owner[relative]}/ and {scope}/ define it")
            found[relative], owner[relative] = path, scope
    return found


def node_variables(names: Mapping[str, str], values: Mapping[str, str], node: str) -> dict[str, str]:
    """names plus METRILARK_SELF_* and METRILARK_PEER_* of this node (S13)."""
    peer = next(other for other in NODES if other != node)
    aliases = {}
    for alias, owner in (("SELF", node), ("PEER", peer)):
        prefix = f"nodes.{owner}."
        aliases.update({f"METRILARK_{alias}_" + variable_name(key.removeprefix(prefix)).removeprefix("METRILARK_"): value
                        for key, value in values.items() if key.startswith(prefix)})
    taken = set(aliases) & set(names)
    if taken:
        raise RenderError(f"{sorted(taken)}: a value takes the name of a node alias")
    return {**names, **aliases}


def secret_owners(compose_json: str, node: str) -> str:
    """host/secret-owners: `<file> <uid> <gid>` of every file under CREDENTIAL_FILES_DIR
    a service of the node mounts. Compose file secrets are bind mounts that
    keep the host owner and mode, so each file belongs to the one uid that
    reads it, mode 0400 (S13); two readers with different uids fail here."""
    owners: dict[str, tuple[str, str]] = {}
    services = json.loads(compose_json).get("services") or {}
    top = json.loads(compose_json).get("secrets") or {}
    for name, service in sorted(services.items()):
        files = [str((top.get(str(item if isinstance(item, str) else item.get("source"))) or {}).get("file", ""))
                 for item in service.get("secrets") or []]
        files += [str(volume).split(":")[0] for volume in service.get("volumes") or [] if isinstance(volume, str)]
        user = str(service.get("user", ""))
        for path in (f for f in files if f.startswith(CREDENTIAL_FILES_DIR)):
            uid, _, gid = user.partition(":")
            if not uid.isdigit() or not gid.isdigit():
                raise RenderError(f"{node} {name}: reads {path} but has no numeric user")
            if owners.setdefault(path, (uid, gid)) != (uid, gid):
                raise RenderError(f"{node}: {path} is read by uids {owners[path][0]} and {uid}; one file, one reader")
    return "".join(f"{path.removeprefix(CREDENTIAL_FILES_DIR)} {uid} {gid}\n" for path, (uid, gid) in sorted(owners.items()))


def data_dirs(compose_json: str, node: str) -> str:
    """host/data-dirs: `<dir> <uid> <gid> <mode>` of every host directory a
    service of the node mounts from DATA_ROOTS (S13): a writable mount
    belongs to the service's uid, 0700 (0755 under SERVICE_WRITTEN_WORLD_READABLE:
    node_exporter reads it); ROOT_WRITTEN ones to root, 0755."""
    dirs: dict[str, tuple[str, str, str]] = {}
    for name, service in sorted((json.loads(compose_json).get("services") or {}).items()):
        uid, _, gid = str(service.get("user", "")).partition(":")
        for volume in service.get("volumes") or []:
            source, _, rest = str(volume).partition(":")
            if not source.startswith(DATA_ROOTS):
                continue
            if rest.endswith(":ro"):
                # A reader only: the directory is created by its writer's mount
                # or, for root's tools, here.
                if not source.startswith(ROOT_WRITTEN):
                    continue
                entry = ("0", "0", "0755")
            elif source.startswith(SERVICE_WRITTEN_WORLD_READABLE):
                entry = (uid, gid, "0755")
            else:
                entry = (uid, gid, "0700")
            if dirs.setdefault(source, entry) != entry:
                raise RenderError(f"{node}: {source} is mounted by {name} as {entry}, elsewhere as {dirs[source]}")
    return "".join(f"{path} {uid} {gid} {mode}\n" for path, (uid, gid, mode) in sorted(dirs.items()))


def installimage_config(values: Mapping[str, str], node: str) -> str:
    """host/installimage.conf (S13b): Hetzner's installimage from the rescue
    system. One disk, or two in RAID1; /boot outside LUKS, everything else
    in one LUKS volume with LVM: the journal's own XFS LV (ADR-0001 §2), then
    the root. No LV is left free for snapshots (ADR-0005 п. 3)."""
    disks = [disk.strip() for disk in values[f"nodes.{node}.disks"].split(",") if disk.strip()]
    if len(disks) not in (1, 2):
        raise RenderError(f"nodes.{node}.disks: one disk or two for RAID1, not {disks}")
    raid = ["SWRAID 1", "SWRAIDLEVEL 1"] if len(disks) == 2 else ["SWRAID 0"]
    return "\n".join([
        f"# installimage of the {node} node (4-09 S13b), run by host/install.sh in Hetzner's rescue system.",
        *[f"DRIVE{index} {disk}" for index, disk in enumerate(disks, start=1)],
        *raid,
        "BOOTLOADER grub",
        f"HOSTNAME metrilark-{node}",
        f"CRYPTPASSWORD {CRYPT_PASSPHRASE_PLACEHOLDER}",
        "PART /boot ext4 1G",
        "PART lvm vg0 all crypt",
        f"LV vg0 journal {values['journal.root']} xfs {values['host.journal_lv_size']}",
        "LV vg0 root / ext4 all",
        f"IMAGE {values['host.installimage_image']}",
    ]) + "\n"


def render(values: Mapping[str, str], root: Path = ROOT,
           load: Callable[[str], object] = load_yaml, profile: str = "", size: str = "") -> dict[str, str]:
    """Every rendered file of one profile, by its path under build/infra/<profile>/.
    Without a profile, the two nodes of staging or production. A size (single
    only) needs the values profile_values sized the same way."""
    if profile == SINGLE:
        return SINGLE_PART.render_single(values, root, load, size)
    if size:
        raise RenderError(f"--size applies to the single profile only, not {profile or 'staging/production'}")
    names = variables(values)
    files: dict[str, str] = {}
    for node in NODES:
        files[f"{node}/compose.json"] = render_compose(root / "deploy" / f"{node}.yml", names, load)
        files[f"{node}/host/secret-owners"] = secret_owners(files[f"{node}/compose.json"], node)
        files[f"{node}/host/data-dirs"] = data_dirs(files[f"{node}/compose.json"], node)
        files[f"{node}/host/installimage.conf"] = installimage_config(values, node)
        own = node_variables(names, values, node)
        for relative, path in templates_of(node, root).items():
            files[f"{node}/{relative}"] = render_template(path, own)
    copies = dict(COPIED)
    for target, source in COPIED_TREES.items():
        copies.update({f"{target}/{path.relative_to(root / source).as_posix()}": str(path.relative_to(root))
                       for path in tree_files(root / source)})
    for target, source in copies.items():
        if target in files:
            raise RenderError(f"{target}: both a template and a copy of {source}")
        files[target] = read_text(root / source)
    for node in NODES:
        files[f"{node}/compose.json"] = with_config_labels(files, node)
    return files


def mounted_files(service: Mapping[str, object]) -> list[str]:
    """The files under the node directory a service mounts (`./x:/target[:ro]`), by their path in it."""
    sources = (str(volume).split(":", 1)[0] for volume in service.get("volumes") or [] if isinstance(volume, str))
    return sorted(source.removeprefix("./") for source in sources if source.startswith("./"))


def config_hash(files: Mapping[str, str], node: str, name: str, service: Mapping[str, object]) -> str:
    """A hash of the node files the service mounts: their paths and contents."""
    mounted = mounted_files(service)
    if not mounted:
        raise RenderError(f"{node} {name}: carries {CONFIG_HASH_LABEL} but mounts no file of the node directory")
    digest = hashlib.sha256()
    for relative in mounted:
        if f"{node}/{relative}" not in files:
            raise RenderError(f"{node} {name}: mounts ./{relative}, which the render does not write")
        content = files[f"{node}/{relative}"].encode()
        digest.update(f"{relative}\n{len(content)}\n".encode() + content)
    return digest.hexdigest()[:CONFIG_HASH_HEX]


def with_config_labels(files: Mapping[str, str], node: str) -> str:
    """The node's compose.json with CONFIG_HASH_LABEL on each CONFIG_LABELLED service it has."""
    compose = json.loads(files[f"{node}/compose.json"])
    services = compose.get("services") or {}
    for name in CONFIG_LABELLED:
        if name not in services:
            continue
        service = services[name]
        labels = service.get("labels") or {}
        if not isinstance(labels, dict):
            raise RenderError(f"{node} {name}: labels must be a mapping")
        services[name] = {**service, "labels": {**labels, CONFIG_HASH_LABEL: config_hash(files, node, name, service)}}
    return json.dumps(compose, indent=2, sort_keys=True) + "\n"


def identity(files: Mapping[str, str], node: str, name: str, root: Path = ROOT) -> str:
    """`<image> <config hash> <PostgreSQL major or ->` of one service of a render (release.sh's guards)."""
    service = (json.loads(files[f"{node}/compose.json"]).get("services") or {}).get(name)
    if service is None:
        raise RenderError(f"{node} has no service {name}")
    label = (service.get("labels") or {}).get(CONFIG_HASH_LABEL, "")
    if not label:
        raise RenderError(f"{node} {name}: no {CONFIG_HASH_LABEL} label")
    major = postgres_major(root) if name == "control-pg" else "-"
    return f"{service['image']} {label} {major}"


def write(files: Mapping[str, str], target: Path) -> None:
    for relative, text in files.items():
        path = target / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)


def print_content_tag(arguments: list[str]) -> int:
    """`content-tag <set>`: the tag deploy/images/build.sh builds that set under."""
    if len(arguments) != 1 or arguments[0] not in CONTENT_TAGGED_SETS:
        print(f"infra/render.py: usage: content-tag <{'|'.join(CONTENT_TAGGED_SETS)}>", file=sys.stderr)
        return 1
    try:
        print(content_tag(CONTENT_TAGGED_SETS[arguments[0]]))
    except RenderError as error:
        print(f"infra/render.py: {error}", file=sys.stderr)
        return 1
    return 0


def load_single_part() -> ModuleType:
    """infra/render_single.py, with this module's names: it holds the single
    profile, and what callers use of it is re-exported below."""
    sys.dont_write_bytecode = True  # infra-secrets refuses binary files under infra/
    name = f"{__name__}_single"
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name("render_single.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    module.use_render(RenderModuleNames())
    return module


class RenderModuleNames:
    """This module's own names, read when render_single.py calls them, so it
    needs no import of render.py under whatever name that was loaded."""

    def __getattr__(self, name: str) -> object:
        try:
            return globals()[name]
        except KeyError:
            raise AttributeError(name) from None


SINGLE_PART = load_single_part()
SINGLE_SPEC, SINGLE_SOURCE_COMPOSE = SINGLE_PART.SINGLE_SPEC, SINGLE_PART.SINGLE_SOURCE_COMPOSE
SINGLE_EXTRA_TEMPLATES, SINGLE_COPIED = SINGLE_PART.SINGLE_EXTRA_TEMPLATES, SINGLE_PART.SINGLE_COPIED
ESCROW_ARRIVES_WITH, NEVER_REWIRED = SINGLE_PART.ESCROW_ARRIVES_WITH, SINGLE_PART.NEVER_REWIRED
OVERRIDE_PREFIX, OVERRIDABLE = SINGLE_PART.OVERRIDE_PREFIX, SINGLE_PART.OVERRIDABLE
PLACEHOLDER_MARKS = SINGLE_PART.PLACEHOLDER_MARKS
override_name, with_overrides = SINGLE_PART.override_name, SINGLE_PART.with_overrides
with_registry_namespace = SINGLE_PART.with_registry_namespace
single_installimage_config, load_single_spec = SINGLE_PART.single_installimage_config, SINGLE_PART.load_single_spec
rewire, single_compose = SINGLE_PART.rewire, SINGLE_PART.single_compose
SINGLE_SIZES, SIZES_DIR = SINGLE_PART.SINGLE_SIZES, SINGLE_PART.SIZES_DIR
SIZE_REPLACED, SIZE_FRAGMENTS = SINGLE_PART.SIZE_REPLACED, SINGLE_PART.SIZE_FRAGMENTS
with_size, check_size = SINGLE_PART.with_size, SINGLE_PART.check_size
single_copies, render_single = SINGLE_PART.single_copies, SINGLE_PART.render_single


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if argv[:1] == ["content-tag"]:
        return print_content_tag(argv[1:])
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("environment", choices=tuple(PROFILES), metavar="profile",
                        help=f"one of {', '.join(PROFILES)}")
    parser.add_argument("--out", type=Path, help="default: build/infra/<profile>")
    parser.add_argument("--release", metavar="SHA", help="the Metrilark images at this commit's tag (release.sh)")
    parser.add_argument("--size", metavar="SIZE", default="",
                        help=f"single only: a host size ({', '.join(SINGLE_PART.SINGLE_SIZES)}); "
                             "without it the full host")
    parser.add_argument("--image", metavar="NAME", help="print the released images.NAME and write nothing")
    parser.add_argument("--budget", action="store_true",
                        help="single only: print single.memory_budget_mib of the size and write nothing")
    parser.add_argument("--identity", metavar="NODE/SERVICE",
                        help="print `<image> <config hash> <PostgreSQL major or ->` of one service and write nothing")
    arguments = parser.parse_args(argv)
    target = arguments.out or ROOT / OUTPUT / arguments.environment
    profile = arguments.environment
    nodes = PROFILES[profile][1]
    try:
        if arguments.size:
            SINGLE_PART.check_size(arguments.size)
        values = profile_values(profile, arguments.release or None, os.environ, size=arguments.size)
        if arguments.image:
            if f"images.{arguments.image}" not in values:
                raise RenderError(f"values.toml has no images.{arguments.image}")
            print(values[f"images.{arguments.image}"])
            return 0
        if arguments.budget:
            if "single.memory_budget_mib" not in values:
                raise RenderError(f"--budget applies to the single profile only, not {profile}")
            print(values["single.memory_budget_mib"])
            return 0
        files = render(values, profile=profile, size=arguments.size)
        if arguments.identity:
            node, _, service = arguments.identity.partition("/")
            if node not in nodes:
                raise RenderError(f"--identity takes <{'|'.join(nodes)}>/<service>, not {arguments.identity!r}")
            print(identity(files, node, service))
            return 0
    except RenderError as error:
        print(f"infra/render.py: {error}", file=sys.stderr)
        return 1
    if target.is_dir() and (ROOT / OUTPUT) in target.resolve().parents:
        shutil.rmtree(target)  # no stale file from an earlier render survives
    write(files, target)
    missing = [path for path in SINGLE_COPIED if profile == SINGLE and path not in files]
    if missing:
        print(f"infra/render.py: warning: {missing} not rendered: {list(SINGLE_COPIED.values())} is not in the "
              f"tree yet (it arrives with {ESCROW_ARRIVES_WITH})", file=sys.stderr)
    sized = f" (size {arguments.size})" if arguments.size else ""
    print(f"infra/render.py: {len(files)} files of {profile}{sized} in {target}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
