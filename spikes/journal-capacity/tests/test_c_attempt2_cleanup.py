"""Fail-closed relation-boundary tests; no live database or Docker access."""
import json
from pathlib import Path
import sys

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import c_attempt2_cleanup as cleanup
import c_freeze_v4_r2 as freeze

FIXTURE_ALLOWLIST = Path(__file__).parent / "fixtures/freeze-v4-fixtures.json"


@pytest.fixture(autouse=True)
def archived_allowlist(monkeypatch: pytest.MonkeyPatch) -> None:
    # The original allowlist lived in the archived results, which are not published.
    monkeypatch.setattr(cleanup, "ALLOWLIST", FIXTURE_ALLOWLIST)


@pytest.mark.parametrize("value", ["journal.foo", 'foo";DROP TABLE journal.x', "pg-toast", ""])
def test_identifier_rejects_unbounded_names(value: str) -> None:
    with pytest.raises(ValueError):
        cleanup.identifier(value)


def test_allowlist_is_exact_historical_300() -> None:
    assert len(cleanup.load_allowlist()) == 300


def test_allowlist_rejects_foreign_schema(monkeypatch, tmp_path: Path) -> None:
    original = json.loads(cleanup.ALLOWLIST.read_text())
    rows = original["existing_create_targets"]
    changed = [["journal", *rows[0][1:]], *rows[1:]]
    path = tmp_path / "allowlist.json"
    path.write_text(json.dumps({"existing_create_targets": changed}))
    monkeypatch.setattr(cleanup, "ALLOWLIST", path)
    with pytest.raises(ValueError, match="outside permitted"):
        cleanup.load_allowlist()


def test_toast_relations_are_not_exempt_from_allowlist() -> None:
    class Admin:
        def bound(self, query: str, values: list[str]) -> list[list[str]]:
            return [["journal_c210", "physical_event", "p", "10", "0"],
                    ["pg_toast", "pg_toast_10", "t", "11", "11"]]
    assert cleanup.outside_relations(Admin(), [["journal_c210", "physical_event", "p", "10"]]) == [
        ["pg_toast", "pg_toast_10", "t", "11", "11"]]


def test_off_allowlist_dependencies_block_before_any_drop(monkeypatch) -> None:
    allowed = cleanup.load_allowlist()
    rows = [[*row, str(index + 1), "0", "journal_owner", None, "0"]
            for index, row in enumerate(allowed)]
    unrelated = [["journal_c210", "dedup_event_key", "p", "9999", "0", "journal_owner", None, "0"]]
    class Admin:
        def __enter__(self):
            return self
        def __exit__(self, *_):
            pass
    class Quiet:
        def wait(self):
            pass
    monkeypatch.setattr(cleanup, "NamedPg", lambda **_: Admin())
    monkeypatch.setattr(cleanup, "preserved", lambda _: {"journal": "unchanged"})
    monkeypatch.setattr(cleanup, "relations", lambda _: rows + unrelated)
    def outside(admin, targets):
        assert targets == rows
        return [["pg_toast", "toast", "t"]]
    monkeypatch.setattr(cleanup, "outside_relations", outside)
    monkeypatch.setattr(cleanup, "fixtures", lambda: {"status": "FAIL", "existing_create_targets": [list(row) for row in allowed],
                                                   "schemas": [["journal_c210_witness", "journal_owner"]]})
    monkeypatch.setattr(cleanup, "execute", lambda *_: pytest.fail("SQL mutation attempted"))
    result = cleanup.cleanup(Quiet())
    assert result["status"] == "BLOCKED"
    assert result["drop_statements"] == []
    assert result["preserved_equal"] is True
    assert result["fresh_setup_conflict_count"] == 301
    assert result["unrelated_relations_equal"] is True
    assert result["unrelated_relations_before"] == unrelated
    assert not any("dedup_event_key" in sql for sql in result["planned_drop_statements"])
    assert len(result["blockers"]) == 1


def test_frozen_readiness_requires_fresh_seed_metadata() -> None:
    live = {name: {"status": "PASS"} for name in
            ("cleanup", "show", "binary_sessions", "fixtures", "full_seed")}
    live["stopped_volumes_preserved"] = True
    assert freeze.readiness_blockers(live) == ["current seed metadata missing"]
    assert freeze.readiness_blockers({**live, "seed_metadata": {"counts": "verified"}}) == []


def test_dependency_created_after_preflight_blocks_under_locks_and_rolls_back(monkeypatch) -> None:
    allowed = cleanup.load_allowlist()
    rows = [[*row, str(index + 1), "0", "journal_owner", None, "0"]
            for index, row in enumerate(allowed)]
    statements = []
    closure_checks = []
    class Admin:
        def __enter__(self):
            return self
        def __exit__(self, *_):
            pass
    class Quiet:
        def wait(self):
            pass
    def outside(admin, targets):
        closure_checks.append(list(statements))
        return [] if len(closure_checks) == 1 else [["pg_toast", "new_toast", "t", "99999", "99999"]]
    snapshot = {"journal": "unchanged", "schemas": [["1", "journal_c210", "journal_owner", None],
                ["2", "journal_c210_witness", "journal_owner", None]]}
    monkeypatch.setattr(cleanup, "NamedPg", lambda **_: Admin())
    monkeypatch.setattr(cleanup, "preserved", lambda _: snapshot)
    monkeypatch.setattr(cleanup, "relations", lambda _: rows)
    monkeypatch.setattr(cleanup, "outside_relations", outside)
    monkeypatch.setattr(cleanup, "fixtures", lambda: {"status": "FAIL", "existing_create_targets": [list(row) for row in allowed],
                                                   "schemas": [["journal_c210_witness", "journal_owner"]]})
    monkeypatch.setattr(cleanup, "execute", lambda _, sql: statements.append(sql))
    result = cleanup.cleanup(Quiet())
    assert result["status"] == "BLOCKED"
    assert result["drop_statements"] == []
    assert result["transaction_rolled_back"] is True
    assert "locked dependency closure" in result["blockers"][0]
    assert len(closure_checks) == 2 and closure_checks[0] == []
    assert any(sql.startswith("LOCK TABLE ") and sql.endswith(" IN ACCESS EXCLUSIVE MODE")
               for sql in closure_checks[1])
    assert statements[-1] == "ROLLBACK"
    assert not any(sql.startswith("DROP TABLE") or sql == "COMMIT" for sql in statements)
