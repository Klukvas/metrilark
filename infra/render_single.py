"""The single-host profile of infra/render.py (stage 6, docs/plans/stage-6/single-host.md п. 2).

Not run on its own: render.py loads it and hands it its own names (use_render),
then re-exports what is here, so callers keep using render.py alone. The
profile is production's main node, turned into one host by the spec of
infra/single-allowlist.yml: deploy/main.yml generates its compose.json
(rewired, absent, added, extra mounts, data network), and the real names of
OVERRIDABLE come from METRILARK_OVERRIDE__* on a release only.
"""

from __future__ import annotations

import copy
import json
import re
import tomllib
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any

SINGLE = "single"
# The spec that turns deploy/main.yml into the single host's compose.json, and
# what it leaves out of the main node's render.
SINGLE_SPEC = "infra/single-allowlist.yml"
SINGLE_SOURCE_COMPOSE = "deploy/main.yml"
SINGLE_TEMPLATE_SCOPES = ("common", "main", SINGLE)
SINGLE_SELF, SINGLE_PEER = "main", "secondary"
# The standby slot's memory settings are the secondary's (ADR-0001 §2).
SINGLE_EXTRA_TEMPLATES: Mapping[str, str] = {
    "standby/postgresql/journal-memory.conf": "infra/templates/secondary/postgresql/journal-memory.conf.tmpl",
}
# The secrets escrow the host deploy runs before any data exists (WP4 writes
# it). It arrives in the same merge as the bootstrap: once the bootstrap is in
# the tree, a missing escrow script is an error, never a silent gap in the bundle.
SINGLE_COPIED: Mapping[str, str] = {"single/host/single-escrow.sh": "infra/hosts/single-escrow.sh"}
ESCROW_ARRIVES_WITH = "infra/hosts/single-bootstrap.sh"
# Fields a rewire may never touch: the hardening of every container (ADR-0009).
NEVER_REWIRED = frozenset({"read_only", "cap_drop", "security_opt", "ulimits", "user"})
# mem_limit may be rewired only to another [memory] value, never to a literal or away.
MEMORY_LIMIT = "mem_limit"
MEMORY_VARIABLE = re.compile(r"\$\{METRILARK_MEMORY_[A-Z0-9_]+:\?values\}")
# A volumes rewire keeps main.yml's mounts and swaps only the files the spec
# names (a ./ file for another); a mount it adds is one of extra_mounts, each with a reason.
VOLUMES = "volumes"
# A file a swap names: a path inside the node directory, no .. segment.
SWAP_FILE = re.compile(r"\./[A-Za-z0-9_./-]+")
EXTRA_MOUNT = re.compile(r"/etc/metrilark/secrets/(?P<name>[a-z0-9-]+):/run/secrets/(?P=name):ro")
# The only change of the top-level networks a spec may make: one new field
# (the data network's dynamic pool) and one unused network dropped.
NETWORK_FIELDS = frozenset({("data", "ipam.config.0.ip_range")})
NETWORK_REMOVABLE = frozenset({"observability"})
# The keys whose real values stay out of git (D4): overlaid at render time from
# METRILARK_OVERRIDE__<KEY>, single profile only, each checked by its pattern.
OVERRIDE_PREFIX = "METRILARK_OVERRIDE__"
# A label is letters, digits and inner hyphens; the top-level one may be a
# punycode one (xn--p1ai) but never all digits.
HOST_LABEL = r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?"
HOST_NAME = rf"(?=.{{1,253}}$)(?:{HOST_LABEL}\.)+(?![0-9]+$){HOST_LABEL}"
BUCKET_NAME = r"[a-z0-9][a-z0-9-]{1,61}[a-z0-9]"
OVERRIDABLE: Mapping[str, re.Pattern[str]] = {
    "domains.app": re.compile(HOST_NAME),
    "domains.ingest": re.compile(HOST_NAME),
    "app.mail_from": re.compile(rf"[a-z0-9][a-z0-9._+-]{{0,63}}@{HOST_NAME}"),
    "app.smtp_host": re.compile(HOST_NAME),
    "buckets.pg": re.compile(BUCKET_NAME),
    "buckets.ch": re.compile(BUCKET_NAME),
    "buckets.exports": re.compile(BUCKET_NAME),
    "buckets.evidence": re.compile(BUCKET_NAME),
    "single.registry_namespace": re.compile(r"[a-z0-9]{4,30}"),
    # `off`, or an https DSN (ADR-0012): sentry.io, bare or under it, only in the
    # EU region, and a port up to 65535. Most malformed values fail here; the
    # services' own URL parser has the last word at start.
    "sentry.dsn_backend": re.compile(
        r"off|https://[A-Za-z0-9]{1,64}@(?!(?:[a-z0-9.-]*(?<!\.de)\.)?sentry\.io[:/])"
        r"[a-z0-9](?:[a-z0-9.-]{0,251}[a-z0-9])?"
        r"(?::(?:[0-9]{1,4}|[1-5][0-9]{4}|6[0-4][0-9]{3}|65[0-4][0-9]{2}|655[0-2][0-9]|6553[0-5]))?"
        r"(?:/[A-Za-z0-9_-]{1,64}){0,3}/[0-9]{1,20}"),
    # `off`, or the client id the API accepts (crates/core/src/config/auth/google.rs).
    "google.client_id": re.compile(r"off|[0-9]+-[a-z0-9]+\.apps\.googleusercontent\.com"),
}
# Keys a release may leave unset or empty, and what is rendered then.
OPTIONAL_OVERRIDES: Mapping[str, str] = {"sentry.dsn_backend": "off", "google.client_id": "off"}
# Never quoted in an error: the release log is public.
UNQUOTED_OVERRIDES = frozenset({"sentry.dsn_backend", "google.client_id"})
# Overridable keys that must differ from each other: Caddy serves one site per name.
DISTINCT_OVERRIDES = (("domains.app", "domains.ingest"),)
# What git holds in place of an overridable value: a render that still carries
# one is not deployable (the host deploy's preflight refuses it).
PLACEHOLDER_MARKS = (".invalid", "registry-namespace-placeholder")
SPEC_SECTIONS = ("rewired", "absent", "added", "not_rendered", "extra_mounts", "networks")
# Host sizes of the single profile (docs/plans/stage-6/single-host.md п. 16):
# `--size <size>` overlays the [memory] values and the memory budget from
# infra/sizes/<size>/size.toml and changes the database memory files below,
# nothing else. Without a size the host is the full one, byte for byte.
# infra-parity (category host-size) and infra-policy hold every size.
SIZES_DIR = "infra/sizes"
SINGLE_SIZES = ("small",)
SIZE_VALUES_FILE = "size.toml"
SIZE_KEY = re.compile(r"memory\.(?:main|secondary)\.[a-z_]+|single\.memory_budget_mib")
# A size's own file replaces one of these whole: infra/sizes/<size>/<path>.tmpl.
SIZE_REPLACED = ("postgresql/control-memory.conf", "postgresql/journal-memory.conf")
# Or goes into one of these, just before the closing tag: infra/sizes/<size>/<path>.fragment.
# ClickHouse reads the settings there after config/clickhouse/server.xml and
# users.xml, which stay shared with the dev compose and the other profiles.
SIZE_FRAGMENTS = ("clickhouse/config.d/deployed.xml", "clickhouse/users.d/deployed.xml")
FRAGMENT_SUFFIX = ".fragment"
CLICKHOUSE_CLOSE = "</clickhouse>\n"
# The only (service, path) pairs the spec may rewire, closed: each is held by a
# rule of its own (data-ports, the volumes swap, memory-budget, single-journal's
# exact entrypoint, standby-worker, caddy-upstreams). Any other field, a server's
# command line, a guard's command, a tmpfs or sysctls, stays main.yml's.
REWIRABLE = frozenset({
    ("control-pg", "ports"), ("control-pg", "volumes"),
    ("journal-pg-a", "profiles"), ("journal-pg-a", "ports"), ("journal-pg-a", "volumes"),
    ("journal-guard-a", "profiles"),
    ("journal-pg-b", "profiles"), ("journal-pg-b", "ports"), ("journal-pg-b", "networks"),
    ("journal-pg-b", "mem_limit"), ("journal-pg-b", "volumes"), ("journal-pg-b", "entrypoint"),
    ("journal-guard-b", "profiles"),
    ("clickhouse", "ports"),
    ("api", "ports"),
    ("ingest", "environment.METRILARK__INGEST__TRUSTED_PROXIES"), ("ingest", "ports"),
    ("worker", "environment.METRILARK__JOURNAL_MAINT__LOCAL_SLOTS"),
    ("worker", "environment.METRILARK__JOURNAL_MAINT_STANDBY_DB__HOST"),
    ("worker", "environment.METRILARK__JOURNAL_MAINT_STANDBY_DB__PORT"),
    ("worker", "environment.METRILARK__LEDGER_ARCHIVE__ENABLED"), ("worker", "ports"),
    ("salt-rotator", "ports"),
    ("caddy", "environment.METRILARK_INGEST_UPSTREAMS"), ("caddy", "ports"),
})
# Fields the spec may only drop: a profile set to [never] would keep a guard
# from ever starting.
REMOVE_ONLY = frozenset({"profiles"})
REWIRE_KEYS = (frozenset({"service", "path", "from", "value", "reason"}),
               frozenset({"service", "path", "from", "remove", "reason"}))

# render.py's own names, set by use_render before any function here runs.
base: Any = None


def use_render(render: object) -> None:
    """Hands this part render.py's names (RenderError, the template and Compose helpers)."""
    global base
    base = render


def override_name(key: str) -> str:
    """The environment variable that overlays an OVERRIDABLE key (domains.app -> METRILARK_OVERRIDE__DOMAINS_APP)."""
    return OVERRIDE_PREFIX + base.variable_name(key).removeprefix("METRILARK_")


def with_overrides(values: Mapping[str, str], environ: Mapping[str, str], profile: str,
                   is_release: bool) -> dict[str, str]:
    """values with the real names of OVERRIDABLE from METRILARK_OVERRIDE__*.
    Only a release of the single profile takes them, and then every one but
    OPTIONAL_OVERRIDES: a CI check renders the placeholders reproducibly, and a
    release with a placeholder left would deploy an unusable host. A variable
    outside the list is refused always, so a typo never passes as a value
    silently unset."""
    known = {override_name(key): key for key in OVERRIDABLE}
    given = {name: value for name, value in environ.items() if name.startswith(OVERRIDE_PREFIX)}
    unknown = sorted(set(given) - set(known))
    if unknown:
        raise base.RenderError(f"{unknown}: not overridable; only {sorted(known)}")
    if given and (profile != SINGLE or not is_release):
        raise base.RenderError(f"{sorted(given)}: overrides apply only to `single --release`")
    if profile != SINGLE or not is_release:
        return dict(values)
    missing = sorted(name for name, key in known.items() if name not in given and key not in OPTIONAL_OVERRIDES)
    if missing:
        raise base.RenderError(f"--release of single needs {missing} (the GitHub Environment's variables)")
    result = dict(values)
    for name, key in known.items():
        value = given.get(name, "")
        if not value and key in OPTIONAL_OVERRIDES:
            result[key] = OPTIONAL_OVERRIDES[key]
            continue
        if not OVERRIDABLE[key].fullmatch(value) or any(mark in value for mark in PLACEHOLDER_MARKS):
            quoted = "the value" if key in UNQUOTED_OVERRIDES else repr(value)
            raise base.RenderError(f"{name}: {quoted} is not a valid {key}")
        result[key] = value
    for first, second in DISTINCT_OVERRIDES:
        if result[first] == result[second]:
            raise base.RenderError(f"{override_name(first)} and {override_name(second)} must name different hosts")
    return result


def with_registry_namespace(values: Mapping[str, str]) -> dict[str, str]:
    """The Metrilark images of the single host under single.registry_namespace, where the release pushes them."""
    namespace = values["single.registry_namespace"]
    return {**values, **{key: f"{namespace}/{values[key]}" for key in base.RELEASED_IMAGES}}


def check_size(size: str) -> None:
    """An unknown size fails before anything is rendered: no typo deploys the full host by accident."""
    if size not in SINGLE_SIZES:
        raise base.RenderError(f"--size {size!r} is not a size of the single profile ({', '.join(SINGLE_SIZES)}); "
                               "leave it out (HOST_SIZE empty) for the full host")


def size_overlay(size: str, root: Path) -> dict[str, str]:
    """The values infra/sizes/<size>/size.toml sets: only [memory] keys and the memory budget."""
    check_size(size)
    path = root / SIZES_DIR / size / SIZE_VALUES_FILE
    overlay = base.flatten(tomllib.loads(base.read_text(path)))
    foreign = sorted(key for key in overlay if not SIZE_KEY.fullmatch(key))
    if foreign:
        raise base.RenderError(f"{path}: {foreign} are not [memory] values or single.memory_budget_mib")
    return overlay


def with_size(values: Mapping[str, str], size: str, root: Path) -> dict[str, str]:
    """values with the size's overlay; each key it sets must already be a value of the profile."""
    overlay = size_overlay(size, root)
    unknown = sorted(set(overlay) - set(values))
    if unknown:
        raise base.RenderError(f"{SIZES_DIR}/{size}/{SIZE_VALUES_FILE}: {unknown} are no values of the profile")
    return {**values, **overlay}


def size_sources(size: str, root: Path) -> dict[str, tuple[str, Path]]:
    """Each file of infra/sizes/<size>/ but size.toml, by the node path it changes:
    ("replace", template) or ("fragment", text). A file for any other path fails."""
    base_dir = root / SIZES_DIR / size
    sources: dict[str, tuple[str, Path]] = {}
    for path in base.tree_files(base_dir):
        relative = path.relative_to(base_dir).as_posix()
        if relative == SIZE_VALUES_FILE:
            continue
        if relative.removesuffix(base.TEMPLATE_SUFFIX) in SIZE_REPLACED and relative.endswith(base.TEMPLATE_SUFFIX):
            sources[relative.removesuffix(base.TEMPLATE_SUFFIX)] = ("replace", path)
        elif relative.removesuffix(FRAGMENT_SUFFIX) in SIZE_FRAGMENTS and relative.endswith(FRAGMENT_SUFFIX):
            sources[relative.removesuffix(FRAGMENT_SUFFIX)] = ("fragment", path)
        else:
            raise base.RenderError(f"{SIZES_DIR}/{size}/{relative}: a size changes only "
                                   f"{list(SIZE_REPLACED)} (.tmpl) and {list(SIZE_FRAGMENTS)} ({FRAGMENT_SUFFIX})")
    return sources


def with_size_files(files: Mapping[str, str], size: str, root: Path, names: Mapping[str, str]) -> dict[str, str]:
    """The render with the size's files: a .tmpl replaces the rendered file, a
    fragment goes in just before its closing </clickhouse>."""
    check_size(size)
    result = dict(files)
    for relative, (kind, path) in sorted(size_sources(size, root).items()):
        target = f"{SINGLE}/{relative}"
        if target not in result:
            raise base.RenderError(f"{path}: the render has no {relative} to change")
        if kind == "replace":
            result[target] = base.render_template(path, names)
            continue
        text = result[target]
        if not text.endswith(CLICKHOUSE_CLOSE) or text.count(CLICKHOUSE_CLOSE) != 1:
            raise base.RenderError(f"{relative}: does not end in one {CLICKHOUSE_CLOSE.strip()} to put {path} before")
        fragment = base.read_text(path)
        if not fragment.endswith("\n") or CLICKHOUSE_CLOSE.strip() in fragment:
            raise base.RenderError(f"{path}: a fragment ends in a newline and never closes the document")
        result[target] = text.removesuffix(CLICKHOUSE_CLOSE) + fragment + CLICKHOUSE_CLOSE
    return result


def single_installimage_config(values: Mapping[str, str]) -> str:
    """host/installimage.conf of the single host (stage 6): no LUKS (no Tang,
    no dropbear on one node), /boot, then LVM with the journal's own XFS LV of
    host.journal_lv_size (ADR-0001 §2; host/single-bootstrap.sh reads its size
    here) and the root taking the rest, so no extents are left for snapshots."""
    disks = [disk.strip() for disk in values[f"nodes.{SINGLE_SELF}.disks"].split(",") if disk.strip()]
    if len(disks) != 1:
        raise base.RenderError(f"nodes.{SINGLE_SELF}.disks: the single host has one disk, not {disks}")
    return "\n".join([
        "# installimage of the single host (stage 6), run in the provider's rescue system by the bootstrap runbook.",
        f"DRIVE1 {disks[0]}",
        "SWRAID 0",
        "BOOTLOADER grub",
        f"HOSTNAME metrilark-{SINGLE}",
        "PART /boot ext4 1G",
        "PART lvm vg0 all",
        f"LV vg0 journal {values['journal.root']} xfs {values['host.journal_lv_size']}",
        "LV vg0 root / ext4 all",
        f"IMAGE {values['host.installimage_image']}",
    ]) + "\n"


def load_single_spec(root: Path, load: Callable[[str], object]) -> dict[str, list[dict]]:
    """The generation spec of SINGLE_SPEC, each entry well-formed and with a reason."""
    document = load(base.read_text(root / SINGLE_SPEC))
    if not isinstance(document, dict):
        raise base.RenderError(f"{SINGLE_SPEC}: a mapping")
    spec = {section: document.get(section) for section in SPEC_SECTIONS}
    for section, entries in spec.items():
        if not isinstance(entries, list):
            raise base.RenderError(f"{SINGLE_SPEC}: {section} must be a list")
        for index, entry in enumerate(entries):
            if not isinstance(entry, dict) or not str(entry.get("reason") or "").strip():
                raise base.RenderError(f"{SINGLE_SPEC}: {section}[{index}] needs a one-line reason")
    for index, entry in enumerate(spec["rewired"]):
        if frozenset(entry) not in REWIRE_KEYS or ("remove" in entry and entry["remove"] is not True):
            raise base.RenderError(f"{SINGLE_SPEC}: rewired[{index}] is service, path, from, reason and value "
                                   "or remove: true")
        if (entry["service"], entry["path"]) not in REWIRABLE:
            raise base.RenderError(f"{SINGLE_SPEC}: rewired[{index}] {entry['service']} {entry['path']} is not "
                                   "one of the rewirable fields (REWIRABLE)")
        if entry["path"] in REMOVE_ONLY and "remove" not in entry:
            raise base.RenderError(f"{SINGLE_SPEC}: rewired[{index}] {entry['service']} {entry['path']} may only "
                                   "be removed")
    return spec


def is_file_swap(old: str, new: str) -> bool:
    """Another file of the node directory at the same target and mode: a
    plain path below it, never one that climbs out with a .. segment
    (render_single then requires it to be a file of the render)."""
    source = new.partition(":")[0]
    return (old.startswith("./") and bool(SWAP_FILE.fullmatch(source)) and ".." not in source.split("/")
            and old.partition(":")[2] == new.partition(":")[2])


def swapped_files(spec: Mapping[str, list[dict]]) -> set[str]:
    """The ./ files the volumes rewires put in place of main.yml's."""
    return {str(new).partition(":")[0].removeprefix("./")
            for entry in spec["rewired"] if entry["path"] == VOLUMES
            for old, new in zip(entry["from"], entry["value"]) if new != old}


def check_volumes_rewire(where: str, before: object, after: object, extra: set[str]) -> None:
    """A volumes rewire keeps every mount of main.yml in place, swapping only
    a ./ file for another ./ file at the same target, and adds only mounts
    listed under extra_mounts: no host path (a socket, the root) slips in."""
    if not isinstance(before, list) or not isinstance(after, list):
        raise base.RenderError(f"{where}: volumes are lists")
    kept = [str(volume) for volume in after[:len(before)]]
    for old, new in zip((str(volume) for volume in before), kept):
        if new != old and not is_file_swap(old, new):
            raise base.RenderError(f"{where}: {old!r} may only become another ./ file at the same target, "
                                   f"not {new!r}")
    added = [str(volume) for volume in after[len(before):]]
    unlisted = [volume for volume in added if volume not in extra]
    if len(after) < len(before) or unlisted:
        raise base.RenderError(f"{where}: keeps main.yml's {len(before)} mounts and adds only extra_mounts, "
                               f"not {unlisted or 'fewer'}")


def rewire(service: Mapping[str, object], entry: Mapping[str, object],
           extra_mounts: set[str] | None = None) -> dict[str, object]:
    """A copy of the service with one field of the spec replaced or removed.
    The field must hold exactly `from`: a main.yml that changed under the spec
    fails here, so single never drifts from main without a look at the spec."""
    where = f"{SINGLE_SPEC}: {entry['service']} {entry['path']}"
    parts = str(entry["path"]).split(".")
    if parts[0] in NEVER_REWIRED:
        raise base.RenderError(f"{where}: {parts[0]} is hardening and is never rewired")
    if parts[0] == MEMORY_LIMIT and ("value" not in entry or len(parts) != 1
                                     or not MEMORY_VARIABLE.fullmatch(str(entry["value"]))):
        raise base.RenderError(f"{where}: mem_limit may only become another [memory] value")
    if parts == [VOLUMES]:
        if "value" not in entry:
            raise base.RenderError(f"{where}: volumes are never removed")
        check_volumes_rewire(where, entry["from"], entry["value"], extra_mounts or set())
    result = copy.deepcopy(dict(service))
    container: object = result
    for part in parts[:-1]:
        container = container.get(part) if isinstance(container, dict) else None
    if not isinstance(container, dict) or parts[-1] not in container:
        raise base.RenderError(f"{where}: no such field in {SINGLE_SOURCE_COMPOSE}")
    if container[parts[-1]] != entry["from"]:
        raise base.RenderError(f"{where}: {SINGLE_SOURCE_COMPOSE} has {container[parts[-1]]!r}, the spec expects "
                               f"{entry['from']!r}; update the spec")
    if "remove" in entry:
        del container[parts[-1]]
    else:
        container[parts[-1]] = copy.deepcopy(entry["value"])
    return result


def extra_mounts_of(spec: Mapping[str, list[dict]], service: str) -> set[str]:
    """The mounts the spec lets a volumes rewire of the service add: only a
    credential file of the host, read-only, where Compose puts file secrets."""
    mounts = set()
    for entry in spec.get("extra_mounts") or []:
        mount = str(entry.get("mount"))
        if not EXTRA_MOUNT.fullmatch(mount):
            raise base.RenderError(f"{SINGLE_SPEC}: extra_mounts {mount!r} is not "
                                   "/etc/metrilark/secrets/<name>:/run/secrets/<name>:ro")
        if entry.get("service") == service:
            mounts.add(mount)
    return mounts


def with_networks(document: Mapping[str, object], spec: Mapping[str, list[dict]]) -> dict[str, object]:
    """The top-level networks of the spec: each entry sets one field of one
    network (`path` and `value`, new to main.yml) or drops one that no
    service of the single host uses (`remove: true`)."""
    networks = copy.deepcopy(dict(document.get("networks") or {}))
    used = {name for service in (document.get("services") or {}).values() if isinstance(service, dict)
            for name in (service.get("networks") or {})}
    for entry in spec.get("networks") or []:
        name = entry.get("network")
        where = f"{SINGLE_SPEC}: networks {name!r}"
        if name not in networks:
            raise base.RenderError(f"{where} is no network of {SINGLE_SOURCE_COMPOSE}")
        if entry.get("remove") is True:
            if name not in NETWORK_REMOVABLE:
                raise base.RenderError(f"{where} may not be removed (NETWORK_REMOVABLE)")
            if name in used:
                raise base.RenderError(f"{where} is used by a service of the single host")
            del networks[name]
            continue
        if (name, entry.get("path")) not in NETWORK_FIELDS:
            raise base.RenderError(f"{where}: {entry.get('path')} is not a field the spec may add "
                                   "(NETWORK_FIELDS)")
        container: object = networks[name]
        parts = str(entry.get("path") or "").split(".")
        for part in parts[:-1]:
            container = container[part] if isinstance(container, dict) else container[int(part)]
        if not isinstance(container, dict) or parts[-1] in container:
            raise base.RenderError(f"{where}: {entry.get('path')} must be new to {SINGLE_SOURCE_COMPOSE}")
        container[parts[-1]] = copy.deepcopy(entry.get("value"))
    return {**document, "networks": networks}


def single_compose(document: Mapping[str, object], spec: Mapping[str, list[dict]]) -> dict[str, object]:
    """deploy/main.yml turned into the single host's Compose document by the spec."""
    services = dict(document.get("services") or {})
    for entry in spec["absent"]:
        if entry.get("service") not in services:
            raise base.RenderError(f"{SINGLE_SPEC}: absent {entry.get('service')!r} is no service of "
                                   f"{SINGLE_SOURCE_COMPOSE}")
        del services[entry["service"]]
    for entry in spec["rewired"]:
        if entry["service"] not in services:
            raise base.RenderError(f"{SINGLE_SPEC}: rewired {entry['service']!r} is no service of the single host")
        services[entry["service"]] = rewire(services[entry["service"]], entry,
                                            extra_mounts_of(spec, entry["service"]))
    for entry in spec["added"]:
        name, definition = entry.get("service"), entry.get("definition")
        if name in services or not isinstance(definition, dict):
            raise base.RenderError(f"{SINGLE_SPEC}: added {name!r} needs a definition and a name main.yml has not")
        services[name] = copy.deepcopy(definition)
    return with_networks({**document, "services": services}, spec)


def single_copies(root: Path) -> dict[str, str]:
    """Main's copied files under single/, then the single host's own (SINGLE_COPIED)."""
    copies = {f"{SINGLE}/{target.removeprefix('main/')}": source
              for target, source in base.COPIED.items() if target.startswith("main/")}
    for target, source in base.COPIED_TREES.items():
        if target.startswith("main/"):
            copies.update({f"{SINGLE}/{target.removeprefix('main/')}/{path.relative_to(root / source).as_posix()}":
                           str(path.relative_to(root)) for path in base.tree_files(root / source)})
    for target, source in SINGLE_COPIED.items():
        if (root / source).is_file():
            copies[target] = source
        elif (root / ESCROW_ARRIVES_WITH).is_file():
            raise base.RenderError(f"{source}: missing, and {ESCROW_ARRIVES_WITH} needs it in the bundle")
    return copies


def single_own_templates(root: Path) -> set[str]:
    """The files only the single host has: a swap may put one of these, and
    nothing of main's (logging.conf, a memory file) in place of main's file."""
    return set(base.templates_in((SINGLE,), root)) | set(SINGLE_EXTRA_TEMPLATES)


def single_templates(root: Path) -> dict[str, Path]:
    templates = base.templates_in(SINGLE_TEMPLATE_SCOPES, root)
    for relative, source in SINGLE_EXTRA_TEMPLATES.items():
        if relative in templates:
            raise base.RenderError(f"{relative}: both {templates[relative]} and {source} define it")
        templates[relative] = root / source
    return templates


def render_single(values: Mapping[str, str], root: Path, load: Callable[[str], object],
                  size: str = "") -> dict[str, str]:
    """Every rendered file of the single host, by its path under build/infra/single/;
    with a size, its database memory files (the values come sized from profile_values)."""
    spec = load_single_spec(root, load)
    names = base.variables(values)
    document = load(base.read_text(root / SINGLE_SOURCE_COMPOSE))
    if not isinstance(document, dict):
        raise base.RenderError(f"{SINGLE_SOURCE_COMPOSE}: a Compose file is a mapping")
    compose = base.interpolate_tree(single_compose(document, spec), names, f"{SINGLE}.yml")
    files = {f"{SINGLE}/compose.json": json.dumps(compose, indent=2, sort_keys=True) + "\n"}
    files[f"{SINGLE}/host/secret-owners"] = base.secret_owners(files[f"{SINGLE}/compose.json"], SINGLE)
    files[f"{SINGLE}/host/data-dirs"] = base.data_dirs(files[f"{SINGLE}/compose.json"], SINGLE)
    files[f"{SINGLE}/host/installimage.conf"] = single_installimage_config(values)
    own = base.node_variables(names, values, SINGLE_SELF)
    for relative, path in single_templates(root).items():
        files[f"{SINGLE}/{relative}"] = base.render_template(path, own)
    for target, source in single_copies(root).items():
        if target in files:
            raise base.RenderError(f"{target}: both a template and a copy of {source}")
        files[target] = base.read_text(root / source)
    for entry in spec["not_rendered"]:
        target = f"{SINGLE}/{entry.get('path')}"
        if target not in files:
            raise base.RenderError(f"{SINGLE_SPEC}: not_rendered {entry.get('path')!r} is no file of the render "
                                   "(stale entry)")
        del files[target]
    own = {path for path in single_own_templates(root) if f"{SINGLE}/{path}" in files}
    foreign = sorted(swapped_files(spec) - own)
    if foreign:
        raise base.RenderError(f"{SINGLE_SPEC}: a volumes swap names {foreign}, not a rendered file of the single "
                               "host's own (infra/templates/single/ or SINGLE_EXTRA_TEMPLATES)")
    if size:
        files = with_size_files(files, size, root, base.node_variables(names, values, SINGLE_SELF))
    files[f"{SINGLE}/compose.json"] = base.with_config_labels(files, SINGLE)
    return files
