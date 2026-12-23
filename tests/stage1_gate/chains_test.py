#!/usr/bin/env python3
"""Offline checks for the stage 1 major-closure chains restored in 1-10 (F-4).

Each test names the finding whose closure it pins: the repository state the
closure relies on (migrations, owner table, backlog cards, Caddyfile, threat
model) and the named tests that still carry each attributed candidate.
"""
from __future__ import annotations

import json
from types import SimpleNamespace
from unittest import mock
import re
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
CHAINS = runpy.run_path(str(HERE / "chains.py"))
MIGRATIONS = ROOT / "migrations/postgres"
STUB_MARKER = CHAINS["STUB_MARKER"]
# Merge commit after which each applied migration must stay byte-identical.
OWNER_MERGES = {"0001": "42bcdff6", "0002": "42bcdff6", "0003": "42bcdff6", "0004": "6da0fdaa",
                "0005": "a1c8f2a2", "0006": "a1c8f2a2", "0007": "a1c8f2a2", "0008": "56c647e5",
                "0009": "56c647e5", "0010": "56c647e5", "0011": "307a369a"}
MIGRATION_TICKETS = {"0001": "1-03", "0002": "1-03", "0003": "1-03", "0004": "1-04", "0005": "1-05", "0006": "1-05",
                     "0007": "1-05", "0008": "1-06", "0009": "1-06", "0010": "1-06", "0011": "1-16"}
# The one root commit of this repository: the public snapshot of the private history, in which
# every stage-1 migration is already applied. It stands in for the owner merges below.
SNAPSHOT_COMMIT = "d71adfcf83084348b8a1cc3245863f65e975543d"
FUNCTION = re.compile(r"CREATE (?:OR REPLACE )?FUNCTION public\.(\w+)\(.*?\$function\$;", re.S)


def text(relative: str) -> str:
    return (ROOT / relative).read_text(encoding="utf-8")


def git(*args: str, repo: Path = ROOT) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, timeout=30, check=False)


def owner_merge_resolves(merge: str) -> bool:
    return git("rev-parse", "--verify", "--quiet", f"{merge}^{{commit}}").returncode == 0


def stage1_blobs(commit: str, repo: Path = ROOT) -> dict[str, dict[str, tuple[str, str]]]:
    """version number (0001…0011) → {file name: (mode, blob id)} of the stage-1 files in a commit.

    Files are matched by the number in the name, never by the whole name, so a
    renamed file or a second file with the same number is visible."""
    found: dict[str, dict[str, tuple[str, str]]] = {number: {} for number in MIGRATION_TICKETS}
    listing = git("ls-tree", commit, "migrations/postgres/", repo=repo)
    if listing.returncode != 0:
        raise AssertionError(f"git tree needed for {commit}: {listing.stderr.strip()}")
    for line in listing.stdout.splitlines():
        meta, path = line.split("\t", 1)
        mode, _, blob = meta.split()
        name = Path(path).name
        number = name[8:12]
        if name.startswith("20261113") and number in found and name[12:13] == "_":
            found[number][name] = (mode, blob)
    return found


def snapshot_drift(repo: Path = ROOT, snapshot: str = SNAPSHOT_COMMIT) -> list[str]:
    """Stage-1 numbers whose files differ from the pinned snapshot commit.

    The stage-1 merges are commits of the private history; a repository that
    starts from a snapshot of it has them all applied already, so the pinned
    snapshot stands in for the merge. The baseline is keyed by number: a rename
    (with or without an edit), a deletion, a changed file or mode and a new
    file that reuses a number all differ. Every number present in the snapshot
    is checked, whether or not its file still exists. A shallow clone or a
    missing snapshot fails: the baseline must never be HEAD itself."""
    fetch_hint = "fetch full history (git fetch --unshallow) so the stage-1 snapshot commit is available"
    if git("rev-parse", "--is-shallow-repository", repo=repo).stdout.strip() != "false":
        raise AssertionError(f"shallow or unreadable repository: {fetch_hint}")
    if git("rev-parse", "--verify", "--quiet", f"{snapshot}^{{commit}}", repo=repo).returncode != 0:
        raise AssertionError(f"snapshot commit {snapshot} not found: {fetch_hint}")
    baseline = stage1_blobs(snapshot, repo)
    current = stage1_blobs("HEAD", repo)
    return [f"{number}: snapshot {sorted(blobs.items())}, HEAD {sorted(current[number].items())}"
            for number, blobs in baseline.items() if blobs and current[number] != blobs]


def migration_files() -> dict[str, Path]:
    """Stage-1 files only. Later dates reuse the four-digit suffix (0001)
    and must not replace the 20261113 migration of the same number."""
    return {
        path.name[8:12]: path
        for path in sorted(MIGRATIONS.glob("*.up.sql"))
        if path.name.startswith("20261113") and path.name[8:12] in MIGRATION_TICKETS
    }


def definitions() -> dict[str, list[tuple[str, bool]]]:
    """function → [(migration id, has ready body)] in apply order.

    The id is the full timestamp so a later date cannot hide a stage-1 file
    that shares the four-digit suffix.
    """
    found: dict[str, list[tuple[str, bool]]] = {}
    for path in sorted(MIGRATIONS.glob("*.up.sql")):
        number = path.name.split("_", 1)[0]
        for match in FUNCTION.finditer(path.read_text(encoding="utf-8")):
            found.setdefault(match.group(1), []).append((number, STUB_MARKER not in match.group(0)))
    return found


def stage1_definitions() -> dict[str, list[tuple[str, bool]]]:
    """Bodies whose first migration is a stage-1 file, keyed back to 0001…0011."""
    stage1 = {path.name.split("_", 1)[0]: path.name[8:12] for path in migration_files().values()}
    found = {}
    for name, bodies in definitions().items():
        if bodies[0][0] not in stage1:
            continue
        found[name] = [(stage1.get(number, number), ready) for number, ready in bodies]
    return found


def card(stage: int, ticket: str) -> str:
    body = text(f"docs/backlog/stage-{stage}.md")
    start = body.index(f"### {ticket} ")
    end = body.find("\n### ", start + 1)
    return body[start:end if end != -1 else len(body)]


def owner_rows() -> dict[str, set[str]]:
    model = text("docs/architecture/data-model.md")
    section = model[model.index("### Владельцы миграций по тикетам"):model.index("## Решения тикета 0-22")]
    return {match.group(1): set(re.findall(r"`([a-z_0-9]+)`", match.group(2)))
            for match in re.finditer(r"^\| (\d-\d\d) \| (.*) \|$", section, re.M)}


def header_ticket(path: Path) -> str | None:
    head = "\n".join(path.read_text(encoding="utf-8").splitlines()[:3])
    found = re.search(r"\b(1-\d\d)\b", head)
    return found.group(1) if found else None


class G1MigrationOwnership(unittest.TestCase):
    """G1: SQL owners, migration files and write scopes agree."""

    def test_migration_headers_name_their_ticket(self) -> None:
        files = migration_files()
        self.assertEqual(set(files), set(MIGRATION_TICKETS))
        for number, path in files.items():
            expected = None if MIGRATION_TICKETS[number] == "1-03" else MIGRATION_TICKETS[number]
            self.assertEqual(header_ticket(path), expected, path.name)

    def test_final_bodies_follow_the_owner_table(self) -> None:
        found = stage1_definitions()
        ready, future, later = CHAINS["READY_BODIES"], CHAINS["FUTURE_STUBS"], CHAINS["LATER_BODIES"]
        self.assertEqual(set(found), set(ready) | set(future) | set(later))
        for name, ticket in ready.items():
            bodies = found[name]
            if name in CHAINS["LATER_REWRITES"]:
                later_number, later_ticket = CHAINS["LATER_REWRITES"][name]
                self.assertEqual(bodies[-1], (later_number, True), f"{name} later rewrite in {later_number}")
                (path,) = MIGRATIONS.glob(f"{later_number}_*.up.sql")
                self.assertIn(later_ticket, path.read_text(encoding="utf-8").splitlines()[0], f"{path.name} names {later_ticket}")
                bodies = bodies[:-1]
            number, is_ready = bodies[-1]
            self.assertTrue(is_ready, f"{name} still a stub in {number}")
            if CHAINS["DOCUMENTED_REWRITES"].get(name) == number:
                self.assertIn(number, card(1, "1-06"), "0010 rewrite recorded in the 1-06 card")
                number = next(n for n, body in reversed(bodies[:-1]) if body)
            self.assertEqual(MIGRATION_TICKETS[number], ticket, f"{name} body owned by {ticket}")
        for name in future:
            self.assertTrue(all(not body for _, body in found[name]), f"{name} got a ready body in stage 1")
        for name, (number, ticket) in later.items():
            self.assertEqual(found[name][-1], (number, True), f"{name} ready body in {number}")
            self.assertTrue(all(not body for _, body in found[name][:-1]), f"{name} stayed a stub until {number}")
            (path,) = MIGRATIONS.glob(f"{number}_*.up.sql")
            self.assertIn(ticket, path.read_text(encoding="utf-8").splitlines()[0], f"{path.name} names {ticket}")

    def test_manifest_ready_flags_match_files(self) -> None:
        manifest = json.loads(text("migrations/postgres/schema_manifest.json"))
        flags = {item["name"]: item["ready"] for item in manifest["functions"]}
        self.assertEqual(flags, {name: bodies[-1][1] for name, bodies in definitions().items()})

    def test_owner_table_and_write_scopes(self) -> None:
        rows = owner_rows()
        self.assertLessEqual({"lifecycle_schedule", "lifecycle_cancel", "lifecycle_cancel_failed", "account_delete_request"}, rows["1-05"])
        self.assertIn("property_keys_delete_request", rows["1-06"])
        self.assertIn("email_suppression", rows["1-04"])
        for ticket in ("1-03", "1-04", "1-05", "1-06"):
            scope = re.search(r"\*\*Пишет:\*\*(.*)", card(1, ticket)).group(1)
            self.assertIn("migrations/postgres", scope, ticket)

    def test_every_later_migration_is_recorded_for_its_ticket(self) -> None:
        model = text("docs/architecture/data-model.md")
        for number, ticket in MIGRATION_TICKETS.items():
            if ticket in {"1-03", "1-04"}:
                continue
            recorded = number in card(1, ticket) or re.search(rf"{ticket}[^\n]*{number}", model)
            self.assertTrue(recorded, f"{number} ({ticket}) is not recorded in its card or the model")

    def test_suppression_table_only_in_its_migration(self) -> None:
        owners = [n for n, p in migration_files().items() if "CREATE TABLE public.email_suppression" in p.read_text(encoding="utf-8")]
        self.assertEqual(owners, ["0004"])

    def test_applied_migrations_unchanged_after_owner_merge(self) -> None:
        unresolved = []
        for number, path in migration_files().items():
            merge = OWNER_MERGES[number]
            if not owner_merge_resolves(merge):
                unresolved.append(number)
                continue
            result = git("log", "--format=%h", f"{merge}..HEAD", "--", str(path))
            self.assertEqual(result.returncode, 0, f"git history needed for {path.name}: {result.stderr.strip()}")
            self.assertEqual(result.stdout.strip(), "", f"{path.name} edited after merge {merge}")
        if unresolved:
            self.assertEqual(snapshot_drift(), [])


class SnapshotBaseline(unittest.TestCase):
    """The root-snapshot fallback, on a throwaway repository with the same file layout."""

    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.repo = Path(self.directory.name)
        self.git("init", "-q")
        self.migrations = self.repo / "migrations/postgres"
        self.migrations.mkdir(parents=True)
        for number in MIGRATION_TICKETS:
            for kind in ("up", "down"):
                (self.migrations / f"20261113{number}_name.{kind}.sql").write_text(f"-- {number} {kind}\n", encoding="utf-8")
        self.commit("snapshot")
        self.snapshot = git("rev-parse", "HEAD", repo=self.repo).stdout.strip()

    def git(self, *args: str) -> None:
        result = git("-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "commit.gpgsign=false", *args, repo=self.repo)
        self.assertEqual(result.returncode, 0, result.stderr)

    def commit(self, message: str) -> None:
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)

    def path(self, name: str) -> Path:
        return self.migrations / name

    def test_unchanged_tree_matches(self) -> None:
        self.assertEqual(snapshot_drift(self.repo, self.snapshot), [])
        self.path("202701010001_later.up.sql").write_text("-- a later migration\n", encoding="utf-8")
        self.commit("later migration with another date")
        self.assertEqual(snapshot_drift(self.repo, self.snapshot), [])

    def test_edit_is_drift(self) -> None:
        self.path("202611130004_name.up.sql").write_text("-- edited\n", encoding="utf-8")
        self.commit("edit")
        self.assertEqual(len(snapshot_drift(self.repo, self.snapshot)), 1)

    def test_rename_with_edit_is_drift(self) -> None:
        self.git("mv", "migrations/postgres/202611130005_name.up.sql", "migrations/postgres/202611130005_renamed.up.sql")
        self.path("202611130005_renamed.up.sql").write_text("-- edited\n", encoding="utf-8")
        self.commit("rename and edit")
        self.assertEqual(len(snapshot_drift(self.repo, self.snapshot)), 1)

    def test_rename_only_is_drift(self) -> None:
        self.git("mv", "migrations/postgres/202611130006_name.up.sql", "migrations/postgres/202611130006_renamed.up.sql")
        self.commit("rename")
        self.assertEqual(len(snapshot_drift(self.repo, self.snapshot)), 1)

    def test_deletion_and_readd_with_other_content_is_drift(self) -> None:
        path = self.path("202611130007_name.up.sql")
        self.git("rm", "-q", "migrations/postgres/202611130007_name.up.sql")
        self.commit("delete")
        self.assertEqual(len(snapshot_drift(self.repo, self.snapshot)), 1)
        path.write_text("-- other\n", encoding="utf-8")
        self.commit("re-add")
        self.assertEqual(len(snapshot_drift(self.repo, self.snapshot)), 1)

    def test_new_file_reusing_a_number_is_drift(self) -> None:
        self.path("202611130008_extra.up.sql").write_text("-- extra\n", encoding="utf-8")
        self.commit("extra")
        self.assertEqual(len(snapshot_drift(self.repo, self.snapshot)), 1)


    def test_deleted_migration_is_drift(self) -> None:
        self.git("rm", "-q", "migrations/postgres/202611130010_name.up.sql")
        self.commit("delete")
        self.assertEqual(len(snapshot_drift(self.repo, self.snapshot)), 1)

    def test_mode_change_is_drift(self) -> None:
        self.path("202611130011_name.up.sql").chmod(0o755)
        self.commit("mode")
        self.assertEqual(len(snapshot_drift(self.repo, self.snapshot)), 1)

    def test_second_root_with_doctored_migration_is_drift(self) -> None:
        self.git("checkout", "-q", "--orphan", "other")
        self.git("rm", "-rfq", ".")
        self.migrations.mkdir(parents=True, exist_ok=True)
        (self.migrations / "202611130004_name.up.sql").write_text("-- doctored\n", encoding="utf-8")
        self.commit("second root")
        self.git("checkout", "-q", self.snapshot)
        self.git("merge", "-q", "--allow-unrelated-histories", "-X", "theirs", "other", "-m", "merge")
        self.assertEqual(self.path("202611130004_name.up.sql").read_text(encoding="utf-8"), "-- doctored\n")
        self.assertTrue(snapshot_drift(self.repo, self.snapshot))

    def test_shallow_clone_fails_instead_of_passing(self) -> None:
        self.path("202701010002_later.up.sql").write_text("-- later\n", encoding="utf-8")
        self.commit("later")
        with tempfile.TemporaryDirectory() as parent:
            clone = Path(parent) / "clone"
            result = git("clone", "-q", "--depth", "1", self.repo.as_uri(), str(clone), repo=self.repo)
            self.assertEqual(result.returncode, 0, result.stderr)
            with self.assertRaisesRegex(AssertionError, "fetch full history"):
                snapshot_drift(clone, self.snapshot)

    def test_unresolvable_snapshot_fails_instead_of_passing(self) -> None:
        with self.assertRaisesRegex(AssertionError, "fetch full history"):
            snapshot_drift(self.repo, "0" * 40)


class G08ModelCompleteness(unittest.TestCase):
    """G-08: every control-plane table of the schema has an owner; the listed gaps exist."""

    def test_manifest_tables_have_owner_rows(self) -> None:
        tables = json.loads(text("migrations/postgres/schema_manifest.json"))["tables"]
        rows = owner_rows()
        for table in tables:
            if table == "email_suppression":
                creator = "1-04"
            elif table in rows["1-03"]:
                creator = "1-03"
            else:
                creator = next(ticket for ticket, names in rows.items() if table in names)
            self.assertIn(table, rows[creator], f"{table} lacks owner {creator}")

    def test_finding_gaps_are_in_schema_and_model(self) -> None:
        tables = json.loads(text("migrations/postgres/schema_manifest.json"))["tables"]
        model = text("docs/architecture/data-model.md")
        for table in ("authenticator", "auth_session", "notification_outbox", "frozen_day_digest", "data_gaps", "visitor_salt",
                      "one_time_token", "property_key_registry", "deletion_job", "export"):
            self.assertIn(table, tables)
            self.assertIn(f"`{table}`", model)
        for table, column in (("project_settings", "config_version"), ("user", "authz_version"), ("user", "failed_streak"),
                              ("authenticator", "pepper_kid"), ("project", "raw_floor_date")):
            self.assertIn(column, tables[table]["columns"], f"{table}.{column}")
        self.assertNotIn("password_hash", tables["user"]["columns"])
        self.assertNotIn("session", tables)


class G09BacklogRequirements(unittest.TestCase):
    """G-09: the stage 1 ADR requirements reached their cards and their CI."""

    def test_stage_one_cards_carry_the_requirements(self) -> None:
        expected = {
            "1-03": ("visitor_salt", "UNLOGGED", "maintenance_pause", "deletion_registry", "property_key_registry", "salt_rotator"),
            "1-02": ("cargo deny check", "schemathesis", "Garage"),
            "1-05": ("заморозка", "последнего owner", "API удаления организации и аккаунта"),
            "1-06": ("API удаления проекта", "настройки проекта"),
        }
        for ticket, needles in expected.items():
            for needle in needles:
                self.assertIn(needle, card(1, ticket), f"{ticket}: {needle}")
        self.assertNotIn("cargo audit", text("docs/backlog/stage-1.md"))
        self.assertIn("journal-pg` и контейнер `journal-guard` в compose — 2-01", card(1, "1-01"))

    def test_requirements_are_implemented_and_run(self) -> None:
        steps = text("scripts/ci/steps.sh")
        self.assertRegex(steps, r"step_deny\(\) \{[^}]*cargo deny --locked check")
        self.assertIn("step_schemathesis()", steps)
        self.assertIn("garage:", text("docker-compose.dev.yml"))
        manifest = json.loads(text("migrations/postgres/schema_manifest.json"))
        self.assertTrue(manifest["tables"]["visitor_salt"]["unlogged"])
        self.assertFalse(any(spec["unlogged"] for name, spec in manifest["tables"].items() if name != "visitor_salt"))
        self.assertIn("visitor_salt.salt", json.loads(text("scripts/ci/cp_policy.json"))["sensitive_reads"])


class G27N05IndependentGates(unittest.TestCase):
    """G-27 / N-05: payment, SDK and frontend-context checks have independent owners, after their subject exists."""

    def test_assignments(self) -> None:
        gate1, gate4, gate2, gate3 = card(1, "1-10"), card(4, "4-10"), card(2, "2-06"), card(3, "3-08")
        self.assertIn("Предварительная проверка контекста frontend", gate1)
        self.assertIn("в [4-10](stage-4.md#4-10-gate-этапа-4), когда есть настоящий API отчётов (N-05)", gate1)
        self.assertIn("Независимая проверка плана «Оплата» (G-27)", gate4)
        self.assertIn("Автор 4-04 эту проверку не делает", gate4)
        for item in ("фильтр по источнику и цель", "Back/Forward", "ответами в обратном порядке", "задержка обработки",
                     "Авторы 1-07, 4-01 и 4-02 эту проверку не делают"):
            self.assertIn(item, gate4)
        self.assertIn("Независимая проверка плана «SDK» (G-27)", gate2)
        self.assertIn("авторы 2-04 и 2-05 эту проверку не делают", gate2)
        self.assertIn("кроме тарифной части — она в 4-10", gate3)
        self.assertIn("4-01…4-09", gate4)

    def test_stage_one_context_specs_run_in_ci(self) -> None:
        self.assertTrue((ROOT / "frontend/e2e-live/gate-context.live.spec.ts").is_file())
        steps = text("scripts/ci/steps.sh")
        self.assertIn("gate_context_specs", steps)
        self.assertIn("for gate_spec in frontend/e2e-live/gate-*.live.spec.ts", steps)


class N20N310RetainedData(unittest.TestCase):
    """N-20 / N3-10: the retained-after-deletion list names every remainder."""

    def test_lifecycle_list(self) -> None:
        body = text("docs/contracts/lifecycle.md")
        section = body[body.index("## Что остаётся после удаления"):body.index("**У субпроцессоров**")]
        for needle in ("Ссылка на клиента у провайдера", "`plan_window_credit`", "`quota_anomaly`", "`quota_usage`", "`webhook_inbox`",
                       "`provider_outbox`", "`operator_event`", "`deletion_job`", "`lifecycle_event`", "`registry_hold`", "`plan_version`",
                       "`checkout`", "`subscription`", "у удалённого ключа свойства — ещё имя ключа",
                       "Backend keys проекта: id, префикс, хеш секрета, последние 4 символа, даты, причина отзыва; без имени ключа и автора"):
            self.assertIn(needle, section)
        self.assertIn("**У субпроцессоров**", body)

    def test_model_and_purge_owner(self) -> None:
        model = text("docs/architecture/data-model.md")
        self.assertRegex(model, r"На `control_plane_purge` проекта обнуляются `name` и `created_by`")
        self.assertIn("у `backend_key` и `public_identifier` обнуляются `name` и `created_by`, строки остаются revoked", card(4, "4-06"))
        columns = json.loads(text("migrations/postgres/schema_manifest.json"))["tables"]
        self.assertNotIn("name", columns["public_identifier"]["columns"])


class N314DeletedLetter(unittest.TestCase):
    """N3-14: stage 1 holds the recipient columns; 4-06 owns the fence snapshot and its runtime test."""

    def test_columns_grants_and_owner(self) -> None:
        schema = text("migrations/postgres/202611130001_cp_schema.up.sql")
        self.assertIn("notify_user_ids uuid[],", schema)
        self.assertIn("target_name text,", schema)
        grants = text("migrations/postgres/202611130003_cp_grants.up.sql")
        self.assertIn('GRANT UPDATE ("last_error", "target_name") ON TABLE public."deletion_job" TO "cp_janitor";', grants)
        # The fence (4-06, cp_deletion_runner) writes the snapshot; no stage 1 role may write it early.
        self.assertNotRegex(grants, r'GRANT (?:INSERT|UPDATE) \([^)]*"notify_user_ids"')
        self.assertIn("Тест: письмо доходит, хотя членств к этому моменту нет", card(4, "4-06"))


class G17Audit(unittest.TestCase):
    """G-17: the normative audit checks the live chain covers."""

    def test_norm(self) -> None:
        adr = text("docs/adr/0003-dashboard-auth-sessions.md")
        self.assertIn("owner организации A не видит входов своего участника", adr)
        self.assertIn("1000 неудач на один аккаунт за час — одна строка", adr)
        self.assertIn("отключение после 100 неудач", adr)
        credentials = text("crates/storage/src/auth/credentials.rs")
        self.assertIn("ON CONFLICT (user_id,action,hour_utc)", credentials)
        self.assertIn("failed_streak >= 100", credentials)


class G18ThreatModel(unittest.TestCase):
    """G-18: the threat model carries the missing rows and assets; production HSTS is long-lived."""

    def test_rows_and_assets(self) -> None:
        model = text("docs/architecture/threat-model.md")
        for needle in ("XSS в кабинете", "Захват аккаунта owner и удаление организации или проекта", "Ключи S3 и пароль шифра pgBackRest",
                       "аккаунта хостинга", "break-glass", "Email-провайдер", "CSV-инъекция", "соль visitor", "ключи HMAC", "pepper",
                       "Резервные копии"):
            self.assertIn(needle, model)

    def test_hsts_per_environment(self) -> None:
        caddy = text("config/caddy/Caddyfile")
        self.assertIn('(hsts_production) {\n\theader Strict-Transport-Security "max-age=63072000"', caddy)
        app = caddy[caddy.index("https://{$METRILARK_APP_HOST"):]
        self.assertIn("import hsts_{$METRILARK_ENV}", app[:200])


class G19IngestPreflight(unittest.TestCase):
    """G-19: the static preflight removes credentials; the live chain proves the response."""

    def test_caddyfile(self) -> None:
        caddy = text("config/caddy/Caddyfile")
        shared = caddy[caddy.index("(ingest_headers) {"):caddy.index("# Tracker script headers")]
        self.assertIn("-Access-Control-Allow-Credentials", shared)
        block = caddy[caddy.index("handle @preflight {"):]
        self.assertIn("import ingest_headers", block[:120])


class AttributionCandidates(unittest.TestCase):
    """R8-major-A/B and 1-05 review majors: every candidate fix keeps a named test in a required CI path."""

    R8 = {"email_redaction_covers_all_ascii_atext_punctuation_and_routes": "emails.rs",
          "container_context_cannot_launder_span_names": "writer_shapes.rs",
          "native_span_names_require_clear_snake_case": "writer_shapes.rs",
          "timestamps_require_ascii_utc_calendar_values": "writer_shapes.rs"}
    REVIEWED = {
        "detached cancel PUT/COMMIT/recovery": ("cancel_recovery.rs", ("aborted_request", "commit_failure")),
        "users before advisory lock": ("lifecycle_races.rs", ("user_before_sequence",)),
        "1 s lock_timeout": ("cancel_recovery.rs", ("lock_timeouts",)),
        "sole_owner after organization locks": ("lifecycle_races.rs", ("transfer_before_delete",)),
        "concurrent deleteMe": ("lifecycle_races.rs", ("concurrent_account_delete",)),
        "project cancel needs active organization": ("lifecycle_races.rs", ("project_cancel_requires_active_parent",)),
        "invitation scrub 30-90 days": ("retention.rs", ("invitation_scrub_window",)),
        "already-member accept closes": ("invitation_accept.rs", ("already_member",)),
        "owner assign membership cap": ("owner_assign.rs", ("membership_limit", "promotion_at_membership_limit", "concurrent_membership_limit")),
        "owner assign hold": ("owner_assign.rs", ("refusals",)),
        "no-op transfer audit": ("mod.rs", ("transfer_to_owner_is_noop",)),
    }

    def test_round8_candidates_are_required_logging_tests(self) -> None:
        runner = text("scripts/ci/log_canary.py")
        for name, file in self.R8.items():
            self.assertIn(f"fn {name}(", text(f"crates/core/src/telemetry/privacy_tests/{file}"))
            self.assertIn(name, runner)
        self.assertIn("ревьюер нашёл две major и две minor findings", text("docs/reviews/stage-1-redaction.md"))

    def test_reviewed_candidates_are_wired_into_get_safety(self) -> None:
        suite = text("crates/storage/tests/tenancy_persistence.rs")
        cases = ROOT / "crates/storage/tests/tenancy_cases"
        accept = (cases / "invitation_accept.rs").read_text(encoding="utf-8")
        for candidate, (file, names) in self.REVIEWED.items():
            source = (cases / file).read_text(encoding="utf-8")
            for name in names:
                self.assertRegex(source, rf"async fn {name}\(", candidate)
                wired = name in suite or (name == "already_member" and "new_and_existing_users" in suite
                                          and "already_member(w" in accept)
                self.assertTrue(wired, f"{candidate}: {name} not run by tenancy_persistence")
        self.assertIn("fn lifecycle_outages_include_retry_after()", text("crates/api/src/authz.rs"))
        self.assertIn('"tenancy_persistence"', text("scripts/ci/auth_ci.py"))


class G17BackgroundWrites(unittest.TestCase):
    def audit(self, *, delay: float = 0.2, missing: bool = False, forbidden: str = "",
              forbidden_delay: float = 5.0, capability: str | None = "true",
              backend_count: str | None = None) -> float:
        now = 0.0
        counts = {"member": 0, "disabled": 0}
        pending: tuple[tuple[float, str], ...] = ()
        is_disabled, notices, extra = False, 0, 0

        def settle() -> None:
            nonlocal is_disabled, notices, extra, counts, pending
            for due, kind in pending:
                if due > now:
                    continue
                if kind == "notice":
                    notices += 1
                elif kind == "unknown":
                    extra += 1
                else:
                    counts = {**counts, kind: counts[kind] + 1}
                    if kind == "disabled":
                        is_disabled, notices = True, 1
            pending = tuple(item for item in pending if item[0] > now)

        def sql(query: str) -> str:
            nonlocal counts
            settle()
            if "pg_has_role" in query:
                self.assertGreaterEqual(now, 5.7)
                return capability
            if "pg_stat_activity" in query:
                return str(len(pending)) if backend_count is None else backend_count
            if "UPDATE public.account_event SET count=999" in query:
                counts = {**counts, "member": 999}
            if "public.authenticator a" in query:
                return "true,100" if is_disabled else "false,99"
            if "public.notification_outbox" in query:
                return str(notices)
            if "public.audit_event" in query:
                return "0"
            if "FROM public.account_event" in query:
                if "user_id='member'" in query or "user_id='disabled'" in query:
                    count = counts["member" if "user_id='member'" in query else "disabled"]
                    return f"{int(count > 0)},{count}"
                return f"{sum(value > 0 for value in counts.values()) + extra},{sum(counts.values()) + extra}"
            return ""

        def request(method: str, path: str, *args: object) -> object:
            settle()
            if "security-events" in path:
                return {"items": [{"kind": "login.succeeded"}, *(
                    [{"kind": "login.failed", "count": counts["member"]}] if counts["member"] else [])]}
            return {"items": []}

        def login(actor: object, email: str, password: str, status: int) -> dict[str, str]:
            nonlocal pending
            if status == 401:
                kind = "member" if email == "member" else "disabled" if email == "disabled" else "unknown"
                if kind == "unknown" or (kind == "disabled" and is_disabled):
                    if forbidden == kind or (kind == "disabled" and forbidden == "notice"):
                        pending = (*pending, (now + forbidden_delay, forbidden))
                elif not missing:
                    pending = (*pending, (now + delay, kind))
            return {"code": "unauthorized"}

        def sleep(seconds: float) -> None:
            nonlocal now
            now += seconds

        actor = SimpleNamespace(email="member", request=request)
        disabled = SimpleNamespace(email="disabled")
        support = {"Client": lambda stack: object(), "PASSWORD": "fixture",
                   "assert_equal": lambda actual, expected, *args: self.assertEqual(actual, expected)}
        fixture = {"owner": actor, "org_uuid": "org", "base": "/org", "tag": "fixture"}
        with mock.patch.dict(CHAINS["failed_login_audit"].__globals__, login=login,
                             seed_user=mock.Mock(side_effect=((actor, "member"), (disabled, "disabled")))), \
             mock.patch("time.monotonic", side_effect=lambda: now), mock.patch("time.sleep", side_effect=sleep):
            CHAINS["failed_login_audit"](SimpleNamespace(sql=sql), fixture, support)
        return now

    def test_delayed_writes_settle_before_baselines_and_negative_window(self) -> None:
        self.assertGreaterEqual(self.audit(), 5.7)

    def test_missing_write_times_out_with_counts_only(self) -> None:
        with self.assertRaisesRegex(AssertionError, r"timeout.*expected.*2.*last observed") as caught:
            self.audit(missing=True)
        self.assertNotIn("login.succeeded", str(caught.exception))
        self.assertNotIn("@", str(caught.exception))

    def test_late_forbidden_write_near_end_of_window_fails(self) -> None:
        for kind in ("disabled", "unknown", "notice"):
            with self.subTest(kind=kind), self.assertRaisesRegex(AssertionError, "stability.*expected.*last observed"):
                self.audit(forbidden=kind)

    def test_forbidden_commit_after_stability_window_fails_final_counts(self) -> None:
        for kind in ("disabled", "unknown", "notice"):
            with self.subTest(kind=kind), self.assertRaisesRegex(AssertionError, "final.*expected.*last observed"):
                self.audit(forbidden=kind, forbidden_delay=6.0)

    def test_stuck_backend_times_out_with_counts_only(self) -> None:
        with self.assertRaisesRegex(AssertionError, r"backend barrier.*timeout.*expected 0; last observed 1") as caught:
            self.audit(backend_count="1")
        self.assertNotIn("@", str(caught.exception))

    def test_missing_or_invalid_statistics_capability_fails_closed(self) -> None:
        for capability in ("false", "", "t", "true\ntrue", None):
            with self.subTest(capability=capability), self.assertRaisesRegex(AssertionError, "statistics visibility"):
                self.audit(capability=capability)

    def test_backend_barrier_sql_scopes_visibility_and_counts_every_non_idle_state(self) -> None:
        sql = mock.Mock(side_effect=("true", "0"))
        CHAINS["await_failure_backends"](SimpleNamespace(sql=sql))
        capability, activity = (call.args[0] for call in sql.call_args_list)
        self.assertIn("rolsuper OR pg_has_role(current_user, 'pg_read_all_stats', 'USAGE')", capability)
        self.assertIn("WHERE rolname=current_user", capability)
        for predicate in ("state IS DISTINCT FROM 'idle'", "datname=current_database()",
                          "usename='cp_api'", "pid<>pg_backend_pid()"):
            self.assertIn(predicate, activity)

    def test_backend_barrier_rejects_invalid_counts_without_private_values(self) -> None:
        for value in ("", "-1", "0\n0", None, "private@example.test secret"):
            with self.subTest(value=value), self.assertRaisesRegex(AssertionError, "invalid non-idle count") as caught:
                CHAINS["await_failure_backends"](SimpleNamespace(sql=mock.Mock(side_effect=("true", value))))
            self.assertNotIn("private", str(caught.exception))
            self.assertNotIn("secret", str(caught.exception))

    def test_backend_barrier_query_errors_do_not_expose_diagnostics(self) -> None:
        for responses in ((subprocess.CalledProcessError(1, "psql", stderr="private@example.test secret"),),
                          ("true", subprocess.TimeoutExpired("psql", 20, output="private@example.test secret"))):
            with self.subTest(responses=responses), self.assertRaisesRegex(AssertionError, "check failed|query failed") as caught:
                CHAINS["await_failure_backends"](SimpleNamespace(sql=mock.Mock(side_effect=responses)))
            self.assertNotIn("private", str(caught.exception))
            self.assertNotIn("secret", str(caught.exception))

    def test_timeout_never_formats_unexpected_private_values(self) -> None:
        with mock.patch("time.monotonic", side_effect=(0, 0, 10)), mock.patch("time.sleep"):
            with self.assertRaisesRegex(AssertionError, "timeout.*expected 2; last observed <invalid count/state>") as caught:
                CHAINS["await_count_state"]("failure count", lambda: "private@example.test secret", "2")
        self.assertNotIn("private", str(caught.exception))
        self.assertNotIn("secret", str(caught.exception))

    def test_stability_checks_last_sample_at_the_deadline(self) -> None:
        with mock.patch("time.monotonic", side_effect=(0, 0, 5.1)), mock.patch("time.sleep"):
            with self.assertRaisesRegex(AssertionError, "stability.*expected 0; last observed 1"):
                CHAINS["await_count_state"]("forbidden row", mock.Mock(side_effect=("0", "1")), "0", stable=True)

    def test_slow_sample_crossing_deadline_requires_a_complete_final_read(self) -> None:
        with mock.patch("time.monotonic", side_effect=(0, 0, 5.1)), mock.patch("time.sleep"):
            with self.assertRaisesRegex(AssertionError, "stability.*expected 0; last observed 1"):
                CHAINS["await_count_state"]("forbidden row", mock.Mock(side_effect=("0", "0", "1")), "0", stable=True)


class G17ThousandBoundary(unittest.TestCase):
    def test_chain_fixture_markers_match_the_real_redactor_allowlist(self) -> None:
        support = runpy.run_path(str(HERE / "support.py"))
        owner = SimpleNamespace(user_id="usr_fixture", request=lambda *args: {"id": "org_fixture"})
        support = {**support, "person": lambda *args: owner, "fixture_uuid": lambda value: value}
        fixture = CHAINS["make_fixture"](None, support)
        self.assertTrue(fixture["tag"].isdigit())

    def test_seeded_999_plus_one_http_failure_stays_one_row(self) -> None:
        state = {"count": 2, "requests": 0}
        def sql(statement: str) -> str:
            if "UPDATE public.account_event SET count=999" in statement:
                state["count"] = 999
                return ""
            return "1," + str(state["count"])
        def login(*args: object) -> None:
            state["requests"] += 1
            state["count"] += 1
        support = {"assert_equal": lambda actual, expected, *args: self.assertEqual(actual, expected)}
        with mock.patch.dict(CHAINS["seeded_thousandth_failure"].__globals__, login=login):
            CHAINS["seeded_thousandth_failure"](SimpleNamespace(sql=sql), SimpleNamespace(email="fixture@example.test"),
                                                "00000000-0000-0000-0000-000000000001", support)
        self.assertEqual(state, {"count": 1000, "requests": 1})


if __name__ == "__main__":
    unittest.main()
