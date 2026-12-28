#!/usr/bin/env python3
"""Generate the stage 1 surface from OpenAPI, Rust routes and Next imports.

This intentionally parses only the repository's indentation-based OpenAPI subset.
It is not a general YAML parser: unknown/missing operation metadata fails closed.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import runpy
from pathlib import Path
from typing import Any
from urllib.parse import quote, unquote

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = Path(__file__).with_name("inventory.json")
METHODS = {"get", "post", "put", "patch", "delete", "head", "options"}
EVIDENCE_FILES = ("docs/contracts/api.openapi.yaml", "docs/backlog/README.md",
                  "crates/api/src/http.rs", "crates/api/src/tenancy/routes.rs",
                  "crates/api/src/reports/routes.rs", "crates/api/src/billing/routes.rs",
                  "crates/api/src/exports/routes.rs", "docs/adr/0003-dashboard-auth-sessions.md")
# Each chained operation table of all_operations() and the one file that defines it.
MOUNTED_TABLES = {"crate::tenancy::routes::TENANCY_OPERATIONS": "crates/api/src/tenancy/routes.rs",
                  "crate::tenancy::routes::INVITATION_TOKEN_OPERATIONS": "crates/api/src/tenancy/routes.rs",
                  "crate::tenancy::routes::ACCOUNT_OPERATIONS": "crates/api/src/tenancy/routes.rs",
                  "crate::reports::REPORT_OPERATIONS": "crates/api/src/reports/routes.rs",
                  "crate::billing::BILLING_OPERATIONS": "crates/api/src/billing/routes.rs",
                  "crate::exports::EXPORT_OPERATIONS": "crates/api/src/exports/routes.rs"}
Block = tuple[int, int, str, str]


def evidence_block(source: str, start: int, end: int, identity: str) -> Block:
    first = source.count("\n", 0, start) + 1
    last = source.count("\n", 0, end) + 1
    if end and source[end - 1] != "\n":
        last += 1
    return first, last, identity, source[start:end]


def openapi_blocks(source: str) -> list[Block]:
    blocks = []
    path = ""
    for match in re.finditer(r"(?m)^  (/[^:]+):$|^    (get|post|put|patch|delete|head|options):$", source):
        if match[1]:
            path = match[1]
            continue
        boundary = re.search(r"(?m)^(?:    \S|  \S|\S)", source[match.end() + 1:])
        end = match.end() + 1 + boundary.start() if boundary else len(source)
        fragment = source[match.start():end]
        names = re.findall(r"(?m)^      operationId: (.+)$", fragment)
        identities = ["operationId=" + name.strip("'\"") for name in names] or [f"operation={match[2].upper()} {path}"]
        blocks.extend(evidence_block(source, match.start(), end, identity) for identity in identities)
    schemas = re.search(r"(?m)^  schemas:\n", source)
    if schemas:
        matches = list(re.finditer(r"(?m)^    ([A-Za-z]\w*):$", source[schemas.end():]))
        for index, match in enumerate(matches):
            start = schemas.end() + match.start()
            end = schemas.end() + matches[index + 1].start() if index + 1 < len(matches) else len(source)
            blocks.append(evidence_block(source, start, end, "schema=" + match[1]))
    return blocks


def markdown_blocks(source: str, owners: bool) -> list[Block]:
    if owners:
        section = re.search(r"(?m)^## Операции API и тикеты\n(.*?)(?=^## |\Z)", source, re.S)
        if not section:
            raise ValueError("API ownership evidence section missing")
        blocks = []
        for match in re.finditer(r"(?m)^\|.*$", section[1]):
            names = re.findall(r"`([A-Za-z][A-Za-z0-9_]*)`", match[0])
            if names:
                start = section.start(1) + match.start()
                blocks.append(evidence_block(source, start, start + len(match[0]) + 1,
                                             "row=" + ",".join(sorted(names))))
        return blocks
    headings = list(re.finditer(r"(?m)^#{1,6} .+$", source))
    blocks = []
    for index, match in enumerate(headings):
        level = len(match[0].split(" ", 1)[0])
        following = next((heading.start() for heading in headings[index + 1:]
                          if len(heading[0].split(" ", 1)[0]) <= level), len(source))
        blocks.append(evidence_block(source, match.start(), following, "section=" + match[0]))
    return blocks


def evidence_index(root: Path = ROOT) -> dict[str, list[Block]]:
    result = {}
    for file in EVIDENCE_FILES:
        source = (root / file).read_text()
        if file.endswith(".yaml"):
            blocks = openapi_blocks(source)
        elif file.endswith(".md"):
            blocks = markdown_blocks(source, file.endswith("README.md"))
        else:
            blocks = rust_blocks(source)
        result[file] = blocks
    return result


def fragment_hash(fragment: str) -> str:
    normalized = fragment.strip("\n")
    return hashlib.sha256(normalized.encode()).hexdigest()[:16]


def stable_evidence(value: str, index: dict[str, list[Block]]) -> str:
    numeric = re.fullmatch(r"(.+):(\d+)", value)
    if not numeric:
        raise ValueError(f"unknown inventory evidence: {value}")
    file, line = numeric[1], int(numeric[2])
    matches = [block for block in index.get(file, []) if block[0] <= line < block[1]]
    # Nested ADR headings select the innermost section, retaining its full meaning.
    if file.endswith(".md") and matches:
        matches = [max(matches, key=lambda block: block[0])]
    elif file.endswith(".rs"):
        entries = [block for block in matches if block[2].startswith("operation=")]
        matches = entries or matches
    if len(matches) != 1:
        raise ValueError(f"inventory evidence has {len(matches)} source blocks: {value}")
    block = matches[0]
    anchor = f"{file}#{quote(block[2], safe='')}@sha256={fragment_hash(block[3])}"
    resolve_evidence(anchor, index=index)
    return anchor


def resolve_evidence(value: str, root: Path = ROOT,
                     index: dict[str, list[Block]] | None = None) -> tuple[str, int]:
    parsed = re.fullmatch(r"([^#]+)#([^@]+)@sha256=([0-9a-f]{16})", value)
    if not parsed:
        raise ValueError(f"unknown inventory evidence anchor: {value}")
    file, identity, expected = parsed[1], unquote(parsed[2]), parsed[3]
    blocks = evidence_index(root) if index is None else index
    matches = [block for block in blocks.get(file, []) if block[2] == identity]
    if len(matches) != 1:
        reason = "missing" if not matches else "ambiguous"
        raise ValueError(f"{reason} inventory evidence anchor ({len(matches)} locations): {value}")
    if fragment_hash(matches[0][3]) != expected:
        raise ValueError(f"meaning changed (hash mismatch) for inventory evidence anchor: {value}")
    return file, matches[0][0]


def inventory_evidence(data: Any, index: dict[str, list[Block]], convert: bool) -> Any:
    if isinstance(data, dict):
        result = {}
        for key, value in data.items():
            if isinstance(value, str) and key.endswith("evidence"):
                if convert:
                    value = stable_evidence(value, index)
                else:
                    resolve_evidence(value, index=index)
            else:
                value = inventory_evidence(value, index, convert)
            result[key] = value
        return result
    if isinstance(data, list):
        return [inventory_evidence(value, index, convert) for value in data]
    return data


def contract_operations(root: Path = ROOT) -> list[dict[str, Any]]:
    source = (root / "docs/contracts/api.openapi.yaml").read_text()
    operations: list[dict[str, Any]] = []
    path = ""
    current: dict[str, Any] | None = None
    in_paths = False
    in_responses = False
    for number, line in enumerate(source.splitlines(), 1):
        if line == "paths:":
            in_paths = True
            continue
        if in_paths and line and not line.startswith(" "):
            break
        if not in_paths:
            continue
        matched = re.fullmatch(r"  (/[^:]+):", line)
        if matched:
            path, current = matched[1], None
        matched = re.fullmatch(r"    (\w+):", line)
        if matched:
            in_responses = False
            current = None
            if matched[1] in METHODS:
                current = {"method": matched[1].upper(), "path": path,
                           "contract_evidence": f"docs/contracts/api.openapi.yaml:{number}",
                           "responses": [], "request_body": None}
                operations.append(current)
        if current is None:
            continue
        matched = re.fullmatch(r"      (operationId|x-required-role|x-status|x-csrf-exempt): (.+)", line)
        if matched:
            current[matched[1]] = matched[2].strip("'\"")
        if line == "      requestBody:":
            current["request_body"] = {"evidence": f"docs/contracts/api.openapi.yaml:{number}",
                                       "required": False, "media_types": [], "schemas": []}
        body = current["request_body"]
        if body is not None and not in_responses:
            if line == "        required: true":
                body["required"] = True
            media = re.fullmatch(r"          ([\w.+-]+/[\w.+-]+):", line)
            if media:
                body["media_types"].append(media[1])
            schema = re.search(r"\$ref: ['\"]([^'\"]+)", line)
            if schema:
                body["schemas"].append(schema[1])
        if line == "      responses:":
            in_responses = True
        elif re.match(r"      \S", line):
            in_responses = False
        matched = re.fullmatch(r"        ['\"]?([1-5][0-9]{2})['\"]?:.*", line)
        if matched and in_responses:
            current["responses"].append(int(matched[1]))
    for operation in operations:
        if not all(operation.get(key) for key in ("operationId", "x-required-role", "responses")):
            raise ValueError(f"incomplete OpenAPI operation: {operation}")
    return operations


def rust_entries(body: str) -> list[tuple[str, int]]:
    """Consume every top-level array entry; unknown Rust syntax fails closed."""
    entries = []
    depth = 0
    quoted = False
    escaped = False
    start = 0
    # Standalone comments are permitted, retaining positions for source evidence.
    body = re.sub(r"(?m)^[ \t]*//[^\n]*", lambda match: " " * len(match[0]), body)
    for index, char in enumerate(body):
        if quoted:
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif char == '"':
                quoted = False
            continue
        if char == '"':
            quoted = True
        elif char in "({[":
            depth += 1
        elif char in ")}]":
            depth -= 1
            if depth < 0:
                raise ValueError("unbalanced mounted array")
        elif char == "," and depth == 0:
            entry = body[start:index].strip()
            if entry:
                entries.append((entry, start + len(body[start:index]) - len(body[start:index].lstrip())))
            start = index + 1
    if quoted or depth:
        raise ValueError("unterminated mounted array entry")
    if body[start:].strip():
        entries.append((body[start:].strip(), start + len(body[start:]) - len(body[start:].lstrip())))
    return entries


def rust_blocks(source: str) -> list[Block]:
    blocks = []
    for array in re.finditer(r"pub const (\w+):\s*&\[Operation\]\s*=\s*&\[(.*?)\];", source, re.S):
        blocks.append(evidence_block(source, array.start(), array.end(), "const=" + array[1]))
        for entry, offset in rust_entries(array[2]):
            name = re.match(r'(?:op|post|anonymous)\(\s*"([^"\n]+)"|Operation\s*\{\s*name:\s*"([^"\n]+)"', entry)
            if not name:
                raise ValueError(f"unrecognized operation evidence entry in {array[1]}")
            start = array.start(2) + offset
            # rust_entries masks standalone comments; hash the original bytes.
            blocks.append(evidence_block(source, start, start + len(entry),
                                         "operation=" + (name[1] or name[2]).strip()))
    return blocks


def rust_code(source: str) -> str:
    """Mask comments/string literals, preserving positions and Rust trivia.

    Block comments nest in Rust. String contents (including https:// and raw
    strings) must never be interpreted as comments or executable registrations.
    """
    masked = list(source)
    index = 0
    while index < len(source):
        start = index
        if source.startswith("//", index):
            end = source.find("\n", index)
            index = len(source) if end < 0 else end
        elif source.startswith("/*", index):
            depth = 1
            index += 2
            while index < len(source) and depth:
                if source.startswith("/*", index):
                    depth += 1
                    index += 2
                elif source.startswith("*/", index):
                    depth -= 1
                    index += 2
                else:
                    index += 1
            if depth:
                raise ValueError("unterminated Rust block comment")
        else:
            raw = re.match(r'r(#+)?"', source[index:])
            if raw:
                terminator = '"' + (raw[1] or "")
                end = source.find(terminator, index + len(raw[0]))
                if end < 0:
                    raise ValueError("unterminated Rust raw string")
                index = end + len(terminator)
            elif source[index] == "'" and (character := re.match(r"'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])'", source[index:])):
                index += len(character[0])
            elif source[index] == '"':
                index += 1
                while index < len(source):
                    if source[index] == "\\":
                        index += 2
                    elif source[index] == '"':
                        index += 1
                        break
                    else:
                        index += 1
                else:
                    raise ValueError("unterminated Rust string")
            else:
                index += 1
                continue
        for position in range(start, index):
            if masked[position] != "\n":
                masked[position] = " "
    return "".join(masked)


def fixed_helpers(source: str) -> dict[str, str]:
    """Two-argument `const fn` builders whose method and verb are fixed in the body."""
    helpers = {}
    for match in re.finditer(
            r"const fn (\w+)\(\s*name: &'static str,\s*path: &'static str,?\s*\)\s*->\s*Operation\s*\{\s*"
            r"Operation\s*\{\s*name,\s*path,\s*method:\s*MethodFilter::(\w+),\s*verb:\s*\"(\w+)\",\s*"
            r"authenticated:\s*(?:true|false),?\s*\}\s*\}", source):
        if match[2] != match[3]:
            raise ValueError(f"method/verb disagreement: const fn {match[1]}")
        helpers[match[1]] = match[2]
    return helpers


def implemented_routes(root: Path = ROOT) -> list[dict[str, str]]:
    files = ["crates/api/src/http.rs", *sorted(set(MOUNTED_TABLES.values()))]
    routes: list[dict[str, str]] = []
    http = (root / files[0]).read_text()
    iterator = re.search(r"fn all_operations\(\).*?\{(.*?)\n\}", http, re.S)
    if not iterator:
        raise ValueError("all_operations iterator missing")
    chains = re.findall(r"\.chain\(([^)]+)\)", iterator[1])
    if sorted(chains) != sorted(MOUNTED_TABLES) or not re.search(r"OPERATIONS\s*\.iter\(\)", iterator[1]):
        raise ValueError("routing composition changed; update inventory route extraction")
    if not re.search(r"(?m)^pub use routes::REPORT_OPERATIONS;$", (root / "crates/api/src/reports/mod.rs").read_text()):
        raise ValueError("crate::reports::REPORT_OPERATIONS no longer re-exports reports/routes.rs")
    mount = re.search(r"for operation in all_operations\(\)\s*\{\s*registered = registered\.(?P<registration>route)\(operation\.path, on\(operation\.method, dispatch\)\);", http)
    if not mount:
        raise ValueError("router no longer mounts all_operations exactly")
    for file in files:
        source = (root / file).read_text()
        mounted = {"OPERATIONS"} if file == files[0] else \
            {chain.rsplit("::", 1)[1] for chain, defined in MOUNTED_TABLES.items() if defined == file}
        helpers = fixed_helpers(source)
        for table in sorted(mounted):
            array = re.search(r"pub const " + table + r":\s*&\[Operation\]\s*=\s*&\[(.*?)\];", source, re.S)
            if not array:
                raise ValueError(f"mounted operation table missing: {file}:{table}")
            for entry, offset in rust_entries(array[1]):
                literal = re.fullmatch(
                    r'Operation\s*\{\s*name:\s*"(\w+)",\s*path:\s*"([^"\n]+)",\s*method:\s*MethodFilter::(\w+),\s*verb:\s*"(\w+)",\s*authenticated:\s*(?:true|false),?\s*\}', entry)
                call = re.fullmatch(r'op\(\s*"(\w+)",\s*"([^"\n]+)",\s*MethodFilter::(\w+),\s*"(\w+)",?\s*\)', entry)
                fixed = re.fullmatch(r'(\w+)\(\s*"(\w+)",\s*"([^"\n]+)",?\s*\)', entry)
                if literal or call:
                    name, path, method, verb = (literal or call).groups()
                    if method != verb:
                        raise ValueError(f"method/verb disagreement: {name}")
                elif fixed and fixed[1] in helpers:
                    name, path, method = fixed[2], fixed[3], helpers[fixed[1]]
                else:
                    raise ValueError(f"unrecognized mounted entry in {file}:{table}")
                routes.append({"operationId": name, "path": path.removeprefix("/api"), "method": method,
                    "route_evidence": f"{file}:{source.count(chr(10), 0, array.start(1) + offset) + 1}"})
    # Deliberately conservative: any registration identifier outside the one
    # approved expression requires review, regardless of Rust call syntax. This
    # includes raw identifiers, UFCS, aliases, references and function pointers.
    identifiers = [(str(file.relative_to(root)), match.start())
                   for file in (root / "crates/api/src").rglob("*.rs")
                   for match in re.finditer(r"\b(?:route|route_service|nest|nest_service|merge)\b", rust_code(file.read_text()))]
    if identifiers != [(files[0], mount.start("registration"))]:
        raise ValueError("routes outside mounted operation table: unsupported registration identifier")
    return routes


def scope(operation: dict[str, Any]) -> str:
    ids = operation["path_ids"]
    for parameter, kind in [("key_id", "key"), ("invitation_id", "invite"),
                            ("user_id", "member"), ("environment", "env"),
                            ("project_id", "project"), ("org_id", "org")]:
        if parameter in ids:
            return kind
    return "public" if operation["required_role"] in ("anonymous", "provider", "ingest") else "session"


def operation_owners(root: Path, operation_ids: set[str]) -> dict[str, dict[str, str]]:
    """Use the first ticket in the normative API ownership table, without guesses."""
    owners: dict[str, dict[str, str]] = {}
    active = False
    for number, line in enumerate((root / "docs/backlog/README.md").read_text().splitlines(), 1):
        if line == "## Операции API и тикеты":
            active = True
            continue
        if active and line.startswith("## "):
            break
        if not active or not line.startswith("|") or line.startswith(("| Тег |", "| ---")):
            continue
        cells = line.split("|")
        if len(cells) != 5:
            raise ValueError(f"unrecognized API owner row: docs/backlog/README.md:{number}")
        names = re.findall(r"`([A-Za-z][A-Za-z0-9_]*)`", cells[2])
        ticket = re.search(r"\b[1-9]-[0-9]{2}\b", cells[3])
        if not names or not ticket:
            raise ValueError(f"incomplete API owner row: docs/backlog/README.md:{number}")
        for name in names:
            if name in owners:
                raise ValueError(f"duplicate API operation owner: {name}")
            owners[name] = {"owner_ticket": ticket[0], "owner_evidence": f"docs/backlog/README.md:{number}"}
    if set(owners) != operation_ids:
        raise ValueError(f"API ownership table mismatch: missing={sorted(operation_ids - set(owners))}, extra={sorted(set(owners) - operation_ids)}")
    return owners


def page_route(segments: tuple[str, ...]) -> str:
    """URL of an App Router directory: a route group, `(name)`, is no part of it.

    Slots, private and intercepting folders do not map to a URL one to one;
    none is in use, so one of them needs a rule here first.
    """
    visible = [segment for segment in segments if not re.fullmatch(r"\([^()]+\)", segment)]
    unsupported = [segment for segment in visible if segment.startswith(("(", "@", "_"))]
    if unsupported:
        raise ValueError(f"unsupported Next route segment: {unsupported[0]} in {'/'.join(segments)}")
    return "/" + "/".join(visible)


def page_operations(root: Path, operations: list[dict[str, Any]]) -> list[dict[str, Any]]:
    app = root / "frontend/src/app"
    reads = {op["path"]: op["operationId"] for op in operations if op["method"] == "GET"}

    def reachable(file: Path, seen: frozenset[Path]) -> tuple[set[str], set[str]]:
        if file in seen:
            return set(), set()
        text = file.read_text()
        found = {reads[path] for path in re.findall(r'\.GET\(\s*["\']([^"\']+)', text) if path in reads}
        evidence = {str(file.relative_to(root))} if found else set()
        for imported in re.findall(r'(?:from\s+|import\s*)["\']([^"\']+)', text):
            base = root / "frontend/src" / imported[2:] if imported.startswith("@/") else file.parent / imported
            if not imported.startswith(("@/", ".")):
                continue
            target = next((p for p in (base.with_suffix(".tsx"), base.with_suffix(".ts"), base / "index.tsx", base / "index.ts") if p.is_file()), None)
            if target and not target.name.endswith(".gen.ts"):
                nested, sources = reachable(target, seen | {file})
                found |= nested
                evidence |= sources
        return found, evidence

    pages = []
    for file in sorted(app.rglob("page.tsx")):
        found, evidence = reachable(file, frozenset())
        for parent in [file.parent, *file.parents]:
            if parent == app.parent:
                break
            layout = parent / "layout.tsx"
            if layout.is_file():
                nested, sources = reachable(layout, frozenset())
                found |= nested
                evidence |= sources
        route, source = page_route(file.parent.relative_to(app).parts), str(file.relative_to(root))
        # Groups let two files claim one URL; Next refuses it only at build time.
        claimed = next((page["source"] for page in pages if page["path"] == route), None)
        if claimed:
            raise ValueError(f"two Next pages for {route}: {claimed}, {source}")
        pages.append({"path": route, "source": source,
                      "session_boundary": True, "read_operations": sorted(found), "read_evidence": sorted(evidence),
                      "fragment_token": route.rsplit("/", 1)[1] in {"invite", "recover", "confirm-email", "confirm-email-change"}})
    return pages


def generate(root: Path = ROOT) -> dict[str, Any]:
    contract = contract_operations(root)
    owners = operation_owners(root, {op["operationId"] for op in contract})
    routes = implemented_routes(root)
    lookup = {(op["method"], op["path"]): op for op in contract}
    if len(lookup) != len(contract) or len({r["operationId"] for r in routes}) != len(routes):
        raise ValueError("duplicate contract or route operation")
    for route in routes:
        op = lookup.get((route["method"], route["path"]))
        if not op or op["operationId"] != route["operationId"]:
            raise ValueError(f"implemented route outside OpenAPI: {route}")
    route_by_id = {r["operationId"]: r for r in routes}
    result = []
    for op in contract:
        route = route_by_id.get(op["operationId"])
        item = {"operationId": op["operationId"], "method": op["method"], "path": op["path"],
                "required_role": op["x-required-role"], "path_ids": re.findall(r"\{([^}]+)\}", op["path"]),
                "implemented": route is not None, "route_evidence": route["route_evidence"] if route else None,
                "contract_evidence": op["contract_evidence"], "responses": op["responses"],
                "request_body": op["request_body"],
                "csrf": "safe-read" if op["method"] in ("GET", "HEAD", "OPTIONS") else
                "billing-webhook-exempt" if op.get("x-csrf-exempt") == "true" else
                "ingest-host" if op["operationId"] == "ingestEvents" else "origin-and-token"}
        item["scope"] = scope(item)
        if item["request_body"] is not None:
            limits = runpy.run_path(str(Path(__file__).with_name("request_bodies.py")))
            item["request_body"] = {**item["request_body"], **limits["classification"](op["operationId"], root)}
        item.update(owners[op["operationId"]])
        result.append(item)
    exemptions = [op["operationId"] for op in result if op["csrf"] == "billing-webhook-exempt"]
    if exemptions != ["receiveBillingWebhook"]:
        raise ValueError(f"CSRF exemption inventory changed: {exemptions}")
    scenarios = runpy.run_path(str(Path(__file__).with_name("scenarios.py")))["coverage"]({"operations": result})
    result = [{**op, "scenarios": scenarios.get(op["operationId"], [])} for op in result]
    features = runpy.run_path(str(Path(__file__).with_name("feature_inventory.py")))["generate"](root)
    data = {"version": 2, "operations": result, "features": features, "pages": page_operations(root, result),
            "deferred": [{"operationId": "ingestEvents", "reason": "410/401 ingestion runtime belongs to 2-02", "backlog": "docs/backlog/stage-2.md#2-02-ingestion-api"}]}
    return inventory_evidence(data, evidence_index(root), convert=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    try:
        if args.check and OUTPUT.is_file():
            inventory_evidence(json.loads(OUTPUT.read_text()), evidence_index(), convert=False)
        body = json.dumps(generate(), ensure_ascii=False, indent=2) + "\n"
    except ValueError as error:
        print(f"inventory check failed: {error}")
        return 1
    if args.check:
        if not OUTPUT.is_file() or OUTPUT.read_text() != body:
            print("inventory mismatch: regenerate with python3 -I tests/stage1_gate/inventory.py")
            return 1
    else:
        OUTPUT.write_text(body)
    data = json.loads(body)
    print(f"inventory {'checked' if args.check else 'generated'}: {len(data['operations'])} contract operations, "
          f"{sum(op['implemented'] for op in data['operations'])} implemented, {len(data['pages'])} Next pages")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
