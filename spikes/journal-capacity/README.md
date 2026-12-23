# Candidate C — stage1 2-10c

**STOP ADR_REVIEW_REQUIRED / CLOCK_CONTINUITY_NOT_PROVEN. No timed workload.**

Current C uses one bind-only ANY per environment/source or environment/name group,
integer UTC microsecond timestamptz bounds, force_custom_plan and jit=off. The Rust
writer associates both live-kid tags with their event and preserves first packet order.
One purchase name group per packet is the generator limitation; additional groups
and capacity are not load-measured. Stage2 for closed candidate B is unavailable.

[Current appended report](../../docs/reviews/spike-journal-capacity.md#этап-1-для-c-2-10c)
and the authoritative physical assessment (raw results are kept outside the repository)
retain finite native observations and refuse acceptance from endpoint-only clocks.
The current `c_lifecycle.run()` fails closed before DDL for that missing platform bound.
Historical inner PASS and outer validator FAIL are preserved and explained in assessment v2.

Current blocked freeze preserves the sealed v3 snapshot and refusal as history.
The default `python3 spikes/journal-capacity/run_frozen.py` validates the exclusive C v3-r2 revision and refuses
with BLOCKED/exit2. No execute-stage2 command is authorized by stage1. The frozen
whole-experiment offered budget remains3300 seconds, with 48 writer sessions and
1000EPS provisional target (O-7 unconfirmed). Full vectors and telemetry paths remain
unmeasured under load. Original corpus, hourly topology, resources, W and SLO are unchanged.

Native C helpers are state-changing developer fixtures except the assessment/freeze
and inspection paths. Do not rerun old seed/diagnostic/native scripts against retained
evidence. Evidence writes are exclusive. The services stay up only for independent
read-only review, then only project210 is stopped with volumes and artifacts preserved.

---

## Historical B stage1 preparation notes

The original notes below describe the closed B experiment and its v1/v2 evidence.
They do not select current C, authorize rerunning B, or replace current C acceptance.

# Journal capacity 2-10 — stage 1

**STOP `ADR_REVIEW_REQUIRED`; capacity `NOT_TESTED`.** The 1000 EPS target is preliminary;
owner O-7 is unconfirmed. No B1/B10/B100 timed workload ran. This directory is a disposable
preparation/negative diagnostic, not a product implementation or a physical erasure proof.

The only candidate is the original pair of UTC hourly keytables plus deduplicated typed
multi-array `UNNEST JOIN`. Business identity remains `(environment_id,name,bk_tag)` without
a stored-`kid` predicate. SQL binds integer microseconds exactly. Every input array must have
equal length, valid types, and no NULL tuple components.

See [the report](../../docs/reviews/spike-journal-capacity.md),
seed manifest,
physical assessment, and
preparation freeze v2.

## Owned fixture

`compose.yml` uses project `metrilark-spike-journal-210`, loopback ports 27432/27433/27434,
and its own primary/standby/control volumes. Primary memory is 3 GiB, standby 1 GiB,
control 256 MiB, `max_locks_per_transaction=1024`. Observed Docker resources were 5 CPUs
and 10,697,711,616 bytes effective memory; nominal Desktop 10 GiB setting was not verified.
The PostgreSQL18 image digest, limits, SQL, and shell bootstrap are included in source hashes.
Synthetic trust authentication is restricted to this loopback disposable fixture.

The full original-v1 corpus is 13,824,000 event rows and 4,838,400 business rows across
400 environments/50 organizations. Fixed MD5 ordinal prefixes identify deterministic seed
v1; timestamps use the recorded UTC base hour and exact 25,000/250,000 µs spacing. Both live
kids are present. Every persisted row/column was streamed through SHA-256 twice; counts and
hashes remained unchanged after diagnostics. No seed CSV was retained on disk.

`seed.py`, `diagnostic.py`, and `physical_native.py` are **state-changing developer tools**
for the owned fixture. Do not rerun them against an existing evidence run: `runtime.save`
refuses to overwrite evidence, and the first seed creates tables. The archived first native
attempt records an immediate-drain assertion; the corrected attempt polls actual backend
exit instead of treating socket close as proof.

## Preserved evidence and checks

Run manifests and summaries are kept outside the repository. Full native traces and JSON
EXPLAIN plans live under its ignored `raw/`. `target/release/journal-spike` is the preserved
release executable; its version command ran, but its load paths were not executed. The build
reported a nonfatal `rust-objcopy`/missing `libLLVM.dylib` stripping warning.

```sh
python3 -m pytest -q spikes/journal-capacity/tests
python3 spikes/journal-capacity/run_frozen.py
```

The second command verifies frozen local hashes, prints `BLOCKED`, and exits 2. It performs
no database write or timed load. `--execute-stage2` reaches the same refusal under this freeze.
The current freeze is `PREPARED_BLOCKED_ADR_REVIEW_REQUIRED`, not
`FROZEN_BEFORE_PERFORMANCE`; physical proof and independent review are absent. O-7 remains
unconfirmed; the authorized provisional 0-01 envelope remains offered 1000 EPS. O-7 is metadata, not an additional approval gate. The launcher and load binary are not accepted as runtime-ready: effective/live
seed revalidation, writer/reaper/guard behavior, complete monitoring failure handling and
end-to-end profiling still require reviewed execution before stage2 can be represented ready.
Aging of the recorded seed changes logical duplicate eligibility and must be explicitly checked;
hashing unchanged stored rows alone does not establish that eligibility.

The frozen plan caps **the entire experiment** at 3300 offered seconds (55 minutes): three
60-second warmups; 60/60/300-second measured B1/B10/B100; at most three 300-second repeats
per affected stable borderline profile. Drains are additional (at most 30 seconds per phase in
the classifier; 15 phases maximum). Explicit failure is terminal; it cannot be retried or rescued
by later repeats. The classifier uses all request vectors and nearest-rank p95, successful ACK
and all scheduled-to-result latency, errors/partial/unresolved/drop counts, thirds and queue growth.
Tests cover positive and negative synthetic controls, not capacity acceptance.

The prepared runner emits every request with stages/errors/counters, UTC and monotonic timestamps,
and captures CPU/IO/WAL/checkpoint/background observations through `run_frozen.py`; none of those
performance paths has runtime evidence in this stage. Direct binary load invocation is refused
without the launcher gate. No current command authorizes a second candidate or tuning.

No existing `spikes/journal/**`, `journal-followup/**`, `journal-model/**`, CI, product, ADR or
backlog file was modified. No commit, push, branch operation, next task, or foreign Docker cleanup
was performed. Only this fixture's services were stopped; its volumes, raw evidence and binary
are retained for review. These retained rows have an aged logical window and are not a ready
stage2 dataset.

Revision v2 removes only the erroneous O-7 approval gate. The original
`preparation-freeze.json` (`journal210-stage1-20261113`) and `guard-refusal.json` remain
unchanged historical snapshots. V2 (`journal210-stage1-20261113-v2`) records current source
hashes while preserving the original release-build inputs and already-captured runtime/resource
evidence. No rebuild, service start, load or DDL occurred for this revision.
