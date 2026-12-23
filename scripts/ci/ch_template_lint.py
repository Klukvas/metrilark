#!/usr/bin/env python3
"""ClickHouse queries take values only as server-side parameters `{name:Type}`
(ADR-0006 п. 11, privacy.md «ClickHouse»).

The clickhouse crate's `.bind()` and `?` placeholders substitute values on the
client: the value becomes part of the query text. Rules, for Rust files that
mention ClickHouse and for query templates (*.ch.sql):

* the argument of `.query(` is static text: a string literal, `include_str!`,
  or a SCREAMING_CASE constant (an allowlist, so `let sql = format!(…)` followed
  by `.query(&sql)` fails as well as `format!` written inline, on any line);
* no `.bind(` in such a file (sqlx `.bind()` for PostgreSQL is a real
  server-side parameter: files that never mention ClickHouse are not checked);
* no single-quoted SQL literal in query text, inline or in a template: values
  come from parameters, and a literal from a request is what masking would
  have to catch. A static literal that must stay is marked on its line with
  `ch-lint: allow-literal` and a reason;
* no `?` placeholder in a template;
* tenant scope (SEC-13, a second barrier next to the server-side parameter):
  every SELECT that reads a table (FROM / JOIN, `system.*` excluded) must
  carry a project predicate in its own WHERE / PREWHERE: `project_id = {p:T}`,
  `project_id IN {p:T}` or `(…, project_id, …) IN {p:T}`, joined by AND (a
  top-level OR is refused). It is checked per SELECT scope: the outer query
  and each subquery, CTE and UNION / EXCEPT / INTERSECT branch need their own
  predicate. Reads are `FROM` / `JOIN` of a table (also `{t:Identifier}` and
  quoted names) and of the table functions merge, remote, cluster, url, file,
  s3 and the like. A JOIN of a table, a comma join and a column alias
  `AS project_id` (it shadows the column in WHERE) are refused. A query that
  is not scoped by project on purpose carries `ch-lint: allow-no-project:
  <reason>`; one scoped by organization carries `ch-lint: allow-org-scope:
  <reason>` and then needs `organization_id = {p:T}` in every read branch. The
  marker is a SQL comment in a template, or a Rust comment up to three lines
  above the one `.query(` it covers (markers inside string literals do not
  count). The reason is mandatory, every allowed query is printed, and a
  marker on a query that needs none is refused. Not checked: that the bound
  value is the caller's project, SQL text that is not a literal or
  `include_str!` (a `const &str`, built strings), HAVING.

Rules match the whole file text, so rustfmt's line breaks do not hide a call.
Control snippets for each rule must be rejected, or the lint fails.

Usage: python3 -I scripts/ci/ch_template_lint.py crates
"""
from __future__ import annotations

import re
import sys
from collections.abc import Iterator
from pathlib import Path

MENTIONS_CLICKHOUSE = re.compile(r"clickhouse", re.IGNORECASE)
QUERY_CALL = re.compile(r"\.query\s*\(\s*")
CONST_ARGUMENT = re.compile(r"&?\s*(?:[A-Za-z_][A-Za-z0-9_]*::)*[A-Z][A-Z0-9_]*\s*[,)]")
INCLUDE_ARGUMENT = re.compile(r'include_str!\s*\(\s*"[^"]*"\s*\)\s*[,)]')
ARGUMENT_END = re.compile(r"\s*[,)]")
STRING_ARGUMENT = re.compile(r'(?:r(#*)"(?P<raw>.*?)"\1|"(?P<plain>(?:[^"\\]|\\.)*)")', re.DOTALL)
BIND = re.compile(r"\.bind\s*\(")
SQL_LITERAL = re.compile(r"'(?:[^'\\]|\\.)*'")
PLACEHOLDER = re.compile(r"(?<![\w'\"])\?(?![\w'\"])")
ALLOW_LITERAL = "ch-lint: allow-literal"
RUST_COMMENT = re.compile(r"//[^\n]*")
RUST_RAW_STRING_START = re.compile(r'r(#*)"')
SQL_COMMENT = re.compile(r"--[^\n]*")

# Tenant scope (SEC-13). Text is masked to the same length, so offsets stay valid.
ALLOW_MARKER = re.compile(
    r"ch-lint:\s*(?P<kind>allow-no-project|allow-org-scope)\b[ \t]*:?[ \t]*(?P<reason>[^\n]*)"
)
MIN_REASON_LENGTH = 8
MARKER_REACH_LINES = 3
SQL_ANY_COMMENT = re.compile(r"--[^\n]*|/\*.*?\*/", re.DOTALL)
PARAMETER = re.compile(r"\{\w+:[^{}]*\}")
TABLE_PARAMETER = "tbl_param"
PROJECT_COLUMN = r"(?:\w+\.)?project_id"
PROJECT_TUPLE = re.compile(
    r"\(\s*(?:[\w.]+\s*,\s*)*" + PROJECT_COLUMN + r"\s*(?:,\s*[\w.]+\s*)*\)\s*IN\s*@P\s*", re.IGNORECASE
)
PROJECT_COMPARE = re.compile(r"\b" + PROJECT_COLUMN + r"\s*(?:=|IN\b)\s*@P\s*", re.IGNORECASE)
ORGANIZATION_COMPARE = re.compile(r"\b(?:\w+\.)?organization_id\s*(?:=|IN\b)\s*@P\s*", re.IGNORECASE)
PROJECT_TOKEN = "PROJECT_OK"
ORGANIZATION_TOKEN = "ORGANIZATION_OK"
# Scope kind -> (predicate token, column, how the problem message names the predicate).
SCOPES = {
    "project": (PROJECT_TOKEN, "project_id", "project predicate (project_id = {name:Type})"),
    "organization": (ORGANIZATION_TOKEN, "organization_id", "organization predicate (organization_id = {name:Type})"),
}
SET_OPERATOR = re.compile(r"\b(?:UNION(?:\s+(?:ALL|DISTINCT))?|EXCEPT|INTERSECT)\b", re.IGNORECASE)
TABLE_NAME = r"[A-Za-z_][\w.]*|`[^`]+`|\"[^\"]+\""
TABLE_READ = re.compile(rf"\b(?P<keyword>FROM|JOIN)\s+(?P<table>{TABLE_NAME})(?![\w.])(?!\s*\()", re.IGNORECASE)
READING_FUNCTIONS = (
    "merge|remote|remoteSecure|cluster|clusterAllReplicas|url|file|s3|mysql|postgresql|hdfs|iceberg|deltaLake"
)
FUNCTION_READ = re.compile(rf"\b(?P<keyword>FROM|JOIN)\s+(?P<table>{READING_FUNCTIONS})\s*\(", re.IGNORECASE)
CONDITION_START = re.compile(r"\b(?:PRE)?WHERE\b", re.IGNORECASE)
CLAUSE_END = re.compile(r"\b(?:GROUP\s+BY|ORDER\s+BY|HAVING|LIMIT|SETTINGS|WINDOW|QUALIFY|FORMAT)\b", re.IGNORECASE)
TOP_LEVEL_OR = re.compile(r"\bOR\b", re.IGNORECASE)

CONTROLS = (
    ("rust", 'use clickhouse::Client;\nclient.query("SELECT ?").bind(user_input)'),
    ("rust", 'use clickhouse::Client;\nclient\n    .query(\n        &format!("SELECT {}", v),\n    )'),
    ("rust", 'use clickhouse::Client;\nlet sql = format!("SELECT {v}");\nclient.query(&sql)'),
    ("rust", 'use clickhouse::Client;\nlet mut sql = String::new();\nsql.push_str(v);\nclient.query(sql.as_str())'),
    ("rust", "use clickhouse::Client;\nclient.query(\"SELECT count() FROM raw WHERE name = 'pageview'\")"),
    ("rust", 'use clickhouse::Client;\nclient.query("SELECT ".to_owned() + &user)'),
    ("rust", 'use clickhouse::Client;\nclient.query("SELECT {x}".replace("{x}", v))'),
    ("template", "SELECT count() FROM raw WHERE project = ?"),
    ("template", "SELECT count() FROM raw WHERE name = 'pageview'"),
    # Tenant scope: no predicate at all.
    ("template", "SELECT count() FROM events_raw WHERE name = {name:String}"),
    ("template", "SELECT count() FROM events_raw"),
    # The predicate only in the outer query; the subquery reads the table unfiltered.
    ("template", "SELECT count() FROM (SELECT project_id FROM events_raw) WHERE project_id = {project:UUID}"),
    # The predicate only in the subquery; the outer read is unfiltered.
    ("template", "SELECT n FROM agg_day WHERE n IN (SELECT n FROM agg_day WHERE project_id = {project:UUID})"),
    ("template", "WITH ids AS (SELECT project_id FROM agg_day) SELECT count() FROM events_raw WHERE project_id = {project:UUID}"),
    # A UNION branch without it; the predicate only in the select list or under NOT or OR.
    ("template", "SELECT 1 FROM a WHERE project_id = {project:UUID} UNION ALL SELECT 1 FROM b WHERE x = {x:UInt8}"),
    ("template", "SELECT project_id = {project:UUID} AS own FROM events_raw WHERE x = {x:UInt8}"),
    ("template", "SELECT 1 FROM events_raw WHERE NOT project_id = {project:UUID}"),
    ("template", "SELECT 1 FROM events_raw WHERE project_id = {project:UUID} OR x = {x:UInt8}"),
    ("template", "SELECT 1 FROM events_raw WHERE project = {project:UUID}"),
    # JOIN of a table and a comma join: the joined table has no predicate of its own.
    ("template", "SELECT 1 FROM events_raw AS a JOIN agg_day AS b ON a.x = b.x WHERE a.project_id = {project:UUID}"),
    ("template", "SELECT 1 FROM events_raw AS a, agg_day AS b WHERE a.project_id = {project:UUID}"),
    # An allow-comment needs a reason, and must not sit on a query that needs none.
    ("template", "-- ch-lint: allow-no-project\nSELECT 1 FROM events_raw"),
    ("template", "-- ch-lint: allow-no-project: short\nSELECT 1 FROM events_raw"),
    ("template", "-- ch-lint: allow-no-project: scoped anyway, remove\nSELECT 1 FROM events_raw WHERE project_id = {p:UUID}"),
    ("template", "-- ch-lint: allow-no-project: no table is read here\nSELECT 1"),
    ("rust", 'use clickhouse::Client;\nclient.query("SELECT 1 FROM events_raw WHERE x = {x:UInt8}")'),
    ("rust", 'use clickhouse::Client;\n// ch-lint: allow-no-project\nclient.query("SELECT 1 FROM events_raw")'),
    ("template", "SELECT 1 FROM events_raw WHERE (project_id = {project:UUID}"),
    # A table named by a parameter, and quoted names, are reads too.
    ("template", "SELECT count() FROM {table:Identifier} WHERE x = {x:UInt8}"),
    ("template", "SELECT count() FROM {table:Identifier}"),
    ("template", "SELECT 1 FROM `events_raw` WHERE x = {x:UInt8}"),
    ("template", 'SELECT 1 FROM "events_raw" WHERE x = {x:UInt8}'),
    # EXCEPT and INTERSECT start a new branch like UNION.
    ("template", "SELECT x FROM a WHERE project_id = {project:UUID} EXCEPT SELECT x FROM b"),
    ("template", "SELECT x FROM a WHERE project_id = {project:UUID} INTERSECT SELECT x FROM b WHERE y = {y:UInt8}"),
    # An alias named like the column wins over the column in WHERE.
    ("template", "SELECT {project:UUID} AS project_id FROM events_raw WHERE project_id = {project:UUID}"),
    # Table functions that read other tables.
    ("template", "SELECT 1 FROM merge(currentDatabase(), {re:String})"),
    ("template", "SELECT 1 FROM remote({host:String}, {db:String}, {table:String}) WHERE x = {x:UInt8}"),
    # An organization marker needs the organization predicate in every read branch.
    ("template", "-- ch-lint: allow-org-scope: billing by organization\nSELECT 1 FROM events_raw WHERE x = {x:UInt8}"),
    (
        "template",
        "-- ch-lint: allow-org-scope: billing by organization\n"
        "SELECT 1 FROM a WHERE organization_id = {organization:UUID} UNION ALL SELECT 1 FROM b WHERE x = {x:UInt8}",
    ),
    ("template", "-- ch-lint: allow-org-scope\nSELECT 1 FROM events_raw WHERE organization_id = {organization:UUID}"),
    (
        "template",
        "-- ch-lint: allow-org-scope: scoped by project anyway\nSELECT 1 FROM events_raw WHERE project_id = {project:UUID}",
    ),
    # One Rust marker covers one `.query(`, and only a real comment counts.
    (
        "rust",
        "use clickhouse::Client;\n// ch-lint: allow-no-project: operator reads every tenant\n"
        'client.query("SELECT 1 FROM events_raw");\nclient.query("SELECT 2 FROM agg_day");',
    ),
    (
        "rust",
        'use clickhouse::Client;\nlet note = "// ch-lint: allow-no-project: marker text inside a string";\n'
        'client.query("SELECT 1 FROM events_raw");',
    ),
    (
        "rust",
        'use clickhouse::Client;\nclient.query("SELECT 1 FROM events_raw -- ch-lint: allow-no-project: marker in the query");',
    ),
    ("rust", "use clickhouse::Client;\n// ch-lint: allow-no-project: marker with no query below it\nlet x = 1;"),
)
CLEAN_CONTROLS = (
    (
        "rust",
        'use clickhouse::Client;\nconst TOTAL: &str = include_str!("total.ch.sql");\n'
        'client.query("SELECT count() FROM raw WHERE project_id = {project:UUID}").param("project", id);\n'
        "client.query(TOTAL).param(\"p\", p);",
    ),
    ("template", "SELECT count() FROM events_raw FINAL PREWHERE project_id = {project:UUID} WHERE x = {x:UInt8} ORDER BY x"),
    ("template", "SELECT 1 FROM agg_day WHERE (project_id, environment_id) IN {scopes:Array(Tuple(UUID, UUID))} AND d >= {d:Date}"),
    ("template", "SELECT 1 FROM agg_day WHERE project_id IN {projects:Array(UUID)} AND (a = {a:UInt8} OR b = {b:UInt8})"),
    (
        "template",
        "SELECT * FROM (SELECT x FROM events_raw WHERE project_id = {project:UUID} UNION ALL "
        "SELECT x FROM quarantine WHERE project_id = {project:UUID}) WHERE x IN (SELECT x FROM agg_day WHERE e.project_id = {project:UUID})",
    ),
    ("template", "SELECT 1 FROM system.parts WHERE table = {t:String}"),
    ("template", "SELECT 1 FROM numbers(3) ARRAY JOIN [1, 2] AS n"),
    ("template", "SELECT count() FROM {table:Identifier} WHERE project_id = {project:UUID}"),
    ("template", "SELECT 1 FROM `events_raw` WHERE project_id = {project:UUID}"),
    ("template", "SELECT x FROM a WHERE project_id = {project:UUID} EXCEPT SELECT x FROM b WHERE project_id = {project:UUID}"),
    ("template", "SELECT 1 FROM merge(currentDatabase(), {re:String}) WHERE project_id = {project:UUID}"),
    ("template", "SELECT project_id AS owner FROM events_raw WHERE project_id = {project:UUID}"),
    (
        "template",
        "-- ch-lint: allow-org-scope: billing by organization\n"
        "SELECT 1 FROM a WHERE organization_id = {organization:UUID} UNION ALL "
        "SELECT 1 FROM b WHERE organization_id = {organization:UUID} AND x = {x:UInt8}",
    ),
    ("template", "-- ch-lint: allow-no-project: operator query over every tenant\nSELECT 1 FROM events_raw"),
    (
        "rust",
        "use clickhouse::Client;\n// ch-lint: allow-no-project: operator reads every tenant\nclient.query(\"SELECT 1 FROM events_raw\");\n"
        "// ch-lint: allow-no-project: second one has its own comment\nclient.query(\"SELECT 2 FROM agg_day\");",
    ),
    ("rust", 'use clickhouse::Client;\n// ch-lint: allow-no-project: test reads every tenant row\nclient.query("SELECT 1 FROM events_raw")'),
)


def line_of(text: str, offset: int) -> int:
    return text.count("\n", 0, offset) + 1


def literal_problems(text: str, start: int, sql: str) -> list[tuple[int, str]]:
    found = []
    for match in SQL_LITERAL.finditer(sql):
        line = line_of(text, start)
        if ALLOW_LITERAL not in text.splitlines()[line - 1]:
            found.append((line, f"SQL literal {match.group(0)[:30]} in query text; pass it as {{name:Type}}"))
    return found


def blank(text: str) -> str:
    return re.sub(r"[^\n]", " ", text)


def mask_sql(sql: str) -> str:
    """Same-length copy of `sql`: comments and literals blanked, parameters `@P`
    (an `Identifier` parameter, a table name, stays an identifier), scope
    predicates one token each. Keywords and identifiers stay."""
    code = SQL_ANY_COMMENT.sub(lambda m: blank(m.group(0)), sql)
    code = SQL_LITERAL.sub(lambda m: blank(m.group(0)), code)
    code = PARAMETER.sub(
        lambda m: (TABLE_PARAMETER if m.group(0).endswith(":Identifier}") else "@P").ljust(len(m.group(0))), code
    )
    for predicate, token in (
        (PROJECT_TUPLE, PROJECT_TOKEN),
        (PROJECT_COMPARE, PROJECT_TOKEN),
        (ORGANIZATION_COMPARE, ORGANIZATION_TOKEN),
    ):
        code = predicate.sub(lambda m, token=token: token.ljust(len(m.group(0))), code)
    return code


def scope_texts(code: str) -> list[str]:
    """One text per parenthesis level (root, each subquery or call). A scope
    keeps its own characters; the content of nested parentheses becomes blanks."""
    owners = []
    stack = [0]
    count = 0
    for ch in code:
        if ch == "(":
            owners.append(stack[-1])
            count += 1
            stack.append(count)
        elif ch == ")":
            if len(stack) == 1:
                raise ValueError("unbalanced parentheses")
            stack.pop()
            owners.append(stack[-1])
        else:
            owners.append(stack[-1])
    if len(stack) != 1:
        raise ValueError("unbalanced parentheses")
    return [
        "".join(ch if owner == scope or ch == "\n" else " " for ch, owner in zip(code, owners))
        for scope in range(count + 1)
    ]


def union_branches(scope: str) -> Iterator[str]:
    start = 0
    for match in SET_OPERATOR.finditer(scope):
        yield blank(scope[:start]) + scope[start:match.start()]
        start = match.end()
    yield blank(scope[:start]) + scope[start:]


def table_reads(branch: str) -> list[re.Match[str]]:
    reads = []
    for match in [*TABLE_READ.finditer(branch), *FUNCTION_READ.finditer(branch)]:
        table = match.group("table").strip('`"').lower()
        is_array_join = match.group("keyword").upper() == "JOIN" and branch[:match.start()].rstrip().upper().endswith("ARRAY")
        if not table.startswith("system.") and not is_array_join:
            reads.append(match)
    return sorted(reads, key=lambda match: match.start())


def branch_problems(branch: str, scope: str = "project") -> Iterator[tuple[int, str]]:
    token, column, label = SCOPES[scope]
    reads = table_reads(branch)
    if not reads:
        return
    first = reads[0].start()
    name = reads[0].group("table")
    for match in reads:
        if match.group("keyword").upper() == "JOIN":
            yield match.start(), f"JOIN of table {match.group('table')}: read it in a subquery with its own {label}"
    condition = CONDITION_START.search(branch, first)
    from_end = condition.start() if condition else len(branch)
    if "," in branch[reads[0].end():from_end]:
        yield first, f"comma join: read each table in a subquery with its own {label}"
    if re.search(rf"\bAS\s+{column}\b", branch, re.IGNORECASE):
        yield first, f"alias `AS {column}` shadows the column in WHERE; rename the alias"
    if condition is None:
        yield first, f"read of {name} has no WHERE with a {label}"
        return
    stop = CLAUSE_END.search(branch, condition.end())
    clause = branch[condition.start():stop.start() if stop else len(branch)]
    if token not in clause or re.search(rf"\bNOT\s+{token}", clause):
        yield first, f"read of {name} has no {label} in its WHERE"
    elif TOP_LEVEL_OR.search(clause):
        yield first, f"read of {name}: top-level OR next to the {scope} predicate; wrap the OR in parentheses"


def scope_problems(sql: str, scope: str = "project") -> list[tuple[int, str]]:
    code = mask_sql(sql)
    try:
        scopes = scope_texts(code)
    except ValueError as error:
        return [(1, f"{error}; the tenant scope cannot be checked")]
    found = {
        (line_of(code, offset), message)
        for text in scopes
        for branch in union_branches(text)
        for offset, message in branch_problems(branch, scope)
    }
    return sorted(found)


Marker = tuple[int, str, str]  # (line, kind, reason)


def tenant_scope(sql: str, base_line: int, marker: Marker | None) -> tuple[list[tuple[int, str]], str | None]:
    """Problems of one query and, when it is allowed to lack the project
    predicate, the printed exception. `marker` is the allow-comment bound to it."""
    shifted = lambda found: [(base_line + line - 1, message) for line, message in found]  # noqa: E731
    problems = shifted(scope_problems(sql))
    if marker is None:
        return problems, None
    line, kind, reason = marker
    if len(reason) < MIN_REASON_LENGTH:
        return [(line, f"{kind} needs a reason of at least {MIN_REASON_LENGTH} characters")], None
    if not problems:
        return [(line, f"{kind} on a query that is project-scoped or reads no table; remove it")], None
    if kind == "allow-no-project":
        return [], f"[no-project] {reason}"
    organization_problems = scope_problems(sql, "organization")
    if organization_problems:
        return shifted(organization_problems), None
    return [], f"[org-scope] {reason}"


def unescape_rust(sql: str) -> str:
    return sql.replace("\\n", "\n").replace("\\t", "\t").replace('\\"', '"')


def is_test_path(path: Path) -> bool:
    """Files under a `tests` directory (Rust integration tests, the e2e-golden
    harness) run against throwaway stores and assert across tenants on purpose;
    they are not product reads, so the tenant-scope rule skips them."""
    return "tests" in path.parts


def rust_comment_spans(text: str) -> list[tuple[int, int]]:
    """Spans of `//` and `/* */` comments, skipping string and char literals."""
    spans = []
    i = 0
    while i < len(text):
        raw = RUST_RAW_STRING_START.match(text, i) if i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_") else None
        if text.startswith("//", i):
            end = text.find("\n", i)
            end = len(text) if end < 0 else end
            spans.append((i, end))
            i = end
        elif text.startswith("/*", i):
            end = text.find("*/", i + 2)
            end = len(text) if end < 0 else end + 2
            spans.append((i, end))
            i = end
        elif raw:
            end = text.find('"' + raw.group(1), raw.end())
            i = len(text) if end < 0 else end + 1 + len(raw.group(1))
        elif text[i] == '"':
            i += 1
            while i < len(text) and text[i] != '"':
                i += 2 if text[i] == "\\" else 1
            i += 1
        elif text[i] == "'" and text.startswith("\\", i + 1):
            end = text.find("'", i + 3)
            i = len(text) if end < 0 else end + 1
        elif text[i] == "'" and text[i + 2:i + 3] == "'":
            i += 3
        else:
            i += 1
    return spans


def rust_markers(text: str) -> list[tuple[int, Marker]]:
    """(offset, marker) of each allow-comment that is a real Rust comment."""
    found = []
    for start, end in rust_comment_spans(text):
        match = ALLOW_MARKER.search(text, start, end)
        if match:
            reason = match.group("reason").replace("*/", "").strip()
            found.append((start, (line_of(text, start), match.group("kind"), reason)))
    return found


def lint_rust_file(text: str, scoped: bool = True) -> tuple[list[tuple[int, str]], list[tuple[int, str]]]:
    if not MENTIONS_CLICKHOUSE.search(text):
        return [], []
    code = RUST_COMMENT.sub(lambda m: " " * len(m.group(0)), text)
    found = [(line_of(code, m.start()), "client-side .bind(); use {name:Type} with .param()") for m in BIND.finditer(code)]
    allowed = []
    unbound = rust_markers(text) if scoped else []
    for call in QUERY_CALL.finditer(code):
        argument_at = call.end()
        string = STRING_ARGUMENT.match(code, argument_at)
        # The whole argument must be static: a literal followed by `+ x` or
        # `.replace(…)` is as dynamic as format!.
        if string and ARGUMENT_END.match(code, string.end()):
            sql = string.group("raw") if string.group("raw") is not None else unescape_rust(string.group("plain"))
            found += literal_problems(text, argument_at, sql)
            if not scoped:
                continue
            call_line = line_of(text, call.start())
            # One marker covers exactly one call: the nearest one above it.
            near = [m for m in unbound if m[0] < call.start() and call_line - m[1][0] <= MARKER_REACH_LINES]
            marker = near[-1] if near else None
            if marker:
                unbound.remove(marker)
            problems, exception = tenant_scope(sql, line_of(text, argument_at), marker[1] if marker else None)
            found += problems
            if exception:
                allowed.append((call_line, exception))
        elif not (CONST_ARGUMENT.match(code, argument_at) or INCLUDE_ARGUMENT.match(code, argument_at)):
            found.append((line_of(code, call.start()), "query text is not static (literal, include_str! or CONST)"))
    found += [(marker[0], f"{marker[1]} is not directly above a `.query(` with literal SQL; remove it") for _, marker in unbound]
    return found, allowed


def lint_rust(text: str) -> list[tuple[int, str]]:
    return lint_rust_file(text)[0]


def sql_marker(sql: str) -> Marker | None:
    for match in SQL_ANY_COMMENT.finditer(sql):
        marker = ALLOW_MARKER.search(match.group(0))
        if marker:
            return line_of(sql, match.start()), marker.group("kind"), marker.group("reason").replace("*/", "").strip()
    return None


def lint_template_file(text: str, scoped: bool = True) -> tuple[list[tuple[int, str]], list[tuple[int, str]]]:
    found = []
    for number, line in enumerate(text.splitlines(), 1):
        code = SQL_COMMENT.sub("", line)
        if PLACEHOLDER.search(code):
            found.append((number, "`?` placeholder; use {name:Type}"))
        if SQL_LITERAL.search(code) and ALLOW_LITERAL not in line:
            found.append((number, "SQL literal in a template; pass it as {name:Type}"))
    if not scoped:
        return found, []
    marker = sql_marker(text)
    problems, exception = tenant_scope(text, 1, marker)
    allowed = [(marker[0], exception)] if exception and marker else []
    return found + problems, allowed


def lint_template(text: str) -> list[tuple[int, str]]:
    return lint_template_file(text)[0]


def lint_file(kind: str, text: str, scoped: bool = True) -> tuple[list[tuple[int, str]], list[tuple[int, str]]]:
    return lint_rust_file(text, scoped) if kind == "rust" else lint_template_file(text, scoped)


def lint_text(kind: str, text: str) -> list[tuple[int, str]]:
    return lint_file(kind, text)[0]


def main() -> int:
    broken = [snippet for kind, snippet in CONTROLS if not lint_text(kind, snippet)]
    misjudged = [snippet for kind, snippet in CLEAN_CONTROLS if lint_text(kind, snippet)]
    if broken or misjudged:
        print(f"ch template lint: controls misjudged, the rules are broken: {broken or misjudged}", file=sys.stderr)
        return 1
    roots = [Path(arg) for arg in sys.argv[1:]] or [Path("crates")]
    files = [(p, "rust") for root in roots for p in root.rglob("*.rs")]
    files += [(p, "template") for root in roots for p in root.rglob("*.ch.sql")]
    problems = []
    allowed = []
    for path, kind in files:
        found, exceptions = lint_file(kind, path.read_text(), scoped=not is_test_path(path))
        problems += [f"{path}:{line}: {message}" for line, message in found]
        allowed += [f"{path}:{line}: {reason}" for line, reason in exceptions]
    for problem in problems:
        print(f"ch template lint: {problem}", file=sys.stderr)
    if not problems:
        checked = sum(1 for path, kind in files if kind == "template" or MENTIONS_CLICKHOUSE.search(path.read_text()))
        print(f"ch template lint: {checked} file(s) touching ClickHouse are clean")
        templates = [path for path, kind in files if kind == "template"]
        exempt = sum(1 for path in templates if is_test_path(path))
        print(f"ch template lint: tenant scope checked in {len(templates) - exempt} template(s); {exempt} under tests/ skipped")
        by_kind = {kind: sum(1 for entry in allowed if f"[{kind}]" in entry) for kind in ("no-project", "org-scope")}
        print(
            f"ch template lint: {len(allowed)} quer(ies) allowed without a project predicate "
            f"({by_kind['no-project']} no-project, {by_kind['org-scope']} org-scope):"
        )
        for entry in sorted(allowed):
            print(f"  {entry}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
