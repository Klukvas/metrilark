"""Offline guard: no later migration may grant to a role without the down/up harness knowing.

A down/up harness (`cp_export_schema.deletion_runner_down_up`,
`cp_restore_schema.restore_roles_down_up`) rolls back one migration whose down
revokes everything a role holds, then asserts the role has no grant left. Every
LATER migration that grants to that role leaves a grant behind, so the harness
has to undo and redo it too. It keeps an explicit list for that. A migration
missing from the list used to show up only in the live `postgres-schema` step
as a grants diff, about nine minutes in. This check reads the SQL sources and
fails at once, naming the migration and the list to extend.

What it sees: GRANT statements (top level, and inside `DO $$` blocks and
function bodies) whose grantee list names a role and whose target is a table or
column (`ON [TABLE] t`, `ON ALL TABLES IN SCHEMA`), and, when asked, a routine
(`ON FUNCTION|PROCEDURE|ROUTINE`, `ON ALL FUNCTIONS IN SCHEMA`). Comments are
ignored. Unquoted names fold to lower case as in PostgreSQL, a quoted name keeps its case,
`TO GROUP role` counts, and `OWNER TO role` is reported like a grant (an owner
holds every right). String scanning follows doubled quotes and `E'...'`
backslash escapes. A GRANT naming the role that does not parse is reported, not skipped.
A statement that is not a GRANT but contains the word GRANT and the role name
(dynamic SQL in a string, `EXECUTE format('GRANT ...')`) is reported too.

What it cannot see: privileges given indirectly (role membership,
ALTER DEFAULT PRIVILEGES, a grant to PUBLIC) and SQL assembled from pieces
that never spell the role name in one statement. The live step still catches
those. A false positive is cleared with an ALLOW entry (migration, reason); an
entry whose migration no longer grants to the role is itself an error.
"""
from __future__ import annotations

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIGRATIONS = ROOT / "migrations/postgres"

TABLE_TARGET = "table"
ROUTINE_TARGET = "routine"
NON_TABLE_OBJECTS = ("SCHEMA", "SEQUENCE", "DATABASE", "TYPE", "DOMAIN", "LANGUAGE", "TABLESPACE", "FOREIGN", "LARGE", "PARAMETER")
ROUTINE_OBJECTS = ("FUNCTION", "PROCEDURE", "ROUTINE")
GRANT_SHAPE = re.compile(r"^GRANT\s+(?P<privileges>.+?)\s+ON\s+(?P<target>.+?)\s+TO\s+(?P<grantees>.+)$", re.I | re.S)
DOLLAR_BODY = re.compile(r"\$(\w*)\$(.*?)\$\1\$", re.S)


def quote_end(sql: str, start: int) -> int:
    """Index just past the quoted string or identifier opening at `start`.

    Doubled quotes escape the quote; in an `E'...'` string a backslash escapes
    the next character too."""
    quote, i, size = sql[start], start + 1, len(sql)
    escaped = quote == "'" and start > 0 and sql[start - 1] in "eE" and (start < 2 or not re.match(r"\w", sql[start - 2]))
    while i < size:
        if escaped and sql[i] == "\\":
            i += 2
        elif sql[i] == quote:
            if sql[i + 1 : i + 2] == quote:
                i += 2
            else:
                return i + 1
        else:
            i += 1
    return size


def clean(sql: str) -> str:
    """Drop `--` and `/* */` comments, keeping string and dollar-quoted bodies intact."""
    out: list[str] = []
    i, size = 0, len(sql)
    while i < size:
        pair = sql[i : i + 2]
        char = sql[i]
        if pair == "--":
            while i < size and sql[i] != "\n":
                i += 1
        elif pair == "/*":
            end = sql.find("*/", i + 2)
            i = size if end < 0 else end + 2
            out.append(" ")
        elif char in "'\"":
            end = quote_end(sql, i)
            out.append(sql[i:end])
            i = end
        else:
            out.append(char)
            i += 1
    return "".join(out)


def split_statements(sql: str) -> list[str]:
    """Split on `;` outside quotes and dollar-quoted bodies."""
    statements: list[str] = []
    start, i, size = 0, 0, len(sql)
    while i < size:
        char = sql[i]
        if char in "'\"":
            i = quote_end(sql, i)
        elif char == "$":
            tag = re.match(r"\$\w*\$", sql[i:])
            end = sql.find(tag[0], i + len(tag[0])) if tag else -1
            i = i + 1 if end < 0 else end + len(tag[0])
        elif char == ";":
            statements.append(sql[start:i].strip())
            start, i = i + 1, i + 1
        else:
            i += 1
    statements.append(sql[start:].strip())
    return [statement for statement in statements if statement]


def all_statements(sql: str) -> list[str]:
    """Top-level statements plus, recursively, those inside dollar-quoted bodies."""
    found: list[str] = []
    for statement in split_statements(clean(sql)):
        found.append(statement)
        for body in DOLLAR_BODY.finditer(statement):
            found.extend(all_statements(body[2]))
    return found


def identifier(token: str) -> str:
    """A role name as PostgreSQL reads it: quoted keeps its case, unquoted folds to lower case."""
    token = token.strip()
    if token.startswith('"') and token.endswith('"') and len(token) > 1:
        return token[1:-1].replace('""', '"')
    return token.lower()


def names(text: str) -> list[str]:
    """Grantee names; an optional GROUP keyword before a name is dropped."""
    parts = (re.sub(r"^GROUP\s+", "", part.strip(), flags=re.I) for part in re.split(r"\s*,\s*", text.strip()))
    return [identifier(part) for part in parts if part]


def mentions(statement: str, role: str) -> bool:
    """The role spelled unquoted in any case, or quoted exactly."""
    return re.search(rf'(?i:(?<![\w"]){re.escape(role)}(?![\w"]))|"{re.escape(role)}"', statement) is not None


def owner_to(statement: str, roles: tuple[str, ...]) -> list[str]:
    """Roles named by `OWNER TO`: an owner holds every right, so it counts like a grant."""
    found = re.findall(r'\bOWNER\s+TO\s+("(?:[^"]|"")+"|\w+)', statement, re.I)
    return [role for role in roles if role in {identifier(name) for name in found}]


def grants_to(sql: str, roles: tuple[str, ...], kinds: frozenset[str]) -> list[str]:
    """One finding per GRANT that gives one of `roles` rights on an object of `kinds`."""
    findings: list[str] = []
    for statement in all_statements(sql):
        named = [role for role in roles if mentions(statement, role)]
        if not named:
            continue
        if DOLLAR_BODY.search(statement) and not re.match(r"GRANT\b", statement, re.I):
            continue  # a DO block or function: its own statements are scanned on their own
        owners = owner_to(statement, roles)
        if owners:
            findings.append(f"OWNER TO {', '.join(owners)}: {' '.join(statement.split())[:60]}")
            continue
        if not re.search(r"\bGRANT\b", statement, re.I):
            continue
        keyword = re.search(r"\bGRANT\b", statement, re.I)
        # `BEGIN GRANT ...` or `IF ... THEN GRANT ...` inside a body parse from the keyword;
        # a keyword after a quote is dynamic SQL in a string and is reported as unparsed.
        shape = None
        if keyword and "'" not in statement[: keyword.start()]:
            shape = GRANT_SHAPE.match(" ".join(statement[keyword.start() :].split()))
        if shape is None:
            findings.append(f"cannot parse a statement that grants to {', '.join(named)}: {' '.join(statement.split())[:80]}")
            continue
        grantees = re.split(r"\s+(?:WITH\s+GRANT\s+OPTION|GRANTED\s+BY)\b", shape["grantees"], flags=re.I)[0]
        hit = [role for role in roles if role in names(grantees)]
        if not hit:
            continue
        target = shape["target"].strip()
        first = target.split()[0].upper()
        if first in ROUTINE_OBJECTS or re.match(r"ALL\s+(FUNCTIONS|PROCEDURES|ROUTINES)\b", target, re.I):
            kind = ROUTINE_TARGET
        elif first in NON_TABLE_OBJECTS or re.match(r"ALL\s+SEQUENCES\b", target, re.I):
            continue
        else:
            kind = TABLE_TARGET
        if kind in kinds:
            findings.append(f"GRANT to {', '.join(hit)} on {' '.join(target.split())[:60]}")
    return findings


def version(path: Path) -> int:
    return int(path.name.split("_")[0])


def stem(path: Path) -> str:
    return path.name.removesuffix(".up.sql").removesuffix(".down.sql")


def check(
    *,
    migrations: Path,
    rolled_back: str,
    roles: tuple[str, ...],
    listed: tuple[str, ...],
    list_name: str,
    harness: str,
    include_routines: bool = False,
    allow: dict[str, str] | None = None,
) -> list[str]:
    """Errors for later migrations that grant to `roles` and are neither listed nor allowed.

    `rolled_back` and `listed` are migration stems (`202612160002_deletion_runner_grants`).
    """
    allow = allow or {}
    kinds = frozenset({TABLE_TARGET, ROUTINE_TARGET} if include_routines else {TABLE_TARGET})
    base = int(rolled_back.split("_")[0])
    errors: list[str] = []
    for name in (*listed, *allow):
        if not (migrations / f"{name}.up.sql").is_file():
            errors.append(f"{harness}: {name} is named in {list_name} or its allow-list but has no up file")
    granting: set[str] = set()
    for path in sorted(migrations.glob("*.up.sql")):
        if version(path) <= base:
            continue
        findings = grants_to(path.read_text(), roles, kinds)
        if not findings:
            continue
        granting.add(stem(path))
        if stem(path) in listed or stem(path) in allow:
            continue
        errors.append(
            f"{harness}: later migration {path.name} grants to {'/'.join(roles)} ({findings[0]}) but is not in "
            f"{list_name}. Add it, with its down before and its up after the rollback of {rolled_back}, or, "
            f"if it does not leave a grant behind, add (migration, reason) to the allow-list of {harness}."
        )
    for name, reason in allow.items():
        if name not in granting and (migrations / f"{name}.up.sql").is_file():
            errors.append(f"{harness}: allow-list entry {name} ({reason}) no longer grants to {'/'.join(roles)}; remove it")
    return errors


def check_repository(export_schema, restore_schema) -> list[str]:
    """Both harness lists against the real migration tree."""
    return [
        *check(
            migrations=MIGRATIONS,
            rolled_back=export_schema.RUNNER_MIGRATION.name,
            roles=("cp_deletion_runner",),
            listed=tuple(path.name for path in export_schema.RUNNER_LATER_GRANT_MIGRATIONS),
            list_name="RUNNER_LATER_GRANT_MIGRATIONS",
            harness="scripts/ci/cp_export_schema.py deletion_runner_down_up",
            allow=export_schema.RUNNER_GRANT_ALLOW,
        ),
        *check(
            migrations=MIGRATIONS,
            rolled_back=restore_schema.ROLES_MIGRATION.name,
            roles=tuple(restore_schema.RESTORE_ROLES),
            listed=tuple(path.name for path in restore_schema.LATER_GRANT_MIGRATIONS),
            list_name="LATER_GRANT_MIGRATIONS",
            harness="scripts/ci/cp_restore_schema.py restore_roles_down_up",
            include_routines=True,
            allow=restore_schema.RESTORE_GRANT_ALLOW,
        ),
    ]
