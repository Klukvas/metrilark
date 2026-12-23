"""Pure helpers of the restore drill (4-07 S24): parsers of the real output shapes, the assertions, the
stand-identity guard, the report and the exit codes. No Docker, no network: scripts/ci/tests/restore_drill_test.py
runs all of it. The stand part is restore_drill_session.py; the entry point is restore_drill.py."""
from __future__ import annotations

import json
import re
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path

JOURNAL_MODE = "full"
RPO_LIMIT_SECONDS = 120
OLDEST_PG_COPY_DAYS = 22
STARTUP_REFUSAL = "processing_startup_refused"
# worker/src/main.rs:495-520: the reason of the refusal for `broken*` parts. The "no overlap checkpoint" branch
# (StartupError::Checkpoint) logs the same code WITHOUT a reason, so only this reason proves the unclean path.
UNCLEAN_REASON = "unclean_rollback_helper_unavailable"
SCENARIO_IDS = ("a", "b", "d")
REPLAY_SCENARIOS = ("b", "d")  # both move the journal cursor: never on one stand
STREAM = "main"  # config/default.toml:176
# processing/src/startup.rs:11, CHECKPOINT_OVERLAP = 10 minutes, in microseconds like the e2e (faults_runtime.rs:46).
OVERLAP_MICROS = 10 * 60 * 1_000_000
EXIT_PASS, EXIT_FAIL, EXIT_MANUAL, EXIT_REFUSED = 0, 1, 2, 3
STAND_PROJECT_PATTERN = re.compile(r"metrilark-stand-[0-9a-f]{12}")
STAND_ID_PATTERN = re.compile(r"[0-9a-f]{12}")
STATE_DIR_PREFIX = "restore-drill-full-"  # the name run_on_stand (steps.sh) gives the state dir of the full stand
MANUAL_PITR = ("control-plane-pitr.md, Действия 4-5: steps 3a, 5, 5a, 6, 10, 11a, 16 on the restored instance "
               "(the stand cannot attach it to the CLI logins)")
MANUAL_VERIFY = "restore-all-stores.md steps 7-9, 11, 16: `restore verify` check 7 (ledger) is unavailable until S23c"
REPLAY_STEPS = ("1", "12/before_replay", "12/after_replay", "13")
REPLAY_FIELDS = ("journal_events", "clickhouse_events", "lost_events", "duplicate_events", "cursor_before",
                 "cursor_after_rollback", "to_after_replay_seconds", "export_keys_shred_dry_run", "oldest_pg_copy_days")


class PreconditionError(RuntimeError):
    """The stand cannot give what the scenario needs (not a failed assertion): exit code 3."""


FAILURE_TAIL = 600
# An unterminated literal (output that ends inside it) is masked to the end too.
SECRET_LITERAL = re.compile(r"(PASSWORD\s+)'[^']*(?:'|$)", re.IGNORECASE)


def mask_secrets(text: str) -> str:
    """A role password literal masked. Always before any cut: a cut can keep the end of a literal
    without the `PASSWORD '` that identifies it."""
    return SECRET_LITERAL.sub(r"\1'[redacted]'", text)


def describe_error(error: BaseException) -> str:
    """One line for a «проблема»: the error and, for a failed child process, the tail of what it said on stderr
    (psql's ERROR line, compose's reason). A role password in a statement or argv is masked."""
    text = mask_secrets(f"{type(error).__name__}: {error}")
    stderr = getattr(error, "stderr", None)
    if isinstance(stderr, bytes):
        stderr = stderr.decode(errors="replace")
    if stderr and stderr.strip():
        text += f"; stderr: {mask_secrets(stderr.strip())[-FAILURE_TAIL:]}"
    return text


@dataclass(frozen=True)
class Scenario:
    id: str
    title: str
    journal_mode: str
    steps: tuple[str, ...]  # keys of step_moments(), in recorded order
    manual: tuple[str, ...]  # not scriptable here: reported, the run is not green
    fields: tuple[str, ...]


SCENARIOS: dict[str, Scenario] = {
    "a": Scenario("a", "control-plane PITR, RPO <= 2 min", JOURNAL_MODE, (), (MANUAL_PITR,),
                  ("target_at", "last_recovered_commit_at", "rpo_seconds", "archive_lag_seconds", "after_row_absent",
                   "export_keys_shred_dry_run", "oldest_pg_copy_days")),
    "b": Scenario("b", "ClickHouse copy + replay, zero loss", JOURNAL_MODE, REPLAY_STEPS, (MANUAL_VERIFY,),
                  REPLAY_FIELDS),
    "d": Scenario("d", "unclean ClickHouse: refusal, cursor rollback, replay", JOURNAL_MODE, REPLAY_STEPS,
                  (MANUAL_VERIFY,), ("refusal_code", "refusal_reason", "torn_parts", *REPLAY_FIELDS)),
}


def event_prefix(scenario_id: str) -> str:
    """One prefix per scenario, so the counts of one never include the events of another."""
    return f"restore-drill-{scenario_id}-"


def plan_scenarios(selected: Sequence[str] | None) -> list[Scenario]:
    wanted = set(selected or SCENARIO_IDS)
    return [SCENARIOS[key] for key in SCENARIO_IDS if key in wanted]


def plan_problems(scenarios: Sequence[Scenario]) -> list[str]:
    """b and d both run step 12 on the journal: b leaves its cursor and activation behind (before.rs
    matches_copy / refuse_after_replay), so d needs a stand of its own."""
    replay = [item.id for item in scenarios if item.id in REPLAY_SCENARIOS]
    return [f"scenarios {' and '.join(replay)} each need a stand of their own: run them in separate invocations"
            ] if len(replay) > 1 else []


def guard_problems(state_dir: Path, services: Mapping[str, str], stand_id: str | None) -> list[str]:
    """Why this state dir may not be touched. Checked before ANY side effect: the drill stops host processes,
    recreates control-pg, sets role passwords and truncates ClickHouse parts."""
    problems = []
    if not stand_id or not STAND_ID_PATTERN.fullmatch(stand_id):
        problems.append("--stand-id must be the 12 hex digits of the stand (STAND_ID in services.env)")
    project = services.get("STAND_PROJECT", "")
    if not STAND_PROJECT_PATTERN.fullmatch(project):
        problems.append(f"STAND_PROJECT {project!r} is not metrilark-stand-<12 hex>")
    if not state_dir.name.startswith(STATE_DIR_PREFIX):
        problems.append(f"the state dir is named {state_dir.name!r}, not {STATE_DIR_PREFIX}* (the stand of this drill)")
    if stand_id and services.get("STAND_ID") != stand_id:
        problems.append("--stand-id does not equal STAND_ID of the state dir")
    if project and services.get("STAND_ID") and project != f"metrilark-stand-{services['STAND_ID']}":
        problems.append("STAND_PROJECT does not belong to STAND_ID")
    recorded = services.get("STAND_STATE_DIR")
    if recorded is None or Path(recorded).resolve() != state_dir.resolve():
        problems.append("STAND_STATE_DIR of services.env is not this state dir")
    return problems


def parse_moment(value: str) -> datetime:
    moment = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if moment.tzinfo is None:
        raise ValueError(f"moment without a time zone: {value!r}")
    return moment.astimezone(timezone.utc)


def step_key(details: object) -> str | None:
    """The key of a `restore.run` row of `operator_event` (details = {"step", "result"}), or None for a row
    that records no finished step: pending rows of steps 12-14 (audit.rs:361-376), unknown shapes."""
    if not isinstance(details, Mapping) or not isinstance(details.get("step"), str):
        return None
    step, result = details["step"], details.get("result")
    if step not in ("12", "13", "14"):
        return step
    if not isinstance(result, Mapping) or result.get("complete") is not True or result.get("pending"):
        return None
    return f"12/{result.get('phase')}" if step == "12" else step


def step_moments(rows: Sequence[Mapping[str, object]]) -> dict[str, datetime]:
    """First moment of every finished restore.run step, from rows {at, action, details}."""
    moments: dict[str, datetime] = {}
    for row in sorted(rows, key=lambda item: parse_moment(str(item["at"]))):
        if row.get("action") != "restore.run":
            continue
        key = step_key(row.get("details"))
        if key is not None:
            moments.setdefault(key, parse_moment(str(row["at"])))
    return moments


def stopped_step_problems(rows: Sequence[Mapping[str, object]]) -> list[str]:
    """Step 12-14 rows that ended with complete=false and a code (the CLI stopped there)."""
    problems = []
    for row in rows:
        details = row.get("details")
        result = details.get("result") if isinstance(details, Mapping) else None
        if (isinstance(result, Mapping) and result.get("complete") is False and not result.get("pending")
                and result.get("code")):
            problems.append(f"step {details['step']} stopped with {result['code']}")  # type: ignore[index]
    return problems


def seconds_between(moments: Mapping[str, datetime], first: str, last: str) -> float | None:
    if first not in moments or last not in moments:
        return None
    return (moments[last] - moments[first]).total_seconds()


def step_problems(scenario: Scenario, moments: Mapping[str, datetime]) -> list[str]:
    problems = [f"({scenario.id}) operator_event has no finished restore.run step {step}"
                for step in scenario.steps if step not in moments]
    present = [step for step in scenario.steps if step in moments]
    for earlier, later in zip(present, present[1:]):
        if moments[later] < moments[earlier]:
            problems.append(f"({scenario.id}) step {later} is recorded before step {earlier}")
    return problems


def verify_summary(document: Mapping[str, object]) -> tuple[bool, dict[str, str]]:
    """`restore verify` stdout (verify/mod.rs:180-187): verified flag and check -> outcome(/code)."""
    checks = {}
    for entry in document.get("checks", []):  # type: ignore[union-attr]
        outcome = str(entry["outcome"])
        checks[str(entry["check"])] = f"{outcome}/{entry['code']}" if entry.get("code") else outcome
    return document.get("verified") is True, checks


def step12_summary(document: Mapping[str, object]) -> tuple[bool, str | None, dict[str, str]]:
    """The step 12 document (ch_run/report.rs:73-90): complete, stop code, sub-step name -> status."""
    steps = document.get("sub_steps", [])
    sub_steps = {str(item["name"]): str(item["status"]) for item in steps}  # type: ignore[union-attr]
    return document.get("complete") is True, document.get("code"), sub_steps  # type: ignore[return-value]


def last_json_with(text: str, key: str) -> dict:
    """The last stdout line that is a JSON object holding `key` (a CLI may log before its document)."""
    for line in reversed(text.splitlines()):
        try:
            document = json.loads(line)
        except ValueError:
            continue
        if isinstance(document, dict) and key in document:
            return document
    raise RuntimeError(f"no JSON object with {key!r} in the command output")


def log_code(line: str) -> tuple[str | None, str | None]:
    """(code, reason) of a JSON worker log line, top-level or under `fields` (staging_smoke.py:248-259)."""
    try:
        event = json.loads(line)
    except ValueError:
        return None, None
    if not isinstance(event, dict):
        return None, None
    nested = event.get("fields") if isinstance(event.get("fields"), dict) else {}
    return event.get("code") or nested.get("code"), event.get("reason") or nested.get("reason")


def refusal_in_log(log_text: str) -> tuple[str | None, str | None]:
    for line in log_text.splitlines():
        code, reason = log_code(line)
        if code == STARTUP_REFUSAL:
            return code, reason
    return None, None


@dataclass(frozen=True)
class Checkpoint:
    txid: int | None
    seq: int | None
    written_micros: int


def parse_checkpoints(text: str) -> list[Checkpoint]:
    """Rows of tests/e2e-golden/sql/checkpoints.ch.sql in TSV: kind, txid, seq, accepted, processed, written."""
    rows = []
    for line in text.splitlines():
        fields = line.split("\t")
        if len(fields) != 6:
            raise ValueError(f"unexpected checkpoint row {line!r}")
        position = [None if item == "\\N" else int(item) for item in fields[1:3]]
        rows.append(Checkpoint(position[0], position[1], int(fields[5])))
    return rows


def checkpoints_from_answer(text: str) -> list[Checkpoint]:
    """parse_checkpoints for a live answer: a malformed one is a stand problem (exit 3), not a failed assertion."""
    try:
        return parse_checkpoints(text)
    except ValueError as error:
        raise PreconditionError(f"malformed ingest_checkpoint answer from ClickHouse: {error}") from error


def overlap_checkpoint(rows: Sequence[Checkpoint]) -> Checkpoint | None:
    """The newest row written OVERLAP before the newest one: what the e2e picks (faults_runtime.rs:479-493) and
    startup.rs / overlap_checkpoint.ch.sql select. `rows` come ordered by written_at."""
    if not rows:
        return None
    newest = rows[-1].written_micros
    return next((row for row in reversed(rows) if row.written_micros <= newest - OVERLAP_MICROS), None)


def positioned_overlap(rows: Sequence[Checkpoint]) -> Checkpoint | None:
    """overlap_checkpoint once it carries a journal position. Right after the worker starts, the row 10 min
    back can be the bootstrap one (no txid/seq) that the tear and step 12 cannot use; the worker writes a
    checkpoint at least every 5 s (processing/src/batch.rs EMPTY_CHECKPOINT), so waiting moves the overlap
    onto a positioned row. The product's rule is the same; the drill only waits longer for it."""
    overlap = overlap_checkpoint(rows)
    if overlap is None or overlap.txid is None or overlap.seq is None:
        return None
    return overlap


ENVIRONMENT_PASSTHROUGH = ("PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "DOCKER_HOST", "DOCKER_CONFIG", "DOCKER_CONTEXT")
WAL_NAME = re.compile(r"[0-9A-F]{24}")


def allowed_environment(source: Mapping[str, str], extra: Mapping[str, str]) -> dict[str, str]:
    """An explicit environment for a child process: a short allow-list of `source`, then `extra`. Nothing else of
    the developer's shell (tokens, cloud keys, METRILARK_* of another stack) reaches the drill's children."""
    return {**{key: source[key] for key in ENVIRONMENT_PASSTHROUGH if key in source}, **extra}


def wal_reached(archived: str, wanted: str) -> bool:
    """True once pg_stat_archiver.last_archived_wal is the segment `wanted` or a later one of its timeline."""
    return bool(WAL_NAME.fullmatch(archived) and WAL_NAME.fullmatch(wanted)) and archived >= wanted


def rpo_problems(target: datetime, last_recovered_commit: datetime | None) -> list[str]:
    if last_recovered_commit is None:
        return ["(a) the restored cluster holds no canary row: RPO is unbounded"]
    if last_recovered_commit > target:
        return ["(a) the restored cluster holds a canary row newer than the target moment"]
    rpo = (target - last_recovered_commit).total_seconds()
    return [f"(a) RPO {rpo:.0f} s exceeds {RPO_LIMIT_SECONDS} s"] if rpo > RPO_LIMIT_SECONDS else []


def archive_lag_problems(lag_seconds: float | None) -> list[str]:
    """The real exposure: a commit is lost with the primary until the archiver has shipped its WAL
    (archive_timeout=60s, control-pg-start.sh:56), with no forced switch."""
    if lag_seconds is None:
        return [f"(a) the archiver did not catch up on its own within the wait: lag above {RPO_LIMIT_SECONDS} s"]
    if lag_seconds > RPO_LIMIT_SECONDS:
        return [f"(a) archive lag {lag_seconds:.0f} s exceeds {RPO_LIMIT_SECONDS} s"]
    return []


def reconcile_problems(label: str, journal_ids: Sequence[str],
                       clickhouse_ids: Mapping[str, Sequence[str]]) -> list[str]:
    """No loss (journal ids minus ClickHouse ids), nothing foreign, and no duplicate after FINAL. The product counts
    ReplacingMergeTree rows with FINAL (verify/canary.ch.sql, e2e membership.ch.sql), so a row twice after FINAL
    in one table is a real duplicate; before it, parts may still hold both versions."""
    if not journal_ids:
        return [f"({label}) the journal holds no canary events: the comparison proves nothing"]
    wanted, present = set(journal_ids), {item for ids in clickhouse_ids.values() for item in ids}
    problems = []
    if lost := sorted(wanted - present):
        problems.append(f"({label}) loss: {len(lost)} of {len(wanted)} journal events missing in ClickHouse, "
                        f"e.g. {lost[:3]}")
    if foreign := sorted(present - wanted):
        problems.append(f"({label}) {len(foreign)} ClickHouse events are not in the journal, e.g. {foreign[:3]}")
    for table, ids in clickhouse_ids.items():
        if (twice := len(ids) - len(set(ids))) > 0:
            problems.append(f"({label}) {twice} duplicate event_id rows in {table} after FINAL")
    return problems


def shred_problems(label: str, dry_run_value: int) -> list[str]:
    return [] if dry_run_value == 0 else [f"({label}) export_keys_shred(dry_run) = {dry_run_value}, expected 0"]


def copy_age_problems(label: str, oldest_days: float | None) -> list[str]:
    if oldest_days is None:
        return [f"({label}) no full PG copy found in pgBackRest info"]
    if oldest_days > OLDEST_PG_COPY_DAYS:
        return [f"({label}) the oldest PG copy is {oldest_days:.1f} days old, expected <= {OLDEST_PG_COPY_DAYS}"]
    return []


def refusal_problems(refusal_code: str | None, reason: str | None) -> list[str]:
    if refusal_code != STARTUP_REFUSAL:
        return [f"(d) the worker did not refuse the unclean start with {STARTUP_REFUSAL} (got {refusal_code!r})"]
    if reason != UNCLEAN_REASON:
        return [f"(d) the refusal reason is {reason!r}, expected {UNCLEAN_REASON}: not the broken-parts branch"]
    return []


def cursor_rollback_problems(label: str, before: int | None, after: int | None) -> list[str]:
    if before is None or after is None:
        return [f"({label}) the journal cursor was not read before and after the rollback"]
    if after >= before:
        return [f"({label}) the journal cursor did not move back: seq {before} -> {after}"]
    return []


def step12_problems(label: str, documents: Sequence[Mapping[str, object]]) -> list[str]:
    """Both step 12 phases ended complete, and the loader/replay sub-steps are not failed or refused."""
    problems = []
    for document in documents:
        complete, code, sub_steps = step12_summary(document)
        if not complete:
            problems.append(f"({label}) step 12 {document.get('phase')} incomplete, code {code}")
        problems += [f"({label}) step 12 sub-step {name} {status}" for name, status in sub_steps.items()
                     if status in ("failed", "refused")]
    return problems


def journal_mode_problems(scenario: Scenario, mode: str) -> list[str]:
    if mode != scenario.journal_mode:
        return [f"({scenario.id}) journal mode {mode!r}, expected {scenario.journal_mode!r} (4-14 D-8)"]
    return []


def to_int(value: object) -> int:
    try:
        return int(str(value))
    except (TypeError, ValueError):
        return -1  # unreadable must fail every "= 0" assertion


def to_optional_int(value: object) -> int | None:
    return None if value is None else to_int(value)


def to_number(value: object) -> float | None:
    try:
        return float(str(value)) if value is not None else None
    except ValueError:
        return None


def pitr_problems(measured: Mapping[str, object]) -> list[str]:
    target, last = measured.get("target_at"), measured.get("last_recovered_commit_at")
    problems = (rpo_problems(parse_moment(str(target)), parse_moment(str(last)) if last else None)
                if target else ["(a) no target moment"])
    problems += archive_lag_problems(to_number(measured.get("archive_lag_seconds")))
    if measured.get("after_row_absent") is not True:
        problems.append("(a) the canary row written after T is present: the restore went past T")
    return problems


def scenario_problems(scenario: Scenario, measured: Mapping[str, object],
                      moments: Mapping[str, datetime], rows: Sequence[Mapping[str, object]] = ()) -> list[str]:
    """Assertions of one scenario. A missing number is a problem, never a pass."""
    problems = journal_mode_problems(scenario, str(measured.get("journal_mode")))
    problems += step_problems(scenario, moments) + stopped_step_problems(rows)
    problems += shred_problems(scenario.id, to_int(measured.get("export_keys_shred_dry_run")))
    problems += copy_age_problems(scenario.id, to_number(measured.get("oldest_pg_copy_days")))
    if scenario.id == "a":
        return problems + pitr_problems(measured)
    problems += reconcile_problems(scenario.id, measured.get("journal_ids", []),  # type: ignore[arg-type]
                                   measured.get("clickhouse_ids", {}))  # type: ignore[arg-type]
    problems += cursor_rollback_problems(scenario.id, to_optional_int(measured.get("cursor_before")),
                                         to_optional_int(measured.get("cursor_after_rollback")))
    problems += step12_problems(scenario.id, measured.get("step12_documents", []))  # type: ignore[arg-type]
    if scenario.id == "d":
        problems += refusal_problems(measured.get("refusal_code"),  # type: ignore[arg-type]
                                     measured.get("refusal_reason"))  # type: ignore[arg-type]
    return problems


def derived_fields(scenario: Scenario, measured: Mapping[str, object],
                   moments: Mapping[str, datetime]) -> dict[str, object]:
    """Report numbers from operator_event moments; a new dict, inputs untouched."""
    hidden = ("step12_documents", "journal_ids", "clickhouse_ids")
    fields = {key: value for key, value in measured.items() if key not in hidden}
    for key, moment in moments.items():
        fields[f"step_{key.replace('/', '_')}_at"] = moment.isoformat()
    seconds = seconds_between(moments, "1", "12/after_replay")
    if seconds is not None:
        fields["to_after_replay_seconds"] = round(seconds, 1)
    if measured.get("target_at") and measured.get("last_recovered_commit_at"):
        gap = parse_moment(str(measured["target_at"])) - parse_moment(str(measured["last_recovered_commit_at"]))
        fields["rpo_seconds"] = round(gap.total_seconds(), 1)
    if "journal_ids" in measured:
        journal, tables = set(measured["journal_ids"]), measured.get("clickhouse_ids", {})  # type: ignore[arg-type]
        present = {item for ids in tables.values() for item in ids}  # type: ignore[union-attr]
        fields["journal_events"], fields["clickhouse_events"] = len(journal), len(present)
        fields["lost_events"] = len(journal - present)
        fields["duplicate_events"] = sum(len(ids) - len(set(ids))  # type: ignore[union-attr]
                                         for ids in tables.values())  # type: ignore[union-attr]
    return fields


def verdict(result: Mapping[str, object]) -> str:
    if result.get("precondition"):
        return "REFUSED"
    return "FAIL" if result["problems"] else ("MANUAL" if result["manual"] else "PASS")


def render_report(results: Sequence[Mapping[str, object]]) -> str:
    """Markdown for docs/reviews/4-07-restore-drill.md: one block per scenario; local time, not a target."""
    lines = ["Локальное время, не цель (цели RPO/RTO проверяют 5-03 и 6-01).", ""]
    for result in results:
        scenario = SCENARIOS[str(result["scenario"])]
        fields = result["fields"] if isinstance(result["fields"], Mapping) else {}
        lines += [f"### ({scenario.id}) {scenario.title}: {verdict(result)}", "",
                  "| Поле | Значение |", "| --- | --- |"]
        lines += [f"| {name} | {fields.get(name, 'нет данных')} |" for name in scenario.fields]
        lines += [f"- проблема: {problem}" for problem in result["problems"]]  # type: ignore[union-attr]
        lines += [f"- не выполнено вручную: {step}"  # type: ignore[union-attr]
                  for step in result["manual"]]  # type: ignore[union-attr]
        lines.append("")
    return "\n".join(lines)


def exit_code(results: Sequence[Mapping[str, object]]) -> int:
    """0 every automated assertion passed and no manual step is pending; 2 they passed, manual steps are pending;
    1 an assertion failed; 3 a precondition could not be met (nothing was measured there)."""
    if any(item.get("precondition") for item in results):
        return EXIT_REFUSED
    if any(item["problems"] for item in results):
        return EXIT_FAIL
    return EXIT_MANUAL if any(item["manual"] for item in results) else EXIT_PASS
