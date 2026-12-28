#!/usr/bin/env python3
"""Self-check for the shared contract fixtures in docs/contracts/fixtures.

It does not replace the Rust and TS contract tests; it guarantees that the
fixtures themselves are consistent before those tests rely on them:

* vectors/   — recomputes the replay fingerprint (JCS + HMAC), visitor_id,
               public id / diagnostic token values and TypeIDs;
* golden/    — validates inputs and expected responses against event.schema.json
               and api.openapi.yaml, and rebuilds every ingest result, usage row
               and report number from the inputs with a reference model of
               metrics.md (checks/refingest.py, checks/refreport.py);
* engagement/ — the same rebuild for cases with engagement signals, plus `time_on_page`
               (ADR-0011) and the proof that signals change no other metric;
* privacy/   — recomputes cleaning results with a reference cleaner of privacy.md;
* dto/       — validates screen DTOs and their arithmetic;
* csv/       — recomputes export cells with a reference CSV encoder (ADR-0008 п. 7)
               and reads the golden export files (framing, cells, `(other)` sums);
* self-test  — feeds deliberately broken copies of the fixtures to the same
               checks; each one must be rejected.

Usage: python3 -I docs/contracts/fixtures/verify.py [--require-schema]
Schema checks need jsonschema>=4.18 and pyyaml; everything else is stdlib.
With --require-schema (use in CI) missing schema libraries are an error.
"""
from __future__ import annotations

import sys
from pathlib import Path

# `python3 -I` drops the script directory from sys.path; the checks package lives next to this file.
sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.dont_write_bytecode = True  # keep __pycache__ out of the docs tree

from checks import auth, common, csv_cells, csv_golden, dto, engagement, golden, ids, privacy, tenancy, vectors  # noqa: E402
from checks.schemas import load_schemas  # noqa: E402

MODULES = (("vectors", vectors), ("ids", ids), ("golden", golden), ("engagement", engagement), ("privacy", privacy), ("dto", dto),
           ("csv", csv_cells), ("csv-golden", csv_golden), ("auth", auth), ("tenancy", tenancy))


def run_checks(schemas) -> list[str]:
    return [f"{module.check(schemas)} {name}" for name, module in MODULES]


def run_self_test(schemas) -> tuple[int, int, list[str]]:
    """Return (rejected as expected, skipped, problems)."""
    rejected, skipped, problems = 0, 0, []
    for _, module in MODULES:
        for case in module.negative_cases():
            if case.needs_schema and schemas is None:
                skipped += 1
                continue
            with common.capture() as found:
                try:
                    case.run(schemas)
                except Exception as error:  # a broken fixture must be reported, not crash the checker
                    problems.append(f"self-test {case.name}: checker crashed with {error!r}")
                    continue
            if not found:
                problems.append(f"self-test {case.name}: the broken fixture was accepted")
            elif case.expect and not any(case.expect in failure for failure in found):
                problems.append(f"self-test {case.name}: rejected, but not by the targeted check "
                                f"({case.expect!r} not in {found[:2]})")
            else:
                rejected += 1
    return rejected, skipped, problems


def main(argv: list[str]) -> int:
    schemas = load_schemas()
    if schemas is None:
        if "--require-schema" in argv:
            print("FAILED: jsonschema and pyyaml are required (--require-schema)")
            return 2
        print("jsonschema/pyyaml not installed: schema checks skipped", file=sys.stderr)
    counts = run_checks(schemas)
    rejected, skipped, problems = run_self_test(schemas)
    problems = common.failures() + problems
    if problems:
        print("\n".join(problems))
        print(f"FAILED: {len(problems)} problem(s)")
        return 1
    schema_note = "with schema checks" if schemas else "WITHOUT schema checks"
    skipped_note = f", {skipped} skipped without schemas" if skipped else ""
    print(f"OK: {', '.join(counts)}, {schema_note}; self-test: {rejected} broken fixtures rejected{skipped_note}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
