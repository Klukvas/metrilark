#!/usr/bin/env python3
"""CI step infra-parity (4-09 S6; findings Q-24, S-16): staging is production
with other values, and only the values the allowlist names.

  0. layout: templates exist only for common/, main/ and secondary/, never per
     environment, and an environment directory holds no Compose file or
     template of its own (the AX42's robot-firewall.json is data, not config);
  1. allowlist: infra/parity-allowlist.yml is well-formed, every category is
     one of the card's closed list, every pattern matches a key;
  2. values: both values.toml have the same keys, and every key that the
     allowlist does not name has the same value;
  3. renders: both environments are rendered with every allowlisted value
     replaced by the token @<key>@; the two renders must be identical, file
     by file. So no template or Compose file can make the environments differ
     except through an allowlisted value.
  4. single (stage 6, pair production/single): every production key is in the
     single values.toml; a key only there is under [single] and listed
     single-only in infra/single-allowlist.yml; a shared key differs only where
     that file (domains, addresses, bucket-names) or the parity allowlist names
     it. Rendered canonically, the single host has main's files but the
     not_rendered ones plus its own (infra/templates/single/), each identical
     but the derived ones; its compose.json runs main's services but the absent
     ones, each main's outside the rewired fields.
  5. host-size (stage 6, п. 16): each size of the single profile
     (`infra/render.py single --size`) is listed in infra/single-allowlist.yml
     host_sizes and differs from the full single host only in smaller [memory]
     values and budget and in its database memory files, each setting no larger
     than the full host's (scripts/ci/infra_size_rules.py).

    python3 scripts/ci/infra_parity.py              (needs PyYAML: the CI venv)
"""

from __future__ import annotations

import difflib
import fnmatch
import importlib.util
import json
import re
import sys
from collections.abc import Callable, Mapping
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
ALLOWLIST = "infra/parity-allowlist.yml"
ENVIRONMENTS = ("staging", "production")
CATEGORIES = frozenset({"environment", "domains", "addresses", "sizes", "hsts", "age-recipients", "bucket-names"})
DIFF_LINES = 20


def load_render() -> ModuleType:
    # infra-secrets refuses binary files under infra/, so no __pycache__ there.
    sys.dont_write_bytecode = True
    name = "infra_render"
    spec = importlib.util.spec_from_file_location(name, ROOT / "infra/render.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def load_size_rules() -> ModuleType:
    """scripts/ci/infra_size_rules.py: the rules of category host-size, shared with infra-policy."""
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location("infra_size_rules", Path(__file__).with_name("infra_size_rules.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


SIZE = load_size_rules()


# single/ holds only the single host's own files (stage 6); infra-parity holds
# each of them to the pair production/single below.
TEMPLATE_SCOPES = frozenset({"common", "main", "secondary", "single"})
ENVIRONMENT_DATA = frozenset({"production/robot-firewall.json"})
CONFIG_SUFFIXES = (".yml", ".yaml", ".json", ".tmpl", ".env")


def check_layout(root: Path) -> list[str]:
    templates = root / "infra/templates"
    problems = [f"infra/templates/{path.name}: templates live only in {sorted(TEMPLATE_SCOPES)}"
                for path in (sorted(templates.iterdir()) if templates.is_dir() else [])
                if path.name not in TEMPLATE_SCOPES]
    for environment in (*ENVIRONMENTS, SINGLE):
        base = root / "infra/envs" / environment
        for path in sorted(base.rglob("*")) if base.is_dir() else []:
            relative = path.relative_to(root / "infra/envs").as_posix()
            if ".terraform" in path.parts or not path.is_file() or relative in ENVIRONMENT_DATA:
                continue
            if path.name.endswith(CONFIG_SUFFIXES):
                problems.append(f"infra/envs/{relative}: node configuration of one environment only; "
                                "put it in a shared template with a value")
    return problems


def matches(key: str, pattern: str) -> bool:
    """`*` is one dotted level, never several."""
    return len(key.split(".")) == len(pattern.split(".")) and all(
        fnmatch.fnmatchcase(part, wanted) for part, wanted in zip(key.split("."), pattern.split(".")))


def check_allowlist(allowlist: object, keys: set[str]) -> tuple[list[str], list[str]]:
    """Problems, and the valid patterns."""
    entries = allowlist.get("allow") if isinstance(allowlist, dict) else None
    if not isinstance(entries, list) or not entries:
        return [f"{ALLOWLIST}: needs a non-empty list under allow"], []
    problems, patterns = [], []
    for index, entry in enumerate(entries):
        where = f"{ALLOWLIST} entry {index}"
        if not isinstance(entry, dict) or set(entry) != {"key", "category", "reason"}:
            problems.append(f"{where}: exactly key, category and reason")
            continue
        if entry["category"] not in CATEGORIES:
            problems.append(f"{where}: category {entry['category']!r} is not one of {sorted(CATEGORIES)}")
            continue
        if not str(entry["reason"]).strip():
            problems.append(f"{where}: no reason")
            continue
        if not any(matches(key, entry["key"]) for key in keys):
            problems.append(f"{where}: {entry['key']!r} matches no key of values.toml (stale entry)")
            continue
        patterns.append(entry["key"])
    return problems, patterns


def allowed(key: str, patterns: list[str]) -> bool:
    return any(matches(key, pattern) for pattern in patterns)


def check_values(values: Mapping[str, Mapping[str, str]], patterns: list[str]) -> list[str]:
    staging, production = (values[environment] for environment in ENVIRONMENTS)
    problems = [f"values.toml: {key} only in {environment}"
                for environment, mine, other in (("staging", staging, production), ("production", production, staging))
                for key in sorted(set(mine) - set(other))]
    problems += [f"values.toml: {key} differs ({staging[key]!r} / {production[key]!r}) and is not allowlisted"
                 for key in sorted(set(staging) & set(production))
                 if staging[key] != production[key] and not allowed(key, patterns)]
    return problems


def canonical(values: Mapping[str, str], patterns: list[str]) -> dict[str, str]:
    return {key: f"@{key}@" if allowed(key, patterns) else value for key, value in values.items()}


def compare_renders(staging: Mapping[str, str], production: Mapping[str, str]) -> list[str]:
    problems = [f"render: {path} only in {environment}"
                for environment, mine, other in (("staging", staging, production), ("production", production, staging))
                for path in sorted(set(mine) - set(other))]
    for path in sorted(set(staging) & set(production)):
        if staging[path] != production[path]:
            diff = list(difflib.unified_diff(staging[path].splitlines(), production[path].splitlines(),
                                             f"staging/{path}", f"production/{path}", lineterm="", n=1))
            problems.append(f"render: {path} differs outside the allowlist:\n" + "\n".join(diff[:DIFF_LINES]))
    return problems


def run(root: Path = ROOT, load_yaml: Callable[[str], object] | None = None) -> list[str]:
    render = load_render()
    load = load_yaml or render.load_yaml
    values = {environment: render.load_values(environment, root) for environment in ENVIRONMENTS}
    keys = set(values["staging"]) | set(values["production"])
    problems, patterns = check_allowlist(load((root / ALLOWLIST).read_text()), keys)
    problems += check_layout(root)
    problems += check_values(values, patterns)
    if problems:
        return problems
    renders = {environment: render.render(canonical(values[environment], patterns), root, load)
               for environment in ENVIRONMENTS}
    return compare_renders(renders["staging"], renders["production"]) or run_single(root, load)


SINGLE = "single"
SINGLE_ALLOWLIST = "infra/single-allowlist.yml"
SINGLE_ONLY = "single-only"
# What a shared key of single may differ from production in: the owner's
# names and the server's devices, never a size, a protocol setting or a
# recipient. infra/parity-allowlist.yml does not apply to this pair: a key it
# lets staging change (memory, HSTS, recipients) stays production's here.
SINGLE_CATEGORIES = frozenset({"domains", "addresses", "bucket-names", "hardware"})
# The server's devices are its disks, nothing else: a size or a protocol
# setting filed under hardware is refused.
HARDWARE = "hardware"
HARDWARE_KEY = re.compile(r"nodes\.[a-z0-9_]+\.disks")
# Files of both renders that the single host derives differently, each checked
# elsewhere: compose.json against main's by compare_single_compose; installimage
# by infra-policy host-disks; secret-owners and data-dirs are computed from
# compose.json by render.py.
SINGLE_DERIVED = frozenset({"compose.json", "host/installimage.conf", "host/secret-owners", "host/data-dirs"})
# Compose keys the render writes from the files (config hashes), not from main.yml.
CONFIG_LABEL_PREFIX = "org.metrilark.config"


def check_single_allowlist(allowlist: object, single: Mapping[str, str]) -> tuple[list[str], list[str]]:
    """Problems, and the valid allow patterns of infra/single-allowlist.yml."""
    entries = allowlist.get("allow") if isinstance(allowlist, dict) else None
    if not isinstance(entries, list) or not entries:
        return [f"{SINGLE_ALLOWLIST}: needs a non-empty list under allow"], []
    problems, patterns = [], []
    for index, entry in enumerate(entries):
        where = f"{SINGLE_ALLOWLIST} allow {index}"
        if not isinstance(entry, dict) or set(entry) != {"key", "category", "reason"} or not str(entry["reason"]).strip():
            problems.append(f"{where}: exactly key, category and a reason")
        elif entry["category"] not in SINGLE_CATEGORIES | {SINGLE_ONLY}:
            problems.append(f"{where}: category {entry['category']!r} is not one of "
                            f"{sorted(SINGLE_CATEGORIES | {SINGLE_ONLY})}")
        elif entry["category"] == HARDWARE and not HARDWARE_KEY.fullmatch(str(entry["key"])):
            problems.append(f"{where}: {HARDWARE} is only nodes.<node>.disks, not {entry['key']!r}")
        elif (entry["category"] == SINGLE_ONLY) != str(entry["key"]).startswith(f"{SINGLE}."):
            problems.append(f"{where}: {SINGLE_ONLY} is exactly the keys under [{SINGLE}]")
        elif not any(matches(key, entry["key"]) for key in single):
            problems.append(f"{where}: {entry['key']!r} matches no key of the single values.toml (stale entry)")
        else:
            patterns.append(entry["key"])
    return problems, patterns


def check_single_values(production: Mapping[str, str], single: Mapping[str, str],
                        single_patterns: list[str]) -> list[str]:
    """Every production key is in single; a key only in single is a listed
    single-only one; a shared key differs only where the single allowlist names it."""
    problems = [f"single values.toml: {key} of production is missing" for key in sorted(set(production) - set(single))]
    problems += [f"single values.toml: {key} only in single and not a listed {SINGLE_ONLY} key"
                 for key in sorted(set(single) - set(production))
                 if not (key.startswith(f"{SINGLE}.") and allowed(key, single_patterns))]
    problems += [f"single values.toml: {key} differs from production ({production[key]!r} / {single[key]!r}) "
                 "and is not allowlisted" for key in sorted(set(production) & set(single))
                 if production[key] != single[key] and not allowed(key, single_patterns)]
    return problems


def without_rewired(services: Mapping[str, object], rewired: list[Mapping]) -> dict[str, object]:
    """The services with every rewired field and the config-hash labels taken out."""
    result = json.loads(json.dumps(services))
    for entry in rewired:
        container = result.get(entry["service"])
        parts = str(entry["path"]).split(".")
        for part in parts[:-1]:
            container = container.get(part) if isinstance(container, dict) else None
        if isinstance(container, dict):
            container.pop(parts[-1], None)
    for service in result.values():
        labels = service.get("labels") if isinstance(service, dict) else None
        if isinstance(labels, dict):
            service["labels"] = {key: value for key, value in labels.items()
                                 if not key.startswith(CONFIG_LABEL_PREFIX)}
            if not service["labels"]:
                del service["labels"]
    return result


def without_listed_networks(document: Mapping[str, object], spec: Mapping[str, list]) -> dict[str, object]:
    """The document but its services, with each network field of the spec
    (and each removed network) taken out."""
    result = json.loads(json.dumps({key: value for key, value in document.items() if key != "services"}))
    networks = result.get("networks") or {}
    for entry in spec.get("networks") or []:
        name = entry.get("network")
        if entry.get("remove") is True:
            networks.pop(name, None)
            continue
        container: object = networks.get(name)
        parts = str(entry.get("path") or "").split(".")
        for part in parts[:-1]:
            container = (container.get(part) if isinstance(container, dict)
                         else container[int(part)] if isinstance(container, list) and part.isdigit() else None)
        if isinstance(container, dict):
            container.pop(parts[-1], None)
    return result


def compare_top_level(main: Mapping[str, object], single: Mapping[str, object], spec: Mapping[str, list]) -> list[str]:
    """Networks, volumes and the project name are main's but the listed network fields."""
    mine, theirs = without_listed_networks(main, spec), without_listed_networks(single, spec)
    if mine == theirs:
        return []
    diff = list(difflib.unified_diff(json.dumps(mine, indent=1, sort_keys=True).splitlines(),
                                     json.dumps(theirs, indent=1, sort_keys=True).splitlines(),
                                     "production/main", "single", lineterm="", n=1))
    return [f"single compose.json: the top level differs from main outside {SINGLE_ALLOWLIST} networks:\n"
            + "\n".join(diff[:DIFF_LINES])]


def compare_single_compose(production: str, single: str, spec: Mapping[str, list]) -> list[str]:
    """Single runs main's services but the absent ones plus the added ones, and
    each is main's outside the rewired fields."""
    main_services = json.loads(production).get("services") or {}
    single_services = json.loads(single).get("services") or {}
    absent = {entry.get("service") for entry in spec.get("absent") or []}
    added = {entry.get("service") for entry in spec.get("added") or []}
    problems = [f"single compose.json: {name} of main is missing and not listed under absent"
                for name in sorted(set(main_services) - set(single_services) - absent)]
    problems += [f"single compose.json: {name} is not main's and not listed under added"
                 for name in sorted(set(single_services) - set(main_services) - added)]
    problems += compare_top_level(json.loads(production), json.loads(single), spec)
    rewired = list(spec.get("rewired") or [])
    main_rest, single_rest = without_rewired(main_services, rewired), without_rewired(single_services, rewired)
    for name in sorted(set(main_rest) & set(single_rest) - added):
        if main_rest[name] != single_rest[name]:
            diff = list(difflib.unified_diff(json.dumps(main_rest[name], indent=1, sort_keys=True).splitlines(),
                                             json.dumps(single_rest[name], indent=1, sort_keys=True).splitlines(),
                                             f"production/main {name}", f"single {name}", lineterm="", n=1))
            problems.append(f"single compose.json: {name} differs from main outside {SINGLE_ALLOWLIST}:\n"
                            + "\n".join(diff[:DIFF_LINES]))
    return problems


def single_own_files(render: ModuleType, root: Path) -> set[str]:
    """Files only the single host renders: its own templates and copies."""
    own = set(render.templates_in((SINGLE,), root)) if (root / "infra/templates" / SINGLE).is_dir() else set()
    own |= set(render.SINGLE_EXTRA_TEMPLATES)
    return own | {target.removeprefix(f"{SINGLE}/") for target in render.SINGLE_COPIED}


def compare_single_renders(production: Mapping[str, str], single: Mapping[str, str], spec: Mapping[str, list],
                           own: set[str]) -> list[str]:
    """Production's main node and the single host, both canonical: a file of
    one and not the other is listed (not_rendered, or single's own), and a
    shared file is identical but the derived ones."""
    main = {path.removeprefix("main/"): text for path, text in production.items() if path.startswith("main/")}
    mine = {path.removeprefix(f"{SINGLE}/"): text for path, text in single.items()}
    skipped = {str(entry.get("path")) for entry in spec.get("not_rendered") or []}
    problems = [f"single render: {path} of main is missing and not listed under not_rendered"
                for path in sorted(set(main) - set(mine) - skipped)]
    problems += [f"single render: {path} is neither main's nor the single host's own"
                 for path in sorted(set(mine) - set(main) - own)]
    problems += [f"single render: {path} is the single host's own and also main's" for path in sorted(own & set(main))]
    for path in sorted(set(main) & set(mine) - SINGLE_DERIVED):
        if main[path] != mine[path]:
            diff = list(difflib.unified_diff(main[path].splitlines(), mine[path].splitlines(),
                                             f"production/main/{path}", f"single/{path}", lineterm="", n=1))
            problems.append(f"single render: {path} differs from main outside the allowlists:\n"
                            + "\n".join(diff[:DIFF_LINES]))
    return problems + compare_single_compose(main["compose.json"], mine["compose.json"], spec)


def without_config_labels(compose: str) -> dict[str, object]:
    """A compose.json without the config-hash labels, which follow the mounted files."""
    document = json.loads(compose)
    return {**document, "services": without_rewired(document.get("services") or {}, [])}


def compare_sized_renders(full: Mapping[str, str], sized: Mapping[str, str], size: str) -> list[str]:
    """The single host at a size against the full one, both canonical: the same
    files, identical but compose.json's config-hash labels and the files of
    category host-size, each changed only as its rule allows."""
    where = f"single --size {size}"
    problems = [f"{where}: {path} only in {name}" for name, mine, other in (("the full host", full, sized),
                                                                             (f"size {size}", sized, full))
                for path in sorted(set(mine) - set(other))]
    for path in sorted(set(full) & set(sized)):
        relative = path.removeprefix(f"{SINGLE}/")
        if full[path] == sized[path]:
            continue
        if relative == "compose.json":
            if without_config_labels(full[path]) != without_config_labels(sized[path]):
                problems.append(f"{where}: compose.json differs from the full host's outside the [memory] values")
        elif relative in SIZE.PG_FILES:
            problems += SIZE.pg_file_problems(f"{where}: {relative}", full[path], sized[path])
        elif relative in SIZE.XML_SETTINGS:
            problems += SIZE.xml_fragment_problems(f"{where}: {relative}", relative, full, sized)
        else:
            diff = list(difflib.unified_diff(full[path].splitlines(), sized[path].splitlines(),
                                             f"single/{relative}", f"{where}/{relative}", lineterm="", n=1))
            problems.append(f"{where}: {relative} differs from the full host outside category {SIZE.HOST_SIZE}:\n"
                            + "\n".join(diff[:DIFF_LINES]))
    return problems


def run_host_sizes(render: ModuleType, root: Path, load: Callable[[str], object], allowlist: object,
                   single: Mapping[str, str], patterns: list[str]) -> list[str]:
    """Category host-size: every size of the single profile is listed with a
    reason, sets only smaller [memory] values and budget, and changes the
    render only in the database memory files, each no larger than the full host's."""
    problems = SIZE.allowlist_problems(allowlist, render.SINGLE_SIZES)
    problems += SIZE.size_folder_problems(root, render.SINGLE_SIZES)
    for size in render.SINGLE_SIZES:
        sized = render.with_size(single, size, root)
        found = SIZE.value_problems(single, sized, size)
        if found:
            problems += found
            continue
        compose = render.render(sized, root, load, profile=SINGLE, size=size)[f"{SINGLE}/compose.json"]
        problems += SIZE.budget_problems(f"single --size {size}", compose, sized[SIZE.BUDGET_KEY])
        keys = patterns + sorted(key for key in sized if sized[key] != single[key])
        problems += compare_sized_renders(render.render(canonical(single, keys), root, load, profile=SINGLE),
                                          render.render(canonical(sized, keys), root, load, profile=SINGLE,
                                                        size=size), size)
    return problems


def run_single(root: Path, load: Callable[[str], object]) -> list[str]:
    """Pair production/single (stage 6). A tree without the profile (the
    synthetic ones of the tests) has neither file; one without the other is a
    finding. infra-policy renders single unconditionally, so the repository
    cannot drop both unnoticed."""
    present = [path for path in (SINGLE_ALLOWLIST, f"infra/envs/{SINGLE}/values.toml") if (root / path).is_file()]
    if len(present) == 1:
        return [f"{present[0]}: the single profile needs both {SINGLE_ALLOWLIST} and infra/envs/{SINGLE}/values.toml"]
    if not present:
        return []
    render = load_render()
    production, single = render.load_values("production", root), render.load_values(SINGLE, root)
    allowlist = load((root / SINGLE_ALLOWLIST).read_text())
    problems, patterns = check_single_allowlist(allowlist, single)
    problems += check_single_values(production, single, patterns)
    if problems:
        return problems
    spec = render.load_single_spec(root, load)
    renders = (render.render(canonical(production, patterns), root, load),
               render.render(canonical(single, patterns), root, load, profile=SINGLE))
    # Both pairs report, so a red full pair does not hide a size's findings.
    problems = compare_single_renders(*renders, spec, single_own_files(render, root))
    return problems + run_host_sizes(render, root, load, allowlist, single, patterns)


def main() -> int:
    try:
        problems = run()
    except Exception as error:  # a render error is a finding, reported with its cause
        print(f"infra-parity: {type(error).__name__}: {error}", file=sys.stderr)
        return 1
    for problem in problems:
        print(f"infra-parity: {problem}", file=sys.stderr)
    if problems:
        return 1
    print("infra-parity: staging and production render identically outside the allowlist; "
          "the single host is production's main outside infra/single-allowlist.yml, and each host size "
          "the full single host outside category host-size")
    return 0


if __name__ == "__main__":
    sys.exit(main())
