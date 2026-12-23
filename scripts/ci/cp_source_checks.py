"""Closed migration/source controls and positive/negative SQL access corpus."""

from __future__ import annotations

import copy
import hashlib
import json
import importlib.util
import re
import sys
from pathlib import Path


def sibling(name: str):
    spec = importlib.util.spec_from_file_location(
        name, Path(__file__).with_name(name + ".py")
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


policy_module = sibling("cp_policy")
model_parity = sibling("cp_model_parity")
ready_access = sibling("cp_ready_access")
auth_queries = sibling("cp_auth_queries")


def reject(action, label: str) -> None:
    try:
        action()
    except ValueError:
        return
    raise AssertionError(f"negative control accepted: {label}")


def migration_lint(sql: str) -> None:
    # Narrow migration prohibitions; comments removed, quoted salt recognized.
    clean = re.sub(r"--[^\n]*|/\*.*?\*/", " ", sql, flags=re.S).lower().replace('"', "")
    patterns = (
        r"alter\s+table\s+(?:if\s+exists\s+)?(?:only\s+)?(?:public\.)?visitor_salt\s+set\s+logged",
        r"truncate\b[^;]*\bvisitor_salt\b",
        r"\bvacuum\b[^;]*\bfull\b[^;]*\bvisitor_salt\b",
    )
    if any(re.search(pattern, clean) for pattern in patterns):
        raise ValueError("forbidden visitor_salt persistence/destructive operation")
    unlogged = re.findall(r"create\s+unlogged\s+table\s+(?:public\.)?(\w+)", clean)
    if any(table != "visitor_salt" for table in unlogged):
        raise ValueError("only visitor_salt may be UNLOGGED")
    if re.search(r"\bcreate\s+statistics\b", clean):
        raise ValueError("extended statistics require explicit policy review")


# Each native migrator embeds exactly one migration set; the journal set
# (2-01 S1) targets the separate journal-pg cluster, never the CP database.
REGISTERED_MIGRATORS = (
    ("crates/storage/src/migrations.rs", "../../migrations/postgres"),
    ("crates/ingestion/src/migrations.rs", "../../migrations/journal"),
)


# 2-01 S3: the journal writer engine runs its statements on journal-pg as
# ingest_writer, never on the CP database. Its literals form a separate exact
# registry (journal_policy.json "writer_queries"); journal SQL anywhere else
# and its extra imports outside this module are rejected.
JOURNAL_WRITER_MODULE = "crates/ingestion/src/journal_pg/"
JOURNAL_WRITER_IMPORTS = {"usesqlx::pool::PoolConnection;"}
# 2-01 S4: the journal guard runs as journal_guard on journal-pg; its literals
# form the separate exact registry journal_policy.json "guard_queries".
JOURNAL_GUARD_MODULE = "crates/ingestion/src/journal_guard/"
# 2-01 S5: the key partition lifecycle and the native readback actor run as
# journal_maint; each has its own exact registry ("lifecycle_queries",
# "readback_queries").
JOURNAL_LIFECYCLE_MODULE = "crates/ingestion/src/journal_lifecycle/"
JOURNAL_READBACK_MODULE = "crates/ingestion/src/journal_readback/"
# 2-01 S6: the budget_sampler loop runs as budget_sampler on journal-pg; its
# literals form the exact registry journal_policy.json "sampler_queries" (empty
# until the module exists: no literal there and no registered row both pass).
JOURNAL_SAMPLER_MODULE = "crates/ingestion/src/budget_sampler/"
# The sampler runs on dedicated, never pooled sessions (leader lock, 10 min
# recount session): it may name the connection type and its options only.
JOURNAL_SAMPLER_IMPORTS = {"usesqlx::PgConnection;", "usesqlx::postgres::PgConnectOptions;"}
# 2-01 S7: cleanup holds one session for the leader lock, the repeated check
# and DETACH. It may name that connection type.
JOURNAL_CLEANUP_MODULE = "crates/ingestion/src/journal_cleanup/"
JOURNAL_CLEANUP_IMPORTS = {"usesqlx::PgConnection;"}
# 2-01 S8: one-shot init calls bootstrap_dataset on the local socket. Its
# literals are journal_policy.json "init_queries".
JOURNAL_INIT_MODULE = "crates/ingestion/src/journal_init/"
JOURNAL_INIT_IMPORTS = {
    "usesqlx::ConnectOptionsas_;",
    "usesqlx::PgConnection;",
    "usesqlx::Row;",
    "usesqlx::postgres::PgConnectOptions;",
}
# 3-02 S4: processing cycle library under crates/processing/src/journal/;
# literals form journal_policy.json "processing_queries". The worker binary
# registers the job only in S5.
JOURNAL_PROCESSING_MODULE = "crates/processing/src/journal/"
JOURNAL_PROCESSING_IMPORTS = {
    "usesqlx::PgConnection;",
    "usesqlx::Row;",
    "usesqlx::postgres::PgRow;",
}
# 3-03 S3: ledger task on journal-pg as ledger_journal; literals in ledger_queries.
JOURNAL_LEDGER_MODULE = "crates/metering/src/journal/"
JOURNAL_LEDGER_IMPORTS = {
    "usesqlx::PgConnection;",
    "usesqlx::Row;",
    "usesqlx::postgres::PgRow;",
}
# 4-06 S7: the journal_purge deletion step runs as journal_maint on one
# dedicated session (cleanup key, batch transactions); literals in
# purge_queries.
JOURNAL_PURGE_MODULE = "crates/processing/src/deletion/journal/"
JOURNAL_PURGE_IMPORTS = {"usesqlx::PgConnection;"}
# 4-07 S4: restore/promote steps on journal-pg as failover (allocator,
# cursor restore fields, ledger position, pause); literals in restore_queries.
JOURNAL_RESTORE_MODULE = "crates/ops/src/restore/journal/"
JOURNAL_RESTORE_IMPORTS = {"usesqlx::PgConnection;", "usesqlx::Row;", "usesqlx::postgres::PgRow;"}
JOURNAL_MODULES = {JOURNAL_WRITER_MODULE: "writer_queries", JOURNAL_GUARD_MODULE: "guard_queries",
                   JOURNAL_LIFECYCLE_MODULE: "lifecycle_queries", JOURNAL_READBACK_MODULE: "readback_queries",
                   JOURNAL_SAMPLER_MODULE: "sampler_queries", JOURNAL_CLEANUP_MODULE: "cleanup_queries",
                   JOURNAL_INIT_MODULE: "init_queries", JOURNAL_PROCESSING_MODULE: "processing_queries",
                   JOURNAL_LEDGER_MODULE: "ledger_queries", JOURNAL_PURGE_MODULE: "purge_queries",
                   JOURNAL_RESTORE_MODULE: "restore_queries"}
# ADR-0001 §7: no CancelRequest, no pg_cancel_backend anywhere in the journal
# writer, the guard or the CLI (a cancelled SyncRep wait COMMITs before the
# standby flush). Comments may name the rule; code and SQL literals may not.
NO_CANCEL_TREES = ("crates/ingestion/src", "crates/cli/src")
# COPY moves rows with the writer's privileges and bypasses the column
# allowlist. Writer, guard, sampler and processing stay on literal SELECT/INSERT.
NO_COPY_TREES = (
    "crates/ingestion/src/journal_pg/",
    "crates/ingestion/src/journal_guard/",
    "crates/ingestion/src/budget_sampler/",
    "crates/ingestion/src/journal_cleanup/",
    "crates/ingestion/src/journal_init/",
    "crates/processing/src/journal/",
    "crates/metering/src/journal/",
    "crates/processing/src/deletion/journal/",
    "crates/ops/src/restore/journal/",
)
NO_COPY = re.compile(r"\bcopy_(?:in|out)_raw\b|\.copy_(?:in|out|both)\b")


def application_queries() -> list[tuple[str, str]]:
    """CP queries of the closed source boundary (see scan_queries)."""
    return scan_queries()[0]


def journal_writer_queries() -> list[tuple[str, str]]:
    """Journal writer queries of the closed source boundary (see scan_queries)."""
    return scan_queries()[1]


def check_journal_writer() -> int:
    "Each journal module's literals equal its own registry exactly."
    registries = json.loads((policy_module.ROOT / "scripts/ci/journal_policy.json").read_text())
    found = journal_writer_queries()
    total = 0
    for module, key in JOURNAL_MODULES.items():
        expected = sorted((path, sql) for path, sql in registries.get(key, []))
        if any(not path.startswith(module) for path, _ in expected):
            raise ValueError(f"journal {key} registry names a file outside {module}")
        if [item for item in found if item[0].startswith(module)] != expected:
            raise ValueError(f"journal {key} SQL literals differ from the journal_policy.json registry")
        total += len(expected)
    return total


# Comments are blanked; string literals stay (SQL text is code here).
COMMENTS_AND_STRINGS = re.compile(
    r'(?P<comment>//[^\n]*|/\*.*?\*/)|(?P<string>r(?P<hash>#*)".*?"(?P=hash)|"(?:[^"\\]|\\.)*")',
    re.S,
)


# The journal writer and guard ban the word outright. The CLI has a deletion
# command `lifecycle cancel` (4-06 S15, ADR-0007), so there the ban is on the
# ways to cancel a database query or a task: CancelRequest, pg_cancel_*, driver
# cancel tokens and `.cancel(` calls (ADR-0001 §7).
CLI_CANCEL_PATH = r"pg_cancel|cancel_(?:query|token|backend|request)|cancelrequest|cancellationtoken|\.cancel\s*\("


def cancel_pattern(tree: str) -> str:
    return CLI_CANCEL_PATH if tree == "crates/cli/src" else r"cancel"


def check_no_cancel() -> int:
    "No cancel path in code or SQL literals of the journal writer, guard and CLI."
    files = 0
    for tree in NO_CANCEL_TREES:
        for path in sorted((policy_module.ROOT / tree).rglob("*.rs")):
            if "tests" in path.relative_to(policy_module.ROOT).parts or path.name.startswith("tests"):
                continue
            files += 1
            code = COMMENTS_AND_STRINGS.sub(
                lambda match: " " if match.group("comment") else match.group(), path.read_text()
            )
            if re.search(cancel_pattern(tree), code, re.I):
                raise ValueError(f"cancel path in journal/CLI source: {path.relative_to(policy_module.ROOT)}")
    if not files:
        raise ValueError("empty cancel scan is not a pass")
    return files


def check_no_copy() -> int:
    "No COPY driver call in the journal writer, guard or sampler."
    files = 0
    for tree in NO_COPY_TREES:
        for path in sorted((policy_module.ROOT / tree).rglob("*.rs")):
            if "tests" in path.relative_to(policy_module.ROOT).parts:
                continue
            files += 1
            code = COMMENTS_AND_STRINGS.sub(
                lambda match: " " if match.group("comment") else match.group(), path.read_text()
            )
            if NO_COPY.search(code):
                raise ValueError(f"copy path in journal source: {path.relative_to(policy_module.ROOT)}")
    if not files:
        raise ValueError("empty copy scan is not a pass")
    return files


def no_copy_controls() -> None:
    "copy_in_raw, copy_out_raw and .copy_* are rejected; a comment is not."
    import tempfile

    variants = {
        "comment naming the rule": ("// never copy_in_raw or copy_out_raw\npub fn f() {}\n", None),
        "copy_in_raw": ('pub fn f(c: &C) { c.copy_in_raw("COPY journal.event FROM STDIN").unwrap(); }\n', "copy path"),
        "copy_out_raw": ('pub fn f(c: &C) { c.copy_out_raw("COPY journal.event TO STDOUT").unwrap(); }\n', "copy path"),
        "copy_in": ("pub fn f(c: &C) { c.copy_in(sql).unwrap(); }\n", "copy path"),
    }
    saved_root = policy_module.ROOT
    try:
        for label, (source, reason) in variants.items():
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                target = "crates/ingestion/src/budget_sampler/sql.rs"
                for path, text in {
                    "crates/ingestion/src/journal_pg/sql.rs": "pub fn g() {}\n",
                    "crates/ingestion/src/journal_guard/sql.rs": "pub fn g() {}\n",
                    target: source,
                }.items():
                    (root / path).parent.mkdir(parents=True, exist_ok=True)
                    (root / path).write_text(text)
                policy_module.ROOT = root
                if reason is None:
                    assert check_no_copy() >= 3, label
                    continue
                try:
                    check_no_copy()
                except ValueError as error:
                    assert reason in str(error), f"{label}: {error}"
                else:
                    raise AssertionError(f"negative control accepted: {label}")
    finally:
        policy_module.ROOT = saved_root


def no_cancel_controls() -> None:
    "pg_cancel_backend SQL and a driver cancel are rejected; a comment is not."
    import tempfile

    variants = {
        "comment naming the rule": ("// never pg_cancel_backend; no CancelRequest\npub fn f() {}\n", None, "crates/ingestion/src/journal_guard/sql.rs"),
        "pg_cancel_backend literal": ('pub fn f() { let _ = "SELECT pg_cancel_backend($1)"; }\n', "cancel path", "crates/ingestion/src/journal_guard/sql.rs"),
        "driver cancel": ("pub fn f(c: &C) { c.cancel_token().cancel_query(); }\n", "cancel path", "crates/ingestion/src/journal_pg/attempt.rs"),
        "CLI cancel": ("pub fn f(c: &C) { c.cancel(); }\n", "cancel path", "crates/cli/src/main.rs"),
        "CLI cancel token": ("pub fn f(c: &C) { let t = c.cancel_token(); }\n", "cancel path", "crates/cli/src/lifecycle.rs"),
        "CLI CancellationToken": ("pub fn f() { let t = CancellationToken::new(); }\n", "cancel path", "crates/cli/src/main.rs"),
        "CLI lifecycle cancel command": ('pub fn f() { let _ = ("lifecycle", "cancel", Outcome::AlreadyCancelled); }\n', None, "crates/cli/src/lifecycle.rs"),
        "journal domain word": ("pub fn f() { let cancelled = 1; }\n", "cancel path", "crates/ingestion/src/journal_guard/sql.rs"),
        "sampler cancel": ('pub fn f() { let _ = "SELECT pg_cancel_backend($1)"; }\n', "cancel path", "crates/ingestion/src/budget_sampler/sql.rs"),
    }
    saved_root = policy_module.ROOT
    try:
        for label, (source, reason, target) in variants.items():
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                files = {"crates/ingestion/src/lib.rs": "pub fn g() {}\n", "crates/cli/src/main.rs": "fn main() {}\n", target: source}
                for path, text in files.items():
                    (root / path).parent.mkdir(parents=True, exist_ok=True)
                    (root / path).write_text(text)
                policy_module.ROOT = root
                if reason is None:
                    assert check_no_cancel() >= 2, label
                    continue
                try:
                    check_no_cancel()
                except ValueError as error:
                    assert reason in str(error), f"{label}: {error}"
                else:
                    raise AssertionError(f"negative control accepted: {label}")
    finally:
        policy_module.ROOT = saved_root


def scan_queries() -> tuple[list[tuple[str, str]], list[tuple[str, str]]]:
    """Closed source boundary, deliberately not a Rust import resolver."""
    # Complete char/byte-char literals precede strings; the closing apostrophe
    # is mandatory, so lifetimes and labels remain code.
    non_code = re.compile(
        r'''//[^\n]*|/\*.*?\*/|(?:b)?'(?:[^'\\\r\n]|\\(?:[nrt0\\'"]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}))'|r(?P<hash>\#*)".*?"(?P=hash)|"(?:[^"\\]|\\.)*"''',
        re.S,
    )
    allowed_imports = {
        "usesqlx::PgPool;",
        "usesqlx::Rowas_;",
        "usesqlx::Acquire;",
        "usesqlx::Connection;",
        "usesqlx::postgres::{PgConnectOptions,PgPoolOptions};",
        "usesqlx::postgres::PgRow;",
        # The error type only, to classify failures for logs (1-04 db_error.rs);
        # it cannot build or run a query.
        "usesqlx::Error;",
    }
    queries: list[tuple[str, str]] = []
    writer: list[tuple[str, str]] = []
    migrators: list[tuple[str, str]] = []
    migration_modules = {policy_module.ROOT / path for path, _ in REGISTERED_MIGRATORS}
    for path in (policy_module.ROOT / "crates").rglob("*.rs"):
        if "tests" in path.parts:
            continue
        text = path.read_text()
        relative = str(path.relative_to(policy_module.ROOT))
        journal = relative.startswith(tuple(JOURNAL_MODULES))
        writer_module = relative.startswith(JOURNAL_WRITER_MODULE)
        sampler_module = relative.startswith(JOURNAL_SAMPLER_MODULE)
        cleanup_module = relative.startswith(JOURNAL_CLEANUP_MODULE)
        init_module = relative.startswith(JOURNAL_INIT_MODULE)
        processing_module = relative.startswith(JOURNAL_PROCESSING_MODULE)
        ledger_module = relative.startswith(JOURNAL_LEDGER_MODULE)
        purge_module = relative.startswith(JOURNAL_PURGE_MODULE)
        restore_module = relative.startswith(JOURNAL_RESTORE_MODULE)
        imports_allowed = (allowed_imports | (JOURNAL_WRITER_IMPORTS if writer_module else set())
                           | (JOURNAL_SAMPLER_IMPORTS if sampler_module else set())
                           | (JOURNAL_CLEANUP_IMPORTS if cleanup_module else set())
                           | (JOURNAL_INIT_IMPORTS if init_module else set())
                           | (JOURNAL_PROCESSING_IMPORTS if processing_module else set())
                           | (JOURNAL_LEDGER_IMPORTS if ledger_module else set())
                           | (JOURNAL_PURGE_IMPORTS if purge_module else set())
                           | (JOURNAL_RESTORE_IMPORTS if restore_module else set()))
        masked = non_code.sub(
            lambda match: "".join("\n" if c == "\n" else " " for c in match.group()),
            text,
        )
        imports = []
        for match in re.finditer(r"\buse\b[^;]*;", masked):
            if not re.search(r"\bsqlx\b", match.group()):
                continue
            migration_error_import = (
                path in migration_modules
                and re.sub(r"\s+", "", match.group()) == "usesqlx::migrate::MigrateError;"
            )
            if re.sub(r"\s+", "", match.group()) not in imports_allowed and not migration_error_import:
                raise ValueError(f"unsupported SQLx source boundary import: {path}")
            imports.append(match.span())
        if any(
            re.search(r"\bsqlx\b", item.group())
            for item in re.finditer(r"\bextern\s+crate\b[^;]*;", masked)
        ):
            raise ValueError(f"unsupported SQLx extern/namespace alias: {path}")
        for match in re.finditer(r"\bsqlx\s*::\s*(\w+)", masked):
            kind = match.group(1)
            if any(start <= match.start() < end for start, end in imports):
                continue
            # Error types used by the native migrator cannot execute SQL. Keep
            # this exception path-specific, including its inline test fixtures.
            if path in migration_modules and re.match(
                r"sqlx::(?:migrate::MigrateError|Error|error::(?:DatabaseError|ErrorKind))\b", masked[match.start():]
            ):
                continue
            # A bare `sqlx::Error` names the type. `sqlx::Error::Variant`
            # classifies a failure and is allowed only in the journal migrator,
            # which matches variants and cannot build a query from that match.
            if kind == "Error" and not re.match(r"\s*(?:::|\()", masked[match.end() :]):
                continue
            if kind == "Error" and init_module and re.match(r"\s*::", masked[match.end() :]):
                continue
            # The reporting classifier only inspects journal transport failures.
            # Keep both constructors and metadata traits exact-file/exact-path.
            reporting_errors = relative == "crates/ingestion/src/budget_sampler/error.rs"
            if reporting_errors and kind == "Error" and re.match(
                r"\s*::\s*(?:Io|Protocol|Tls|Database|RowNotFound)\b", masked[match.end():]
            ):
                continue
            if reporting_errors and re.match(
                r"sqlx::error::(?:DatabaseError|ErrorKind)\b", masked[match.start():]
            ):
                continue
            if (kind == "Error" and relative in {
                    "crates/ingestion/src/budget_sampler/mirror.rs",
                    "crates/ingestion/src/budget_sampler/mirror_rows.rs"}
                    and re.match(r"\s*::\s*RowNotFound\b", masked[match.end():])):
                continue
            # Typed CP quota arrays need the composite-codec derive. This
            # exact type path cannot construct or execute a database query.
            if (kind == "Type"
                    and relative == "crates/ingestion/src/budget_sampler/mirror_rows.rs"
                    and re.search(r"#\[derive\([^\]]*$", masked[:match.start()])
                    and re.match(r"\s*[,)]", masked[match.end():])):
                continue
            if kind in {"PgPool", "Transaction", "Postgres"} and not re.match(
                r"\s*(?:::|\()", masked[match.end() :]
            ):
                continue
            if kind not in {"query", "migrate"} or match.group() != f"sqlx::{kind}":
                raise ValueError(
                    f"unsupported SQLx source boundary reference: {path}/{kind}"
                )
            call = re.match(r"(!?)\s*\(", masked[match.end() :])
            if call is None or (kind == "migrate" and call.group(1) != "!"):
                raise ValueError(
                    f"unconsumed SQLx constructor/reference: {path}/{kind}"
                )
            literal = re.match(r'\s*"([^"\\]*)"', text[match.end() + call.end() :])
            if literal is None:
                raise ValueError(f"nonliteral/unsupported SQLx call: {path}/{kind}")
            suffix = text[match.end() + call.end() + literal.end() :]
            delimiter = (
                r"\s*[,)]" if kind == "query" and call.group(1) == "!" else r"\s*\)"
            )
            if re.match(delimiter, suffix) is None:
                raise ValueError(
                    f"unconsumed SQLx literal/execution expression: {path}/{kind}"
                )
            item = (str(path.relative_to(policy_module.ROOT)), literal.group(1))
            if kind == "query" and not journal and re.search(r"\bjournal\.", item[1]):
                raise ValueError(f"journal SQL outside the registered writer module: {path}")
            (writer if journal else queries if kind == "query" else migrators).append(item)
    if sorted(migrators) != sorted(REGISTERED_MIGRATORS):
        raise ValueError(f"unregistered SQLx migration calls: {migrators}")
    return sorted(queries), sorted(writer)


def migrator_registry_controls() -> None:
    """Substituted set, duplicate migrate! and an extra migrator module are rejected.

    Runs on a throwaway source tree by swapping policy_module.ROOT; the real
    tree is never modified. The clean throwaway tree must pass first.
    """
    import tempfile

    sources = {path: f'pub fn migrator() {{ let _ = sqlx::migrate!("{target}"); }}\n'
               for path, target in REGISTERED_MIGRATORS}
    variants = {
        "substituted migration set": {**sources, "crates/ingestion/src/migrations.rs":
            'pub fn migrator() { let _ = sqlx::migrate!("../../migrations/postgres"); }\n'},
        "duplicate migrate!": {**sources, "crates/ingestion/src/migrations.rs":
            sources["crates/ingestion/src/migrations.rs"] * 2},
        "extra migrator module": {**sources, "crates/ingestion/src/other.rs":
            'pub fn other() { let _ = sqlx::migrate!("../../migrations/journal"); }\n'},
    }
    saved_root = policy_module.ROOT
    try:
        for label, files in (("clean registry", sources), *variants.items()):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                for path, text in files.items():
                    (root / path).parent.mkdir(parents=True, exist_ok=True)
                    (root / path).write_text(text)
                policy_module.ROOT = root
                if label == "clean registry":
                    assert application_queries() == [], "clean migrator registry must pass"
                    continue
                try:
                    application_queries()
                except ValueError as error:
                    assert "unregistered SQLx migration calls" in str(error), f"{label}: {error}"
                else:
                    raise AssertionError(f"negative control accepted: {label}")
    finally:
        policy_module.ROOT = saved_root


def journal_writer_controls() -> None:
    """Unregistered writer SQL, journal SQL elsewhere and a leaked import are rejected."""
    import tempfile

    migrators = {path: f'pub fn migrator() {{ let _ = sqlx::migrate!("{target}"); }}\n' for path, target in REGISTERED_MIGRATORS}
    module = JOURNAL_WRITER_MODULE + "sql.rs"
    registered = 'use sqlx::pool::PoolConnection;\npub async fn f() { sqlx::query("SELECT journal.lock_keys($1::bigint[])"); }\n'
    variants = {
        "unregistered writer SQL": ({**migrators, module: registered + 'pub fn g() { sqlx::query("SELECT 2"); }\n'}, "registry"),
        "journal SQL outside the writer module": ({**migrators, module: registered, "crates/ingestion/src/other.rs":
            'pub fn g() { sqlx::query("SELECT journal.standby_flush_lsn()::text"); }\n'}, "outside the registered writer module"),
        "writer import outside the module": ({**migrators, module: registered, "crates/storage/src/leak.rs":
            "use sqlx::pool::PoolConnection;\n"}, "unsupported SQLx source boundary import"),
        "unregistered guard SQL": ({**migrators, module: registered, JOURNAL_GUARD_MODULE + "sql.rs":
            'pub fn g() { sqlx::query("ALTER SYSTEM SET synchronous_standby_names = \'\'"); }\n'}, "guard_queries SQL literals differ"),
        "unregistered sampler SQL": ({**migrators, module: registered, JOURNAL_SAMPLER_MODULE + "sql.rs":
            'pub fn g() { sqlx::query("SELECT * FROM journal.key_stats()"); }\n'}, "sampler_queries SQL literals differ"),
        "sampler import outside the module": ({**migrators, module: registered, "crates/storage/src/leak.rs":
            "use sqlx::PgConnection;\n"}, "unsupported SQLx source boundary import"),
        "unregistered processing SQL": ({**migrators, module: registered, JOURNAL_PROCESSING_MODULE + "cas.rs":
            'pub fn g() { sqlx::query("SELECT journal.commit_processing($1)"); }\n'}, "processing_queries SQL literals differ"),
        "unregistered purge SQL": ({**migrators, module: registered, JOURNAL_PURGE_MODULE + "sql.rs":
            'pub fn g() { sqlx::query("SELECT journal.purge_count($1, $2, $3, $4, $5)"); }\n'}, "purge_queries SQL literals differ"),
        "purge SQL outside the purge module": ({**migrators, module: registered, "crates/processing/src/deletion/other.rs":
            'pub fn g() { sqlx::query("SELECT journal.purge_count($1, $2, $3, $4, $5)"); }\n'}, "outside the registered writer module"),
        "unregistered restore SQL": ({**migrators, module: registered, JOURNAL_RESTORE_MODULE + "sql.rs":
            'pub fn g() { sqlx::query("SELECT journal.processing_leader_try_failover()"); }\n'}, "restore_queries SQL literals differ"),
        "restore SQL outside the restore module": ({**migrators, module: registered, "crates/ops/src/restore/other.rs":
            'pub fn g() { sqlx::query("SELECT journal.processing_leader_try_failover()"); }\n'}, "outside the registered writer module"),
        "restore import outside the module": ({**migrators, module: registered, "crates/ops/src/leak.rs":
            "use sqlx::postgres::PgRow;\nuse sqlx::PgConnection;\n"}, "unsupported SQLx source boundary import"),
    }
    registry = {"writer_queries": [[module, "SELECT journal.lock_keys($1::bigint[])"]]}
    saved_root = policy_module.ROOT
    try:
        for label, (files, reason) in (("clean writer registry", (migrators | {module: registered}, "")), *variants.items()):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                for path, text in {**files, "scripts/ci/journal_policy.json": json.dumps(registry)}.items():
                    (root / path).parent.mkdir(parents=True, exist_ok=True)
                    (root / path).write_text(text)
                policy_module.ROOT = root
                if not reason:
                    assert check_journal_writer() == 1, "clean writer registry must pass"
                    continue
                try:
                    check_journal_writer()
                except ValueError as error:
                    assert reason in str(error), f"{label}: {error}"
                else:
                    raise AssertionError(f"negative control accepted: {label}")
    finally:
        policy_module.ROOT = saved_root


def catalog_grants(policy: dict, manifest: dict) -> set[tuple[str, str, str, str]]:
    """Table grants plus SELECT on views, which is a separate grant set."""
    return policy_module.expand(policy, manifest) | policy_module.view_grants(policy)


def auth_catalog(policy: dict, manifest: dict, grants: set) -> None:
    """The auth SQL catalog and its SQLx descriptors; also the standalone mode
    of cp_auth_queries.py, so both run the same check."""
    # Every direct sqlx query in production Rust is either the dependency
    # probe or this explicitly named, parameterized G5 call. Nonliteral SQL
    # and new query constructors require a reviewed inventory extension.
    queries = application_queries()
    baseline = [
        ("crates/storage/src/postgres.rs", "SELECT 1"),
        (
            "crates/storage/src/registration.rs",
            "SELECT public.registration_request_expire($1)",
        ),
    ]
    auth_queries.check(queries, baseline, policy, manifest, grants)
    auth_queries.metadata(queries)


def run() -> None:
    policy, manifest = policy_module.load()
    grants = catalog_grants(policy, manifest)
    schema = policy_module.columns(manifest)
    changed = copy.deepcopy(manifest)
    changed["tables"]["user"]["columns"]["new_unclassified"] = "text"
    reject(lambda: policy_module.expand(policy, changed), "unknown column")
    changed_policy = copy.deepcopy(policy)
    changed_policy["grants"]["cp_janitor"]["export"]["S"] = "*"
    reject(lambda: policy_module.expand(changed_policy, manifest), "sensitive widening")
    model_parity.self_test()
    auth_queries.self_test()
    ready_access.self_test()
    model_parity.run()
    for path in (policy_module.ROOT / "migrations/postgres").glob("*.sql"):
        migration_lint(path.read_text())
    inventory = json.loads(
        (policy_module.ROOT / "scripts/ci/cp_ready_inventory.json").read_text()
    )
    # 1-03 stubs first, then each owner's ready-body migration replacing them
    # (1-05: 202611130006, 1-06: 202611130009, 2-29: 202611240001); last
    # definition is live.
    bodies = {}
    for path in sorted((policy_module.ROOT / "migrations/postgres").glob("*.up.sql")):
        functions_source = path.read_text()
        for name, body in re.findall(
            r"CREATE (?:OR REPLACE )?FUNCTION public\.(\w+)\(.*?AS \$function\$(.*?)\$function\$;",
            functions_source,
            re.S,
        ):
            bodies[name] = body
    fail_closed = inventory.get("fail_closed_functions", {})
    # 3-03 S7: ledger_restore_gap now has a ready body pinned under "functions";
    # no fail-closed stub remains.
    assert set(fail_closed) == set()
    for name, fixed in fail_closed.items():
        body = bodies[name]
        assert hashlib.sha256(body.encode()).hexdigest() == fixed["source_sha256"], name
        assert "0A000" in body and "function implementation is not available in this stage" in body and "RAISE EXCEPTION" in body, name
        assert not re.search(r"\b(?:SELECT|INSERT|UPDATE|DELETE|PERFORM|EXECUTE|nextval|public\.)\b", body, re.I), name
    actual_ready = {}
    for name, body in bodies.items():
        if name in inventory["functions"]:
            ready_access.check(name, body, inventory["functions"][name], policy)
            actual_ready[name] = hashlib.sha256(body.encode()).hexdigest()
    assert actual_ready == {
        name: item["source_sha256"] for name, item in inventory["functions"].items()
    }, "ready-body source inventory changed"
    schema_source = (
        policy_module.ROOT / "migrations/postgres/202611130001_cp_schema.up.sql"
    ).read_text()
    actual_views = {
        name: hashlib.sha256(body.encode()).hexdigest()
        for body, name in re.findall(
            r"(CREATE VIEW public\.(\w+).*?;)", schema_source, re.S
        )
    }
    # The two original view fingerprints remain their original migration
    # contracts; 2-03 additionally pins the extended plan and billing source,
    # 4-06 S19b the projection that keeps purged projects (LEFT JOIN).
    pinned_views = sorted((policy_module.ROOT / "migrations/postgres").glob("2026113000*.up.sql")) + [
        policy_module.ROOT / "migrations/postgres/202612160012_ingest_purged_project.up.sql"
    ]
    for path in pinned_views:
        for body, name in re.findall(r"(CREATE (?:OR REPLACE )?VIEW public\.(\w+).*?;)", path.read_text(), re.S):
            actual_views[name] = hashlib.sha256(body.encode()).hexdigest()
    assert actual_views == {
        name: item["source_sha256"] for name, item in inventory["views"].items()
    }, "view source inventory changed"
    auth_catalog(policy, manifest, grants)
    migrator_registry_controls()
    writer_count = check_journal_writer()
    journal_writer_controls()
    cancel_files = check_no_cancel()
    no_cancel_controls()
    copy_files = check_no_copy()
    no_copy_controls()
    for sql in (
        "ALTER TABLE public.visitor_salt SET LOGGED;",
        "TRUNCATE public.visitor_salt;",
        'VACUUM (FULL) public."visitor_salt";',
        "CREATE UNLOGGED TABLE other(id uuid);",
        "CREATE STATISTICS x ON email FROM public.user;",
    ):
        reject(lambda: migration_lint(sql), sql)
    print(
        f"cp-source: model parity, auth SQL self-tests; journal writer+guard+sampler+processing+purge+restore {writer_count} registered literals; no cancel path in {cancel_files} journal/CLI sources; no COPY in {copy_files} journal sources; 2 policy + 5 migration + 3 migrator-registry + 12 journal-module + 7 no-cancel + 3 no-copy negatives PASS"
    )


if __name__ == "__main__":
    run()
