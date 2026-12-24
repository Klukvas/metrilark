"""Host sizes of the single profile (stage 6, docs/plans/stage-6/single-host.md п. 16).

`infra/render.py single --size <size>` renders the single host for a smaller
server. Two checkers hold it, both with the rules of this module:

infra-parity, category host-size (a size against the full single host):
  - infra/single-allowlist.yml host_sizes lists exactly the render's sizes,
    each with category host-size and a reason, and infra/sizes/ holds a
    folder for each of them and nothing else;
  - the size changes only [memory] values and single.memory_budget_mib (KEY),
    each to at most the full host's value and at least 1/VALUE_FLOOR of it;
    the limits of the sized render sum to at most its budget;
  - the render differs only in compose.json's limits (and the config-hash
    labels that follow the files), in PG_FILES (the same settings, each at
    most the full host's) and in XML_SETTINGS (a fragment before the closing
    tag that holds only the paths to the listed settings, each leaf with
    replace="replace" and at most the full host's value; replace on no other
    element but XML_REPLACEABLE, which must then carry all its listed leaves).

infra-policy, rule database-memory (every single node, the full one too):
  - shared_buffers is at most the share of its container's limit production
    gives it (PG_SHARED_BUFFERS_SHARE), and shared_buffers plus
    maintenance_work_mem at most half the limit;
  - ClickHouse's max_server_memory_usage is at most 12/14 of its container
    limit, production's 12 GiB of 14g (CLICKHOUSE_CAP_SHARE);
  - query_ro's max_memory_usage_for_user is below the server cap and pinned
    (constraint min = max = the value), and one query's max_memory_usage is at
    most that;
  - at a size, every cache of CLICKHOUSE_CACHES is set explicitly (the server
    defaults are 5 GiB each) and together they take at most a quarter of the cap.
  The memory budget of a size is at most its RAM less RESERVED_MIB (memory-budget).
"""
from __future__ import annotations

import copy
import json
import re
import xml.etree.ElementTree as ElementTree
from collections.abc import Mapping
from pathlib import Path

HOST_SIZE = "host-size"
SECTION = "host_sizes"
SINGLE = "single"
# The server each size is for, MiB: its memory budget may be at most this less
# RESERVED_MIB (the kernel, dockerd, sshd and the page cache of the journal's fsync path).
SIZE_RAM_MIB: Mapping[str, int] = {"small": 16384}
RESERVED_MIB = 3072
# A size may lower a value to no less than a quarter of the full host's: a
# smaller one is a typo (`1m` for `1g`) rather than a smaller server.
VALUE_FLOOR = 4
BUDGET_KEY = "single.memory_budget_mib"
SIZES_DIR = "infra/sizes"
KEY = re.compile(r"memory\.(?:main|secondary)\.[a-z_]+|single\.memory_budget_mib")
MEMORY_SIZE = re.compile(r"^(?P<amount>[0-9]+)(?P<unit>[bkmg])$")
MEBIBYTES = {"b": 1 / (1 << 20), "k": 1 / 1024, "m": 1, "g": 1024}
PG_FILES = frozenset({"postgresql/control-memory.conf", "postgresql/journal-memory.conf"})
PG_SETTING = re.compile(r"^(?P<name>[a-z_]+)\s*=\s*(?P<amount>[0-9]+)(?P<unit>kB|MB|GB|TB)$")
PG_KILOBYTES = {"kB": 1, "MB": 1024, "GB": 1024 ** 2, "TB": 1024 ** 3}
CLOSE = "</clickhouse>\n"
REPLACE = {"replace": "replace"}
# The ClickHouse files a size may append to, in the order the server reads them
# (config.d/metrilark.xml, then config.d/zz-deployed.xml; users.xml, then users.d).
SERVER_CHAIN = ("clickhouse/server.xml", "clickhouse/config.d/deployed.xml")
USERS_CHAIN = ("clickhouse/users.xml", "clickhouse/users.d/deployed.xml")
QUERY_RO = "profiles/query_ro"
USER_CAP = f"{QUERY_RO}/max_memory_usage_for_user"
USER_CAP_MIN = f"{QUERY_RO}/constraints/max_memory_usage_for_user/min"
USER_CAP_MAX = f"{QUERY_RO}/constraints/max_memory_usage_for_user/max"
QUERY_CAP = f"{QUERY_RO}/max_memory_usage"
SERVER_CAP = "max_server_memory_usage"
# The server defaults where the full host sets nothing (ClickHouse 26.8,
# https://clickhouse.com/docs/reference/settings/server-settings/settings/
# mark-cache, index-mark, primary-index, query-condition): a size may only lower them.
CLICKHOUSE_CACHES: Mapping[str, int] = {
    "mark_cache_size": 5368709120,
    "index_mark_cache_size": 5368709120,
    "primary_index_cache_size": 5368709120,
    "query_condition_cache_size": 104857600,
}
# Each file a size may append to -> its settings (leaf paths) -> the default
# when the full host sets none (None: the full host must set it).
XML_SETTINGS: Mapping[str, Mapping[str, int | None]] = {
    "clickhouse/config.d/deployed.xml": {SERVER_CAP: None, **CLICKHOUSE_CACHES},
    "clickhouse/users.d/deployed.xml": {USER_CAP: None, USER_CAP_MIN: None, USER_CAP_MAX: None},
}
# The elements above a leaf that may carry replace="replace": the constraint of
# query_ro's per-user cap, whose min and max change together. Any other element
# above a leaf would replace (delete) the settings around it, such as query_ro's
# readonly, max_execution_time and max_rows_to_read.
XML_REPLACEABLE: Mapping[str, frozenset[str]] = {
    "clickhouse/config.d/deployed.xml": frozenset(),
    "clickhouse/users.d/deployed.xml": frozenset({f"{QUERY_RO}/constraints/max_memory_usage_for_user"}),
}
XML_CHAIN = {"clickhouse/config.d/deployed.xml": SERVER_CHAIN, "clickhouse/users.d/deployed.xml": USERS_CHAIN}
# Production's shares, as fractions of the container limit: control-pg 1GB of
# 4g, journal-pg-a 1GB of 3g, the standby 256MB of 1g; ClickHouse 12 GiB of 14g.
PG_SHARED_BUFFERS_SHARE: Mapping[str, tuple[int, int]] = {"control-pg": (1, 4), "journal-pg-a": (1, 3),
                                                          "journal-pg-b": (1, 4)}
PG_MEMORY_TARGET = "/etc/postgresql/memory.conf"
CLICKHOUSE_CAP_SHARE = (12, 14)
CACHES_SHARE_OF_CAP = 4
# ASCII digits only: str.isdigit() and int() also take fullwidth or superscript
# digits, which neither ClickHouse nor Compose reads as a number.
NUMBER = re.compile(r"[0-9]+")


def mebibytes(size: str) -> float | None:
    """A Compose memory size (`1536m`, `6g`) or a plain number of MiB, in MiB."""
    text = str(size).lower()  # no strip: Compose gets the value as written, spaces and all
    if NUMBER.fullmatch(text):
        return float(text)
    match = MEMORY_SIZE.fullmatch(text)
    return int(match["amount"]) * MEBIBYTES[match["unit"]] if match else None


def allowlist_problems(allowlist: object, sizes: tuple[str, ...]) -> list[str]:
    """host_sizes of infra/single-allowlist.yml: exactly the render's sizes, each once, category host-size."""
    entries = allowlist.get(SECTION) if isinstance(allowlist, dict) else None
    if not isinstance(entries, list):
        return [f"single-allowlist: {SECTION} must list the sizes of the single profile"]
    problems, listed = [], []
    for index, entry in enumerate(entries):
        if (not isinstance(entry, dict) or set(entry) != {"size", "category", "reason"}
                or entry["category"] != HOST_SIZE or not str(entry["reason"]).strip()):
            problems.append(f"single-allowlist: {SECTION}[{index}] is exactly size, category {HOST_SIZE} and a reason")
        else:
            listed.append(str(entry["size"]))
    if sorted(listed) != sorted(sizes) or len(set(listed)) != len(listed):
        problems.append(f"single-allowlist: {SECTION} lists {sorted(listed)}, the render has {sorted(sizes)}")
    return problems


def value_problems(full: Mapping[str, str], sized: Mapping[str, str], size: str) -> list[str]:
    """A size sets only [memory] values and the budget, each to at most the full host's."""
    where = f"single --size {size}"
    problems = [] if size in SIZE_RAM_MIB else [f"{where}: no server RAM in SIZE_RAM_MIB"]
    if set(full) != set(sized):
        problems.append(f"{where}: keys {sorted(set(full) ^ set(sized))} are not the full host's")
    for key in sorted(set(full) & set(sized)):
        if full[key] == sized[key]:
            continue
        if not KEY.fullmatch(key):
            problems.append(f"{where}: {key} differs from the full host outside category {HOST_SIZE}")
            continue
        mine, theirs = mebibytes(sized[key]), mebibytes(full[key])
        if mine is None or theirs is None or mine > theirs or mine * VALUE_FLOOR < theirs:
            problems.append(f"{where}: {key} {sized[key]!r} must be at most the full host's {full[key]!r} "
                            f"and at least 1/{VALUE_FLOOR} of it")
    return problems


def size_folder_problems(root: Path, sizes: tuple[str, ...]) -> list[str]:
    """infra/sizes/ holds a folder for each size the render knows and nothing else."""
    base = root / SIZES_DIR
    found = sorted(entry.name for entry in base.iterdir()) if base.is_dir() else []
    if found != sorted(sizes) or not all((base / name).is_dir() for name in found):
        return [f"{SIZES_DIR}: holds {found}, the render's sizes are {sorted(sizes)} (one folder each)"]
    return []


def budget_problems(where: str, compose: str, budget: str) -> list[str]:
    """The limits of the sized render sum to at most its budget."""
    limits = [mebibytes(service.get("mem_limit", "")) for service in json.loads(compose)["services"].values()]
    allowed = mebibytes(budget)
    if allowed is None or None in limits or sum(limits) > allowed:
        return [f"{where}: the limits sum to more than the budget {budget!r} MiB, or one is unreadable"]
    return []


def pg_settings(text: str) -> dict[str, int] | None:
    """`name = <n><kB|MB|GB|TB>` lines in kB; None when a line is anything else."""
    settings: dict[str, int] = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        match = PG_SETTING.match(line)
        if match is None or match["name"] in settings:
            return None
        settings[match["name"]] = int(match["amount"]) * PG_KILOBYTES[match["unit"]]
    return settings


def pg_file_problems(where: str, full: str, sized: str) -> list[str]:
    """The same settings as the full host's file, each at most its value."""
    mine, theirs = pg_settings(sized), pg_settings(full)
    if mine is None or theirs is None:
        return [f"{where}: only `name = <number><kB|MB|GB|TB>` lines, each once"]
    if set(mine) != set(theirs):
        return [f"{where}: sets {sorted(mine)}, the full host's file {sorted(theirs)}"]
    return [f"{where}: {name} must be at most the full host's" for name in sorted(mine) if mine[name] > theirs[name]]


def leaves(element: ElementTree.Element, prefix: str = "") -> list[tuple[str, ElementTree.Element]]:
    found = []
    for child in element:
        path = f"{prefix}{child.tag}"
        found += leaves(child, f"{path}/") if len(child) else [(path, child)]
    return found


def merge_into(base: ElementTree.Element, patch: ElementTree.Element) -> None:
    """ClickHouse's merge of a later file into a tree this function owns: an
    element with replace="replace" takes the place of its namesake, children
    and all; remove="remove" deletes it; otherwise the two merge, a leaf's text winning."""
    for child in patch:
        match = base.find(child.tag)
        if child.get("remove") == "remove":
            if match is not None:
                base.remove(match)
        elif match is None or child.get("replace") == "replace":
            fresh = copy.deepcopy(child)
            if match is None:
                base.append(fresh)
            else:
                base[list(base).index(match)] = fresh
        elif len(child):
            merge_into(match, child)
        else:
            match.text = child.text


def merged(texts: list[str]) -> ElementTree.Element:
    """The configuration the server ends up with from these files, in order."""
    tree = ElementTree.fromstring(texts[0])
    for text in texts[1:]:
        merge_into(tree, ElementTree.fromstring(text))
    return tree


def xml_value(texts: list[str], path: str) -> int | None:
    """The value ClickHouse ends up with for path after merging the files."""
    element = merged(texts).find(path) if texts else None
    text = (element.text or "").strip() if element is not None else ""
    return int(text) if NUMBER.fullmatch(text) else None


def fragment_of(full: str, sized: str) -> str | None:
    """What the size put just before the closing tag, or None if it changed anything else."""
    if not full.endswith(CLOSE) or not sized.endswith(CLOSE) or not sized.startswith(full.removesuffix(CLOSE)):
        return None
    return sized[len(full) - len(CLOSE):-len(CLOSE)]


def element_problems(where: str, path: str, element: ElementTree.Element, allowed: Mapping[str, object],
                     replaceable: frozenset[str]) -> list[str]:
    """One element of a fragment: a listed leaf with replace, or an element on the way to one."""
    is_leaf = not len(element)
    under = {leaf for leaf in allowed if leaf.startswith(f"{path}/")}
    problems = []
    if element.attrib not in ({}, REPLACE):
        problems.append(f"{where}: <{path}> carries {element.attrib}, only replace=\"replace\"")
    if (element.tail or "").strip() or (not is_leaf and (element.text or "").strip()):
        problems.append(f"{where}: <{path}> has text outside a setting")
    if is_leaf and (path not in allowed or element.attrib != REPLACE):
        problems.append(f"{where}: {path} is not a setting of category {HOST_SIZE} here, or lacks replace=\"replace\"")
    elif not is_leaf and not under:
        problems.append(f"{where}: <{path}> leads to no setting of category {HOST_SIZE}")
    elif not is_leaf and element.attrib == REPLACE:
        given = {inner for inner, _ in leaves(element, f"{path}/")}
        if path not in replaceable or given != under:
            problems.append(f"{where}: replace on <{path}> would drop the settings around it; it is allowed only "
                            f"on {sorted(replaceable)}, carrying all of {sorted(under)}")
    return problems


def fragment_settings(where: str, fragment: str, allowed: Mapping[str, object],
                      replaceable: frozenset[str] = frozenset()) -> tuple[dict[str, int], list[str]]:
    """The fragment's settings: nothing but the paths to the allowed leaves, each
    leaf once, an integer, with replace="replace"; replace above a leaf only on
    replaceable. No element path may appear twice: ClickHouse merges a second
    same-named sibling as a new element, not into the first, so a split
    <query_ro> or <profiles> could leave the old cap or constraint in force."""
    try:
        document = ElementTree.fromstring(f"<clickhouse>{fragment}</clickhouse>")
    except ElementTree.ParseError as error:
        return {}, [f"{where}: the fragment is not XML ({error})"]
    problems = [f"{where}: the fragment has text outside a setting"] if (document.text or "").strip() else []
    pending = [(child.tag, child) for child in document]
    seen: set[str] = set()
    while pending:
        path, element = pending.pop()
        if path in seen:
            problems.append(f"{where}: <{path}> appears more than once in the fragment")
        seen.add(path)
        problems += element_problems(where, path, element, allowed, replaceable)
        pending += [(f"{path}/{child.tag}", child) for child in element]
    settings: dict[str, int] = {}
    for path, element in leaves(document):
        text = (element.text or "").strip()
        if path in settings or not NUMBER.fullmatch(text):
            problems.append(f"{where}: {path} is a repeat or not an ASCII number")
        elif path in allowed:
            settings[path] = int(text)
    return settings, problems


def xml_fragment_problems(where: str, relative: str, full: Mapping[str, str], sized: Mapping[str, str]) -> list[str]:
    """The size appended only XML_SETTINGS of this file, each at most what the full host runs with."""
    fragment = fragment_of(full[f"{SINGLE}/{relative}"], sized[f"{SINGLE}/{relative}"])
    if fragment is None:
        return [f"{where}: changed other than by a fragment just before {CLOSE.strip()}"]
    allowed = XML_SETTINGS[relative]
    settings, problems = fragment_settings(where, fragment, allowed, XML_REPLACEABLE[relative])
    chain = [full[f"{SINGLE}/{path}"] for path in XML_CHAIN[relative]]
    for path, value in sorted(settings.items()):
        theirs = xml_value(chain, path)
        theirs = allowed[path] if theirs is None else theirs
        if theirs is None or not 0 < value <= theirs:
            problems.append(f"{where}: {path} {value} must be above 0 and at most the full host's {theirs}")
    return problems


def memory_mount(service: Mapping) -> str | None:
    """The node file a PostgreSQL service mounts as its memory settings."""
    for volume in service.get("volumes") or []:
        source, _, rest = str(volume).partition(":")
        if rest.partition(":")[0] == PG_MEMORY_TARGET and source.startswith("./"):
            return source.removeprefix("./")
    return None


def pg_memory_problems(label: str, services: Mapping[str, Mapping], files: Mapping[str, str]) -> list[str]:
    problems = []
    for name, (part, whole) in sorted(PG_SHARED_BUFFERS_SHARE.items()):
        service = services.get(name) or {}
        mounted, limit = memory_mount(service), mebibytes(service.get("mem_limit", ""))
        settings = pg_settings(files.get(mounted or "", "")) if mounted else None
        if limit is None or not settings or "shared_buffers" not in settings:
            problems.append(f"{label} {name}: no readable mem_limit or shared_buffers in its memory.conf")
            continue
        buffers, maintenance = settings["shared_buffers"] / 1024, settings.get("maintenance_work_mem", 0) / 1024
        if buffers * whole > limit * part:
            problems.append(f"{label} {name}: shared_buffers {buffers:.0f} MiB is over {part}/{whole} of its "
                            f"{limit:.0f} MiB limit (production's share)")
        if (buffers + maintenance) * 2 > limit:
            problems.append(f"{label} {name}: shared_buffers and maintenance_work_mem take over half of its "
                            f"{limit:.0f} MiB limit")
    return problems


def clickhouse_memory_problems(label: str, services: Mapping[str, Mapping], files: Mapping[str, str],
                               size: str) -> list[str]:
    try:
        server = [files[path] for path in SERVER_CHAIN]
        users = [files[path] for path in USERS_CHAIN]
        cap, user_cap = xml_value(server, SERVER_CAP), xml_value(users, USER_CAP)
        pinned = (xml_value(users, USER_CAP_MIN), xml_value(users, USER_CAP_MAX))
        query_cap = xml_value(users, QUERY_CAP)
        caches = {name: xml_value(server, name) for name in CLICKHOUSE_CACHES}
    except (KeyError, ElementTree.ParseError, ValueError) as error:
        return [f"{label} clickhouse: its server or users settings are unreadable ({type(error).__name__}: {error})"]
    limit = mebibytes((services.get("clickhouse") or {}).get("mem_limit", ""))
    if limit is None or not cap or not user_cap or not query_cap:
        return [f"{label} clickhouse: needs a mem_limit, {SERVER_CAP}, query_ro's {USER_CAP} and max_memory_usage"]
    part, whole = CLICKHOUSE_CAP_SHARE
    problems = []
    if cap / (1 << 20) * whole > limit * part:
        problems.append(f"{label} clickhouse: {SERVER_CAP} {cap} is over {part}/{whole} of its {limit:.0f} MiB limit")
    if not user_cap < cap or pinned != (user_cap, user_cap) or query_cap > user_cap:
        problems.append(f"{label} clickhouse: query_ro's max_memory_usage_for_user {user_cap} must be below the "
                        f"server's {cap}, pinned by its constraint (min, max {pinned}), and not below one query's "
                        f"max_memory_usage {query_cap}")
    if size:
        unset = sorted(name for name, value in caches.items() if value is None)
        if unset or sum(value or 0 for value in caches.values()) * CACHES_SHARE_OF_CAP > cap:
            problems.append(f"{label} clickhouse: a size sets every cache of {sorted(CLICKHOUSE_CACHES)} (unset: "
                            f"{unset}), together at most 1/{CACHES_SHARE_OF_CAP} of {SERVER_CAP}")
    return problems


def database_memory_problems(label: str, services: Mapping[str, Mapping], files: Mapping[str, str],
                             size: str) -> list[str]:
    """database-memory: the databases' own memory settings fit their containers' limits."""
    return pg_memory_problems(label, services, files) + clickhouse_memory_problems(label, services, files, size)


def memory_ceiling_mib(size: str) -> int | None:
    """The budget a size may have at most: its server's RAM less RESERVED_MIB; None for an unknown size."""
    return SIZE_RAM_MIB[size] - RESERVED_MIB if size in SIZE_RAM_MIB else None
