"""Export DTO fixtures of 4-06 S1 (dto/exports.json, `screen: 4-06`).

An export file has no file-level schema: the component follows from `operation`
(`ExportJob` for getExport/createExport, `ExportJobPage` for listExports). Each
case carries `context.stored` — the `export` row the body is read from:
`enc_identity` (is the key still there), `plaintext_size` and `size_bytes` (the
encrypted object, never shown). For listExports `stored` is keyed by job id.

What is recomputed (api.openapi.yaml `ExportJob`, data-model.md `export`):
* `error_code` only and always on `failed`; `timeout` at least 24 h after
  `created_at`; `too_large` only for a decrypted zip over 1 GiB;
* `finished_at` null exactly while `queued`/`running`, never before `created_at`;
* `expires_at` = `finished_at` + 7 days on `ready` and `expired`, else null;
* `size_bytes` = stored `plaintext_size` on `ready`/`expired`, else null, and
  never the size of the encrypted object;
* `ready` has its key and an `expires_at` after `now`; `expired` lost either;
* listExports is newest first (keyset by id);
* the file covers every state and every `error_code` of the OpenAPI enum.
"""
from __future__ import annotations

import copy
from datetime import timedelta
from typing import Callable

from .common import FIXTURES, NegativeCase, fail, load_json, parse_instant
from .dto_common import check_request, check_typeids

EXPORT_SCREEN = "4-06"
EXPORT_FILE = FIXTURES / "dto" / "exports.json"
STATES = ("queued", "running", "ready", "failed", "expired")
ERROR_CODES = ("timeout", "property_deleted", "account_deleted", "entity_deleted", "too_large", "internal_error")
FILE_LIFETIME = timedelta(days=7)
STUCK_AFTER = timedelta(hours=24)
MAX_PLAINTEXT = 2**30
RESPONSES = {"getExport": (200, "ExportJob"), "createExport": (202, "ExportJob"), "listExports": (200, "ExportJobPage")}


def at(text: str | None):
    return None if text is None else parse_instant(text)


def check_job(where: str, job: dict, stored: dict, now) -> None:
    state, code = job["state"], job["error_code"]
    created, finished, expires = at(job["created_at"]), at(job["finished_at"]), at(job["expires_at"])
    if (code is not None) != (state == "failed"):
        fail(where, "error_code only and always on failed")
    if (finished is None) != (state in ("queued", "running")):
        fail(where, "finished_at is null exactly while queued or running")
    if finished is not None and finished < created:
        fail(where, "finished_at before created_at")
    has_file = state in ("ready", "expired")
    if has_file and (finished is None or expires != finished + FILE_LIFETIME):
        fail(where, "expires_at must be finished_at + 7 days on ready and expired")
    if not has_file and expires is not None:
        fail(where, "expires_at is null on queued, running and failed")
    size, plaintext = job["size_bytes"], stored.get("plaintext_size")
    if has_file and size != plaintext:
        fail(where, f"size_bytes {size} must be the stored plaintext_size {plaintext}")
    if not has_file and size is not None:
        fail(where, "size_bytes is null until the file is ready")
    encrypted = stored.get("size_bytes")
    if has_file and (encrypted is None or encrypted <= plaintext):
        fail(where, "the stored encrypted object must be larger than plaintext_size (age header and tags)")
    if state == "ready" and not (stored.get("enc_identity") and expires > now):
        fail(where, "ready keeps its key and an expires_at after now")
    if state == "expired" and stored.get("enc_identity") and expires > now:
        fail(where, "expired has lost its key or its expires_at")
    if code == "timeout" and finished is not None and finished - created < STUCK_AFTER:
        fail(where, "timeout only after 24 h in queued or running")
    if code == "too_large" and not (plaintext or 0) > MAX_PLAINTEXT:
        fail(where, "too_large only for a decrypted zip over 1 GiB")


def check_response(where: str, case: dict, now) -> list[dict]:
    stored = case.get("context", {}).get("stored", {})
    if case["operation"] != "listExports":
        check_job(where, case["response"], stored, now)
        return [case["response"]]
    items = case["response"]["items"]
    ids = [item["id"] for item in items]
    if ids != sorted(ids, reverse=True) or len(set(ids)) != len(ids):
        fail(where, "listExports is newest first: ids strictly descending")
    for item in items:
        if item["id"] not in stored:
            fail(where, f"no stored export row for {item['id']}")
            continue
        check_job(f"{where}/{item['id']}", item, stored[item["id"]], now)
    return items


def check_coverage(where: str, jobs: list[dict], schemas) -> None:
    for state in sorted(set(STATES) - {job["state"] for job in jobs}):
        fail(where, f"no case in state {state}")
    for code in sorted(set(ERROR_CODES) - {job["error_code"] for job in jobs}):
        fail(where, f"no case with error_code {code}")
    if schemas is not None:
        declared = schemas.document["components"]["schemas"]["ExportJob"]["properties"]["error_code"]["enum"]
        if set(declared) - {None} != set(ERROR_CODES):
            fail(where, f"ExportJob.error_code is {declared}, the export checks assume {list(ERROR_CODES)}")


def check_export_doc(where: str, doc: dict, schemas) -> None:
    seen: set[str] = set()
    jobs: list[dict] = []
    for case in doc["cases"]:
        here = f"{where}#{case.get('id')}"
        if case.get("id") in seen or not case.get("title"):
            fail(here, "case id must be unique and the case needs a title")
        seen = seen | {case.get("id")}
        operation, status = case.get("operation"), case.get("status")
        if RESPONSES.get(operation, (None,))[0] != status:
            fail(here, f"{operation} does not answer {status} with an export job")
            continue
        schema_errors = schemas.openapi(RESPONSES[operation][1])(case["response"]) if schemas else []
        for error in schema_errors:
            fail(here, error)
        check_typeids(here, case["response"])
        check_request(here, case, schemas)
        if not schema_errors:
            jobs.extend(check_response(here, case, at(case["request"]["now"])))
    check_coverage(where, jobs, schemas)


# --- self-test -----------------------------------------------------------------

def _mutated(case_id: str, mutate: Callable[[dict], None]) -> Callable[[object], None]:
    def run(schemas) -> None:
        doc = copy.deepcopy(load_json(EXPORT_FILE))
        mutate(next(case for case in doc["cases"] if case["id"] == case_id))
        check_export_doc("selftest:dto/exports.json", doc, schemas)
    return run


def _without_case(case_id: str) -> Callable[[object], None]:
    def run(schemas) -> None:
        doc = copy.deepcopy(load_json(EXPORT_FILE))
        doc["cases"] = [case for case in doc["cases"] if case["id"] != case_id]
        check_export_doc("selftest:dto/exports.json", doc, schemas)
    return run


def _encrypted_size(case: dict) -> None:
    case["response"]["size_bytes"] = case["context"]["stored"]["size_bytes"]


def _set(key: str, value) -> Callable[[dict], None]:
    def mutate(case: dict) -> None:
        case["response"][key] = value
    return mutate


def _oldest_first(case: dict) -> None:
    case["response"]["items"].reverse()


def negative_cases() -> list[NegativeCase]:
    return [
        NegativeCase("export: size_bytes is the encrypted object (m-31)",
                     _mutated("export-ready", _encrypted_size), expect="stored plaintext_size"),
        NegativeCase("export: error_code on a ready job",
                     _mutated("export-ready", _set("error_code", "internal_error")), expect="error_code only"),
        NegativeCase("export: expires_at not finished_at + 7 days",
                     _mutated("export-ready", _set("expires_at", "2026-12-28T09:05:00Z")), expect="+ 7 days"),
        NegativeCase("export: too_large for a file under 1 GiB",
                     _mutated("export-failed-too-large",
                              lambda case: case["context"]["stored"].update(plaintext_size=1048576)),
                     expect="over 1 GiB"),
        NegativeCase("export: timeout before 24 h",
                     _mutated("export-failed-timeout", _set("finished_at", "2026-12-13T09:00:00Z")),
                     expect="after 24 h"),
        NegativeCase("export: too_large not covered (D-5)", _without_case("export-failed-too-large"),
                     expect="no case with error_code too_large"),
        NegativeCase("export: listExports oldest first", _mutated("exports-page", _oldest_first),
                     expect="newest first"),
        NegativeCase("export: error_code outside the OpenAPI enum",
                     _mutated("export-failed-internal-error", _set("error_code", "too_big")),
                     needs_schema=True, expect="is not one of"),
    ]
