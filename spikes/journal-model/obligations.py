"""Frozen af7c555 card traceability; PASS is only an executed finite MODEL claim.

Each selector is required. All matching tests, including failures and skips, count.
Physical contracts and contradictions remain explicit obligations, never inferred
from passing abstractions. Section labels quote the frozen card's bullet headings.
"""

from dataclasses import dataclass
import re
from typing import Mapping


FROZEN_SOURCE = "af7c555:docs/backlog/stage-2.md §2-08"
SECTIONS = {
    "R7-SOURCE": "R7 source-only PARENT ADJUDICATION",
    "R7-FIXES": "R7 independent fixes1/3/4",
    "R6": "R6 four fixes",
    "R5-HOURLY": "R5 hourly verification",
    "R5-BOUNDARY": "R5 seed boundary/overlap",
    "R4-SEED": "R4 seed receiving",
    "R4-CP": "R4 checkpoint-only projection",
    "R3": "Модель до performance / R3 MODEL vectors",
    "R2": "Модель до performance / R2 required vectors",
    "REVIEW": "Модель до performance / Review vectors",
    "ARITH": "Модель до performance / Checked wide arithmetic",
    "CASES": "Модель до performance / Раздельные cases",
    "AUTHORITY": "Модель до performance / Два slots/один writer",
    "REGISTER": "Модель до performance / Registration seam",
    "CRASH": "Модель до performance / Crash/retry на каждой фазе",
    "CURSOR": "Модель до performance / Cursor cases до нового ingestion",
    "CAS": "Модель до performance / CAS/cleanup/model seam",
    "PROOF": "Модель до performance / Proof body full exact S",
    "PREFLIGHT": "Bounded design/council preflight до freeze/timing",
    "ADMIT": "Bounded design / Disposition координатора 0-37",
    "DIAG": "Bounded design / Для единственного допущенного candidate",
    "FREEZE": "Bounded design / До замеров freeze",
    "LOAD": "Bounded design / Workload cap 3300с",
    "INSTABILITY": "Bounded design / Baseline instability",
    "BOUNDARY": "Bounded design / Локальный Docker не доказывает",
    "GATE": "Тип; Зависит от; Пишет; Готово, когда",
}
MODEL_REASON = (
    "All required positive/negative finite model vectors executed and passed; "
    "trusted source/physical observations are assumptions, not runtime proof."
)


@dataclass(frozen=True)
class Obligation:
    id: str
    section: str
    requirement: str
    selectors: tuple[str, ...]
    disposition: str = "PASS"
    reason: str = MODEL_REASON


def model(id: str, section: str, requirement: str, *selectors: str,
          reason: str = MODEL_REASON) -> Obligation:
    return Obligation(id, section, requirement, selectors, reason=reason)


def incomplete(id: str, section: str, requirement: str, reason: str,
               *selectors: str) -> Obligation:
    return Obligation(id, section, requirement, selectors, "INCOMPLETE", reason)


def contradiction(id: str, section: str, requirement: str, reason: str,
                  *selectors: str) -> Obligation:
    return Obligation(id, section, requirement, selectors,
                      "ADR_REVIEW_REQUIRED", reason)


# Existing public IDs are preserved; granular obligations below separate any
# physical/unsupported portion that those aggregate MODEL vectors cannot prove.
CATALOG = (
    model("ALLOC-ARITH-CACHE", "ARITH", "Finite ranges, caches, abort and exhaustion",
          "test_allocator:test_checked_wide", "test_allocator:test_cache_abort",
          "test_allocator:test_exhaustion", "test_allocator:test_shared_types"),
    model("ALLOC-ELIGIBILITY-3FORK", "CASES", "Supported fresh chain and stale rejection",
          "test_allocator:test_three_promotes", "test_allocator:test_stale_clone",
          "test_allocator:test_unknown_lineage", "test_allocator:test_candidate_replacement"),
    model("ALLOC-CRASH-CAS-READBACK", "CRASH", "Every staged crash, CAS and readback",
          "test_allocator:test_crash_retry", "test_allocator:test_registration_commit",
          "test_allocator:test_exact_cp_commit", "test_allocator:test_live_cp_pitr"),
    model("R2-H-ORIGIN-FRONTIER", "R2", "Monotone H origin and child frontier",
          "test_restore:test_h150", "test_restore:test_child_frontier",
          "test_restore:test_original_open", "test_restore:test_original_cycle",
          "test_restore:test_original_processing"),
    model("R2-POST-CATALOG-SUFFIX", "R2", "Post-promotion entire stable catalog suffix",
          "test_restore:test_post115", "test_restore:test_catalog_cut",
          "test_restore:test_scan_all_partitions", "test_restore:test_pre_promotion"),
    model("R2-PIECEWISE-INDEPENDENT", "CAS", "Piecewise normalization before worker minimum",
          "test_restore:test_handwritten", "test_restore:test_independent_ch",
          "test_restore:test_below_h", "test_restore:test_empty_suffix",
          "test_restore:test_min_before"),
    model("R2-MEMBERSHIP-ANCESTRY", "REVIEW", "Membership and per-edge ancestry negatives",
          "test_restore:test_mixed100", "test_restore:test_three_forks",
          "test_restore:test_unknown_exposure", "test_restore:test_raw_le_h",
          "test_restore:test_wrong_raw"),
    model("R3-CLEANUP-H-NOT-RESTOREFLOOR", "R3", "Every cleanup bound includes H",
          "test_restore:test_cleanup"),
    model("R3-BOTTOM-FIRST101", "R3", "Verified bottom distinct from unknown",
          "test_restore:test_verified_bottom", "test_restore:test_unproved_bottom"),
    model("R4-CHECKPOINT-TAGS-NULLS-ORDER", "R4-CP", "Abstract projection/null/order invariants",
          "test_checkpoint:test_"),
    model("R4-OLD-HOURLY-FINAL-SEED", "R4-SEED", "Held source, dimensioned overlap and atomic final seed",
          "test_accounting:test_final_seed", "test_accounting:test_overlap_actual",
          "test_accounting:test_folded_multiple"),
    model("R5-COVERED-UNAVAILABLE-HOURLY", "R5-HOURLY", "Per-hour evidence and window rejection",
          "test_accounting:test_hourly_equal", "test_accounting:test_folded_multiple",
          "test_accounting:test_window_changed", "test_accounting:test_window_pending",
          "test_accounting:test_hourly_cp_cursor"),
    model("R5-DIMENSIONED-OVERLAP-INCREMENTS", "R5-BOUNDARY", "Exact hourly increments with A/B swap",
          "test_integration:test_exact_hourly", "test_obligation_vectors:test_unsealed_actual"),
    model("R6-ORDINARY-CERTIFICATE", "R6", "Real normal producer bound and archive negative",
          "test_accounting:test_real_normal_producer", "test_accounting:test_archive_bootstrap"),
    model("R6-PRE9-ACTUALS-SCOPE-RETRY", "R6", "Signed actuals, exact operation/scope retry",
          "test_accounting:test_all_actual", "test_accounting:test_wrong_operation",
          "test_accounting:test_signed_negative", "test_obligation_vectors:test_changed_scope_retry"),
    model("R7-SIGNED-WIDE-SEVEN-ARGS", "R7-FIXES", "Checked signed formula and required proof argument",
          "test_accounting:test_wide_math", "test_accounting:test_signed_negative"),
    model("R7-STICKY-EXPOSURE-OLD-FLOOR", "R7-SOURCE", "Sticky exposure uses previous floor",
          "test_exposure:test_"),
    model("R7-EVERY-EDGE-ROW-MARKER-LOSS", "R7-SOURCE", "Lost row plus marker and every-edge negatives",
          "test_restore:test_lost_row_and_marker", "test_restore:test_exposure_every_edge"),
    model("FULL-PROOF-BODIES-CAPS-COPY", "PROOF", "Abstract body, cap, copy and crash guards",
          "test_proof_store:test_"),
    model("INTEGRATED-CP40-J30-STEP16", "R7-SOURCE", "First healthy live CP40h/J30h to16 without seed/fork",
          "test_integration:test_first_healthy_live", "test_obligation_vectors:test_live_verify"),
    model("INTEGRATED-OWNER-RECEIPTS", "R3", "Adapt actual owner model outputs, not rewritten receipts",
          "test_integration:test_actual_restore_output"),
    model("NEGATIVE-ALGORITHM-CONTROLS", "CAS", "Eight handwritten counterexample calculations",
          "test_integration:test_eight_deliberately",
          reason="Executed illustrative arithmetic controls only; actual source mutation testing is not implemented."),

    model("EXP-INIT-STICKY", "R7-SOURCE", "Only trusted new dataset clear; origin and sticky negatives",
          "test_exposure:test_foreign", "test_exposure:test_actual_inventory",
          "test_exposure:test_clock_regression"),
    model("EXP-FULL-PREFIX-MIN", "R7-SOURCE", "Unpruned actual positional prefix count/min/cut, no unchecked gap",
          "test_exposure:test_actual_inventory", "test_restore:test_scan_all_partitions"),
    model("EXP-OLD-FLOOR-ATOMIC-RETRY", "R7-SOURCE", "Compare OLD P then commit cursor/H/counters/new P; exact retry",
          "test_exposure:test_previous_floor", "test_exposure:test_actual_inventory"),
    model("EXP-HORIZON-CAUSAL", "R7-SOURCE", "Unresolved xid guards txid<h; clock/deadline absent cannot qualify P",
          "test_exposure:test_horizon", "test_exposure:test_missing_clock",
          "test_restore:test_original_open", "test_restore:test_original_cycle"),
    model("EXP-RECOVERY-ALL-HOURS", "R7-SOURCE", "Pre9 current-origin suffix full coverage and every-edge no-loss",
          "test_exposure:test_three_forks", "test_restore:test_exposure_wrong_actual",
          "test_restore:test_exposure_every_edge", "test_restore:test_lost_row_and_marker"),
    incomplete("EXP-LOGGED-ATOMIC-ACL", "R7-SOURCE", "Existing H LOGGED O(1) schema, required helper, caller transaction ACL",
               "No PostgreSQL DDL/LOGIN/transaction fault execution in this pure model; 2-01 and first consumer3-02."),
    incomplete("EXP-CP-COMMIT-MIRROR-CRASH", "R7-SOURCE", "H committed before CP accounting; CPcommit/mirrorcrash cannot erase marker",
               "Separate immutable states model sticky evidence, but this exact cross-database crash vector is not executed; 3-02/3-03 and4-07."),
    incomplete("EXP-RESOURCE-RUNTIME", "R7-SOURCE", "Existing8GiB RAM/WAL/O(1) bounded producer stream with no new authority",
               "Small model materializes tuples; no full-size stream/RAM/WAL or runtime role/service enforcement measured; 2-01/3-02/3-03/4-07."),
    model("ORD-INCLUSIVE-EXCLUSIVE", "R7-FIXES", "P12:00/12:34 sealed11, ordinary12 valid13 unsupported",
          "test_accounting:test_real_normal_producer"),
    model("ORD-UNAVAILABLE-COMMITS", "R7-FIXES", "Missing/unsupported proof commits usage/cursor, no mint; malformed errors",
          "test_accounting:test_real_normal_producer", "test_accounting:test_archive_bootstrap"),
    model("SIGNED-CP-ACTUALS", "R7-FIXES", "All actual components preserve negative manual adjustments; credits excluded",
          "test_accounting:test_all_actual", "test_accounting:test_signed_negative"),
    model("SIGNED-WIDE-FIT", "R7-FIXES", "source3 CP-1 overlap0 correction4 and exact retry; overflow/source negatives close",
          "test_accounting:test_signed_negative", "test_accounting:test_wide_math"),
    incomplete("SIGNED-ALL-WIRE-SQL-MAPPINGS", "R7-FIXES", "Signed INT64 through SQL/body/readers/window wire mappings",
               "Python integers/count validation do not prove all production SQL and reader mappings; 2-01/2-03/3-03/4-07."),
    model("GAP-SEVEN-ARG-PROOF", "R7-FIXES", "No six-argument callable in model; required typed proof",
          "test_accounting:test_wide_math"),
    incomplete("GAP-LOGIN-NO-BYPASS", "R7-FIXES", "Actual LOGIN dispatch: no old overload/default/PUBLIC/cp_restore bypass",
               "inspect.signature is only model dispatch; no actual DB grants/LOGIN test. 2-03 and4-07."),
    model("ORD-PREFAILURE-NORMAL-SOURCE", "R6", "Ordinary proof acquired by normal producer before first restore",
          "test_integration:test_first_healthy_live", "test_accounting:test_real_normal_producer"),
    model("ORD-ARCHIVE-NO-AUTHORITY", "R6", "Archive seal alone, missing receipt and stored violation never mint",
          "test_accounting:test_archive_bootstrap"),
    model("ORD-CERTIFIED-ANCESTRY", "R6", "Rebase preserves original lower bound with exact source/body/op retry",
          "test_obligation_vectors:test_certificate_rebase"),
    model("GAP-CP-CURSOR-H0", "R6", "Stored CP cursor distinct from recovery cut; corrections only through h0",
          "test_obligation_vectors:test_gap_snapshot_cursor", "test_integration:test_first_healthy_live"),
    model("GAP-NO-DOUBLE-CORRECTION", "R6", "Exact proof/op/key retry precedes live count check; modified retry closes",
          "test_accounting:test_signed_negative", "test_accounting:test_wrong_operation",
          "test_obligation_vectors:test_changed_scope_retry"),
    model("GAP-PRE9-DIMENSIONED-ACTUALS", "R6", "Open/sealed/late/correction signed actuals minus credits plus tombstones",
          "test_accounting:test_all_actual", "test_obligation_vectors:test_unsealed_actual"),
    model("SCOPE-ALL-ONE-BINDING", "R6", "Scope bound to request/body/hash/retry/seed window; One seed cannot verify All",
          "test_accounting:test_folded_multiple", "test_accounting:test_wrong_operation",
          "test_seed_artifacts:test_wrong_peer", "test_obligation_vectors:test_changed_scope_retry",
          "test_accounting:test_verified_seed_scope"),
    incomplete("ORD-CP-OWNER-READER-ACL", "R6", "Protected LOGGED certificate; normal ledger_writer SD and read-only worker CP consumer",
               "No CP owner/LOGIN/EXECUTE/helper body, credential placement or forbidden table SELECT proof; 2-03/3-03/4-07."),
    incomplete("ORD-LATE-INVALIDATION", "R6", "Late branch invalidates stored ordinary proof and unknown/bootstrap sources close",
               "Stored violated flag is tested; actual late-row producer invalidation and complete unknown/bootstrap mint vectors are absent; 2-03/3-03."),
    model("LIVE-E1-NO-NEW-SEED", "R6", "Unchanged live epoch1 CP PITR path can verify15→16 without seed",
          "test_integration:test_first_healthy_live"),
    model("CHANGED-EPOCH-REQUIRES-SEED-MARKER", "R6", "Changed activation cannot claim NotApplicable or admit before final marker",
          "test_accounting:test_window_changed", "test_allocator:test_exact_cp_commit"),
    model("HOURLY-COVERED-UNAVAILABLE", "R5-HOURLY", "Exact true-hourly body and CP cursor or Unavailable; folded/missing/cut mismatch close",
          "test_accounting:test_folded_multiple", "test_integration:test_exact_hourly",
          "test_accounting:test_hourly_cp_cursor"),
    model("HOURLY-INDEPENDENT-WRONG-HOUR", "R5-HOURLY", "Equal window2k+2k versus4k+0 fails per-hour comparison",
          "test_accounting:test_hourly_equal"),
    model("HOURLY-EXACT-RETAINED-INCREMENTS", "R5-HOURLY", "Original body plus exact adjacent retained increments with gap/partial negatives",
          "test_integration:test_exact_hourly"),
    model("WINDOW-NOTAPPLICABLE", "R5-HOURLY", "Unchanged activation/no new seed independently supplied; Covered still mandatory",
          "test_accounting:test_window_changed", "test_accounting:test_window_pending",
          "test_integration:test_first_healthy_live"),
    model("WINDOW-VERIFIED-SEED", "R5-HOURLY", "Final seed image/suffix/marker/scope/cursor checked alongside independent hourly evidence",
          "test_obligation_vectors:test_verified_seed", "test_accounting:test_verified_seed_scope",
          "test_accounting:test_final_seed_cp_cursor", "test_accounting:test_hourly_cp_cursor",
          "test_accounting:test_window_pending"),
    incomplete("HOURLY-SQL-PROVIDER-ALERT", "R5-HOURLY", "Ready initial-e1 SQL provider, unavailable alert/cooldown, independent CP hourly reader",
               "No actual SQL projection, first-consumer mapping/alert, role isolation or dependency enforcement; 2-01/3-03, adapter4-07/reuse4-08."),
    model("SEED-ARTIFACT-TYPED-PEERS", "R5-BOUNDARY", "Typed kinds, exact peer UID/PID/op/scope and distinct actor policy",
          "test_seed_artifacts:test_fixed_peer", "test_seed_artifacts:test_wrong_peer",
          "test_seed_artifacts:test_verification_one_body"),
    model("SEED-ARTIFACT-CREATE-ONCE", "R5-BOUNDARY", "Create-once retry, derived path, wrong kind/authority/hash/cap/crash negatives",
          "test_seed_artifacts:test_conflict", "test_seed_artifacts:test_wrong_peer"),
    model("SEED-RR-OVERLAP-PROVENANCE", "R5-BOUNDARY", "Held source and dimensioned retained overlap share exact positional cut",
          "test_accounting:test_overlap_actual", "test_integration:test_exact_hourly"),
    model("SEED-PENDING-TAIL-CLOSES", "R5-BOUNDARY", "Pending sampler tail and missing dimensioned coverage not silently counted",
          "test_accounting:test_overlap_actual"),
    incomplete("SEED-LOWER-HOUR-NOT-GUESSED", "R5-BOUNDARY", "Known lower UTC hour from source, never CPcursor/seq/watermark guess",
               "The model supplies hourly bounds as trusted inputs; it does not acquire/prove the original source lower hour; 2-03/4-07."),
    incomplete("SEED-ACTUAL-POOLS-IPC-ACL", "R5-BOUNDARY", "Existing budget_sampler/cp_ingest pools and one-shot actor; kernel peer, filesystem/fsync",
               "UID/PID are supplied numbers; actual OS peers, no commonUID, fixed SQL SELECT/readback and forbidden grants require2-03/4-07/4-08/5-03."),
    model("SEED-HELD-UNTIL-STEP9", "R4-SEED", "Old true-hourly source immutable during step9; missing10h and h0 overlap",
          "test_integration:test_first_healthy_live", "test_accounting:test_overlap_actual"),
    model("SEED-FOLDED-MULTISEED-CLOSES", "R4-SEED", "Folded-only multi-seed evidence unavailable, no invented distribution",
          "test_accounting:test_folded_multiple"),
    model("SEED-AFTER9-ATOMIC-RETRY", "R4-SEED", "Final snapshot after9/10 with atomic quota/cursor/verified marker; commit crash retries",
          "test_accounting:test_final_seed", "test_allocator:test_exact_cp_commit"),
    model("SEED-EMPTY-AND-SUFFIX-CUT", "R4-SEED", "Empty suffix uses verified CP cut, nonempty last included row, no pending mismatch",
          "test_accounting:test_final_seed", "test_obligation_vectors:test_verified_seed"),
    incomplete("SEED-BOTTOM-AND-STALE-CUT", "R4-SEED", "Explicit bootstrap seed branch and stale/MAX-retained cursor regression rejection",
               "Final seed empty/nonempty cases pass but all-bottom final seed and stale source acceptance boundaries are not independently tested; 2-03/4-07."),
    incomplete("SEED-LEADERLOCK-OWNER-SQL", "R4-SEED", "Existing sampler seed-only/leader lock; failover orchestrates no quota DML",
               "Pure function has no database roles, locks or actual snapshot acquisition; initial DDL2-01, producer2-03, shared4-07/operator4-08/drills5-03."),
    model("CP-TAGS-PAIRED-NULLS", "R4-CP", "Exact bottom/known/restored_missing tags, paired positions, foreign-origin rejection",
          "test_checkpoint:test_bad_tags", "test_obligation_vectors:test_restored_missing"),
    model("CP-EMPTY-BEFORE-CAS", "R4-CP", "Checkpoint insert precedes CAS even empty/failedCAS/crash; initial→first101",
          "test_checkpoint:test_empty", "test_checkpoint:test_crash"),
    model("CP-RESTORED-MISSING-TO-KNOWN", "R4-CP", "No invented timestamp during empty cycle, actual next row restores known time",
          "test_checkpoint:test_missing", "test_obligation_vectors:test_restored_missing"),
    incomplete("CP-ROWBINARY-DDL-5SECONDS", "R4-CP", "Actual lossless RowBinary, nonnull MergeTree ORDER BY(stream,written_at), ≤5s insert",
               "JCP1 is private model framing, not ClickHouse RowBinary; no CH DDL/order/runtime timing or raw schema compatibility proof; 3-01/3-02/3-07."),
    model("CLEANUP-TWO-FORK-FLOOR", "R3", "restorefloor110/H90 keeps110 through stalled/aged/unpause/breakglass, then H110 permits",
          "test_restore:test_cleanup_restorefloor", "test_restore:test_cleanup_actual_processed"),
    model("CLEANUP-NEXT-CAPTURE", "R3", "Denied cleanup retains suffix110 in next authoritative capture",
          "test_restore:test_cleanup_restorefloor"),
    model("BOTTOM-ALL-EMPTY-CATALOG", "R3", "All-empty attached catalog yields proven bottom, missing facts do not",
          "test_restore:test_actual_empty", "test_restore:test_unproved_bottom"),
    incomplete("BOTTOM-ALL-CONSUMERS", "R3", "Initial bottom/first101 at worker, ledger, sampler and final seed",
               "Capture/checkpoint bottom tests exist; standalone ledger/sampler bottom first-event integration is not fully executed; 2-01/3-02/3-03/4-07."),
    model("RESTORE-STEP7-8-11-ORDER", "R3", "Source hold before promotion/capture/reserve/CP/mirror/publish before admission",
          "test_integration:test_actual_restore_output", "test_allocator:test_crash_retry",
          "test_allocator:test_post_promotion", "test_allocator:test_exact_cp_commit",
          "test_obligation_vectors:test_source_hold"),
    incomplete("BASE-ROLES-FIRST-CONSUMERS", "R3", "FULL base roles/grants, initial2-01 NOLOGIN zero runtime EXECUTE",
               "No actual catalog/LOGIN tests in pure model; 2-01 then3-02/3-03."),
    model("H-REWIND-150-50-80", "R2", "H150 survives row100 cleanup and J50→processed80; mutable C80 would misdelete100",
          "test_restore:test_h150"),
    model("H-INHERIT-THREE-FORKS", "R2", "Separate processed H origin/ancestry inherited through ≥3 rewinds",
          "test_restore:test_three_forks", "test_restore:test_asymmetric_consumer"),
    model("H-AND-S-CHILD-FRONTIER", "R2", "Child must exceed both H and all S, including H150/Sempty/new120 negative",
          "test_restore:test_child_frontier"),
    model("POST-115-NOT-PRE-S", "R2", "Received115 absent in pre-context is included after verified promotion; stale pre-S denied",
          "test_restore:test_post115", "test_restore:test_pre_promotion",
          "test_restore:test_exact_operation"),
    model("NO-PARENT-INVENTORY-FALLBACK", "R2", "Only valid H/bootstrap plus complete post S; unsupported fallback rejected",
          "test_restore:test_unknown_exposure"),
    model("OPEN100-SURVIVOR110-NO-MAX", "REVIEW", "Old in-progress100 and committed110 do not certify scalarMAX prefix",
          "test_restore:test_original_open", "test_restore:test_original_cycle",
          "test_restore:test_mixed100"),
    model("MEMBERSHIP-RETENTION-NO-FALSE-LOSS", "REVIEW", "Positive frozen inventories conditional; incomplete/retention gaps close with raw preserved",
          "test_restore:test_mixed100", "test_restore:test_unobserved_raw",
          "test_restore:test_actual_retention_loss", "test_restore:test_raw_le_h"),
    model("PROVENANCE-BEFORE-NUMERIC-MIN", "REVIEW", "Foreign/sibling/unbound equal numeric positions rejected before clamp/min",
          "test_restore:test_min_before", "test_restore:test_wrong_raw"),
    model("LOST150-NEW120", "CURSOR", "Contiguous certified lost150 normalizes to survivor110 so new120 not skipped",
          "test_restore:test_handwritten", "test_restore:test_directed_api"),
    model("ARITH-EXACT-BOUNDARIES", "ARITH", "e1/2/3/8388607 min/max, invalid0/8388608/overflow, separated ranges",
          "test_allocator:test_checked_wide"),
    model("ARITH-CACHE-ABORT-PUBLISHED", "ARITH", "CACHE>1/abort/disconnect cannot mutate durable published offsets",
          "test_allocator:test_cache_abort"),
    model("ARITH-EXHAUSTION-NO-ROLLOVER", "ARITH", "Exhaustion and last band close; renewal through staged handoff only",
          "test_allocator:test_exhaustion", "test_allocator:test_three_promotes"),
    incomplete("ARITH-PRODUCTION-SEQUENCE-DDL", "ARITH", "MIN/MAX/START/RESTART, increment1, NO CYCLE, productionCACHE1 transactional identity",
               "Model sequence counters are not actual PostgreSQL identity DDL/crash semantics; 2-01 and4-07."),
    model("ELIGIBLE-ONE-SURVIVOR", "CASES", "Old cap and one-use assignment, consuming/fence/readback/publish gates",
          "test_allocator:test_registration_commit", "test_allocator:test_three_promotes",
          "test_allocator:test_exact_cp_commit"),
    model("ELIGIBLE-FRESH-LATEST", "CASES", "Only fresh basebackup from latest active after activation + new marker restores slot",
          "test_allocator:test_three_promotes", "test_allocator:test_unknown_lineage"),
    model("ELIGIBLE-SINGLETON-LOSS", "CASES", "No fresh eligible rescue after singleton loss or unknown lineage",
          "test_allocator:test_unknown_lineage", "test_allocator:test_stale_clone"),
    model("AUTH-TWO-SLOTS-RETIRE", "AUTHORITY", "Two slots/one writer/one candidate; replacement requires positive fence and durable retire",
          "test_allocator:test_candidate_replacement", "test_allocator:test_three_promotes"),
    model("AUTH-STALE-CLONE-REUSED-LOST", "AUTHORITY", "Stale original, cloned incarnation, reused assignment/local record loss/all-meta loss close",
          "test_allocator:test_stale_clone", "test_allocator:test_three_promotes",
          "test_allocator:test_unknown_lineage"),
    model("AUTH-CP-PITR-NO-NEW-EPOCH", "AUTHORITY", "CP PITR/large numeric epoch cannot replace surviving lineage or rewind live allocator",
          "test_allocator:test_live_cp_pitr", "test_allocator:test_unknown_lineage"),
    model("AUTH-DETECTABLE-ROLLBACK-CLOSED", "AUTHORITY", "After2-11: stale/cloned/missing/unknown witnesses and tested incoherent host/meta phase rollback close before admission",
          "test_allocator:test_stale_clone_sibling_missing_all_witnesses_closed",
          "test_allocator:test_unknown_lineage_and_stale_backup_not_new_authority",
          "test_allocator:test_incoherent_partial_rollback_closed",
          "test_allocator:test_meta_phase_rollback_closed_before_admission"),
    incomplete("AUTH-COHERENT-WHOLE-NODE-ROLLBACK", "AUTHORITY", "After2-11: coherent whole-node or same-activation writer PGDATA rollback is an excluded known risk",
               "ADR0001 after2-11 accepts physical continuity as an excluded risk, not detected/CLOSED: diagnostics reuse seq and even xid/seq with unchanged host record. Enforcement/closure4-09 snapshots/backupsOFF and no journal LV snapshots;4-08 rollback/image-restore authority loss and wipe/fresh basebackup;5-03 detectable drills only;O-1/O-9 owner confirmation. No new witness/protocol.",
               "test_allocator:test_identical_observations_cannot_detect_coherent_rollback",
               "test_allocator:test_single_pgdata_rollback_within_activation_undetected"),
    incomplete("AUTH-NO-PG-LINEAGE-RESTORE", "AUTHORITY", "All current PG lineage lost, stale copies/local cert cannot authorize ledger_gap/bootstrap/highwater",
               "Allocator rejects missing meta, but accounting consumer is not coupled to actual surviving PG proof; combined restore authority gate not executed. 4-07/4-08."),
    model("REGISTER-EXPECTED-ASSIGNMENT-CAS", "REGISTER", "Expected old assignment CAS, active target exclusion, exact new retry",
          "test_allocator:test_candidate_replacement", "test_allocator:test_registration_commit"),
    model("REGISTER-AFTER-COMMIT-MARKER", "REGISTER", "Flush/replay≥L + exact readback before eligible; SQL RETURN not commitLSN",
          "test_allocator:test_registration_commit"),
    incomplete("REGISTER-SD-FORUPDATE-LOGIN", "REGISTER", "External SD owner, failover-only EXECUTE, exact SQL signature/FOR UPDATE",
               "No SQL body/catalog/actual LOGIN test; 2-01 and shared core4-07/provider4-08."),
    model("CRASH-EXACT-VOLUME-PHASE", "CRASH", "Same volume/op continues every phase; reserve no duplicate DDL, publish no RESTART",
          "test_allocator:test_crash_retry", "test_allocator:test_stale_clone"),
    model("CRASH-CONSUMED-PENDING-CLOSED", "CRASH", "Different op cannot reuse consumed parent; committed pending reservation before publish keeps admission closed",
          "test_allocator:test_three_promotes", "test_allocator:test_post_promotion"),
    incomplete("PHYSICAL-FENCE-DURABILITY", "CRASH", "True systemID/timeline/PGDATA/fence/fsync/commit facts and one writer",
               "Actor receipts are trusted data, not hardware/OS attestation. Shared core4-07, provider/operator4-08, physical drills5-03; O-1…O-14 unchanged."),
    model("CURSOR-INDEPENDENT-EACH-FORK", "CURSOR", "CH/ledger normalize each origin independently before worker min, preserve ledger usage",
          "test_restore:test_independent_ch", "test_restore:test_asymmetric_consumer",
          "test_restore:test_three_forks", "test_restore:test_rebase_receipts"),
    model("CURSOR-MISSING-TIME-NO-PRUNING", "CURSOR", "Known valid missing timestamp disables first-cycle pruning; missing row is not retention proof",
          "test_restore:test_below_h", "test_checkpoint:test_missing",
          "test_restore:test_unobserved_raw", "test_restore:test_actual_retention_loss"),
    incomplete("CURSOR-REAL-RESTORE-INTEGRATION", "CURSOR", "Actual CH/ledger replay after restore with existing10minute overlap",
               "No PostgreSQL/ClickHouse runtime; actual integration3-07→3-08 and4-07/4-08."),
    model("CAS-H-NOT-MAX", "CAS", "Processing highwater from txid<h committed prefix with persisted origin/horizon",
          "test_restore:test_original_open", "test_restore:test_original_cycle",
          "test_restore:test_h150"),
    model("CAS-CATALOG-ALL-PARTITIONS", "CAS", "Final POST RR stable entire S>H; pending detach/catalog drift/pruning negatives",
          "test_restore:test_catalog_cut", "test_restore:test_scan_all_partitions",
          "test_restore:test_wrong_partition", "test_restore:test_pre_promotion"),
    model("CAS-PIECEWISE-EXACT", "CAS", "p≤C unchanged; p>C max(C,greatest S≤p), not new prefix; p105→90",
          "test_restore:test_handwritten", "test_restore:test_below_h",
          "test_restore:test_empty_suffix"),
    incomplete("CAS-WAL-REPLAY-IMPLICATION", "CAS", "Replayed CAS follows parent COMMIT and cleanup requires prior higher WAL H",
               "Modeled trusted horizon/cut and cleanup rules are not actual PostgreSQL WAL replay proof; 2-01/3-02/4-07/5-03."),
    model("PROOF-EXACT-MANIFEST-BODY", "PROOF", "Full exact S plus C/cut/op/origin/count/bytes/SHA256, reject corrupt/rehash/partial",
          "test_proof_store:test_capture_reopen", "test_proof_store:test_rehashed",
          "test_proof_store:test_count_length", "test_proof_store:test_capture_strict"),
    model("PROOF-CAPS-NO-SPACE-CLOSE", "PROOF", "≤256MiB/file ≤1GiB/store ≤8MiB buffer; cap/no-space/partial copy close",
          "test_proof_store:test_exact_cap", "test_proof_store:test_no_space",
          "test_proof_store:test_copy_reserves", "test_proof_store:test_copy_missing",
          reason="Abstract file/store/per-chunk cap and no-space guards pass; actual bounded streaming/RSS is separately INCOMPLETE."),
    model("PROOF-ANCESTOR-COPY-RECHECK", "PROOF", "All ancestor bodies copied before eligible/rechecked before promote; hash-only not body",
          "test_proof_store:test_copy_all", "test_proof_store:test_hash_only",
          "test_restore:test_three_forks", "test_allocator:test_stale_clone"),
    model("PROOF-NAMESPACE-NO-RETENTION-GC", "PROOF", "Independent namespace rejects PGDATA/backup/PITR; model has no retention GC",
          "test_proof_store:test_arbitrary_paths", "test_restore:test_three_forks"),
    model("PROOF-SYMBOLIC-FULL-SEED-REJECTION", "PROOF", "Exact serialized event projection full seed exceeds cap and closes",
          "test_proof_store:test_full_event_projection", "test_proof_store:test_symbolic_digit",
          "test_proof_store:test_small_projection"),
    incomplete("PROOF-FULL-SEED-SUPPORT", "PROOF", "Full-seed resource-envelope within previous resources without protocol/cap change",
               "Defined full 13,824,000-event projection is724,275,461 bytes >268,435,456 file cap and closes; no supported full-seed body or physical resource run. Representation redesign is outside2-09.",
               "test_proof_store:test_full_event_projection"),
    incomplete("PROOF-REAL-STREAM-FSYNC", "PROOF", "Bounded real streaming/body storage outside rollback domains with actual durable fsync/rename",
               "Python tuple-backed MODEL performs no file IO and cannot prove8MiB RSS, physical durability or actual independent storage; 4-07/4-08/5-03."),

    model("PERF-BOTH4H-RETENTION", "PREFLIGHT", "After2-11: rejected BOTH-4h cannot preserve business7d+≤1.5h",
          "test_obligation_vectors:test_both4h_retention_counterexample_exact_rational",
          reason="After2-11 ADR0001 rejects 4h leaves for either keytable, including event4h/business1h; exact counterexample passes as a negative control, not an accepted topology."),
    model("PERF-HOURLY-RETENTION-BOUND", "PREFLIGHT", "After2-11: both UTC hourly keytables have arithmetic healthy bound W+89min<W+90min",
          "test_obligation_vectors:test_hourly_retention_bound_exact",
          "test_obligation_vectors:test_hourly_retention_component_schedule_boundary",
          reason="Integer-microsecond W96h/168h lookup safety and healthy89min arithmetic pass; shared bound checker accepts component schedule60+1+1+26+1+1=90min and rejects that schedule+1us. These are checker controls, not an allowed26min round. 4h and old97h33m negatives remain. Physical lifecycle remains NOT_TESTED in2-10; every new round step must recompute the bound."),
    incomplete("PERF-ONE-EQUIVALENT-TOPOLOGY", "ADMIT", "Council admits exactly one equivalent candidate/topology before freeze",
               "No new candidate/council decision in model-only2-09; separate2-10 must preserve both key retentions, HMAC, W, locks/two kids/deadlines or STOP."),
    incomplete("PERF-THIRTY-MINUTE-DIAGNOSTICS", "DIAG", "≤30min original/one-candidate plans; W±boundary/env/new/existing/two-kid equivalence",
               "SQL diagnostics not run;2-10 only after candidate admission, no second candidate/TTL/topology tuning."),
    incomplete("PERF-FROZEN-ARTIFACTS-CLASSIFIER", "FREEZE", "Premeasurement SQL/source/release/config/resources/seed hashes/run IDs/classifier frozen",
               "No capacity experiment/artifact freeze in2-09;2-10 cannot ex-post tune or rerun negative baseline."),
    incomplete("PERF-FULL-SEED-DISTRIBUTION", "FREEZE", "13,824,000 event +4,838,400 business,50org/400env,10%duplicates/two kids, not UUIDv7",
               "Resource envelope symbolically counts event proof only; it does not populate full performance seed/business distribution.2-10."),
    incomplete("PERF-STATS-PLANS-WRITERS", "FREEZE", "Stats0 before data on parent/leaves, custom plan,48 overlapping writers/lock capacity",
               "No PostgreSQL or timed writer workload in scope;2-10."),
    incomplete("PERF-DEADLINES-NOCANCEL", "FREEZE", "BEGIN≤2s ACK≤25s noCancel,statement0/LOCAL5→0,txn8s lock2s,physical discard",
               "TimeObservation values are axioms, not measured production connection/deadline enforcement;2-10 then runtime2-01/2-03."),
    incomplete("PERF-3300S-ALL-PROFILES", "LOAD", "3300s maximum;3×60warmup;60/60/300measure;B1/10/100 at1000EPS",
               "No timed SQL capacity run; frozen full protocol handed to2-10 unchanged."),
    incomplete("PERF-THRESHOLDS-ERRORS", "LOAD", "lookup p95≤20ms and ACK/all scheduled p95≤200ms; errors/partial/unresolved/drop FAIL",
               "No per-request capacity observations or percentile evidence;2-10. Model runtime is not ACK/lookup latency."),
    incomplete("PERF-BORDERLINE-REPEATS", "LOAD", "16–20ms/160–200ms borderline requires all3×300s PASS; explicit FAIL not retried",
               "Classifier/capacity baseline not executed in2-09;2-10."),
    incomplete("PERF-INSTABILITY-NEGATIVE-BASELINE", "INSTABILITY", "Last-third>1.25×first and>5ms or queuegrowth>1000 FAIL; negative baseline retained",
               "No actual baseline/queue classifier run;2-10."),
    incomplete("PERF-FULL-VECTORS-TELEMETRY", "INSTABILITY", "Full request stages/outcomes/counters,UTC+mono,EPS/drain,CPU/IO/WAL/checkpoint/background",
               "Runner produces model JSON only, not production compact per-request vectors or telemetry;2-10. No subsampling substitution."),
    incomplete("PERF-PHYSICAL-ISOLATION", "BOUNDARY", "Local Docker not production independence; unrelated load never excuses FAIL without causality",
               "No Docker/physical-node isolation or background causality measurement;2-10/5-03."),
    incomplete("GATE-2-01-REMAINS-CLOSED", "GATE", "All frozen obligations plus accepted capacity candidate required for product gate",
               "Model PASS alone cannot satisfy frozen2-08; after2-11 runtime/resource/capacity and excluded physical-continuity risk remain incomplete.2-01 remains CLOSED; no next task or owner/SLO/resource change."),
)

OBLIGATIONS = {item.id: item for item in CATALOG}
if len(OBLIGATIONS) != len(CATALOG):
    raise ValueError("duplicate obligation ID")


def evaluate(item: Obligation, outcomes: Mapping[str, str]) -> dict[str, object]:
    selected: set[str] = set()
    missing = []
    for selector in item.selectors:
        module, prefix = selector.split(":", 1)
        matches = {name for name in outcomes
                   if (name.startswith(module + ".")
                       and name.split(".")[-1].startswith(prefix))
                   or name == "unittest.loader._FailedTest." + module}
        selected.update(matches)
        # unittest records fixture failures/skips as separate _ErrorHolder IDs.
        # Planned identities retain exact class membership when setup prevents
        # every test body from starting; unrelated classes must stay unaffected.
        for name in outcomes:
            fixture = re.fullmatch(
                r"(setUpClass|tearDownClass|setUpModule|tearDownModule) \((.+)\)", name,
            )
            if fixture is None:
                continue
            phase, scope = fixture.groups()
            affected = (scope == module if phase.endswith("Module") else
                        any(test.startswith(scope + ".") for test in matches))
            if affected:
                selected.add(name)
        if not matches:
            missing.append(selector)
    tests = {name: outcomes[name] for name in sorted(selected)}
    status, reason = item.disposition, item.reason
    if any(value in {"FAIL", "ERROR"} for value in tests.values()):
        status, reason = "FAIL", "A required executable model test failed or errored."
    elif missing or any(value != "PASS" for value in tests.values()):
        status = "INCOMPLETE"
        reason = "Required evidence missing/skipped/not completed."
        if item.disposition != "PASS":
            reason += " " + item.reason
    elif status == "PASS" and not tests:
        status, reason = "INCOMPLETE", "No executed required model evidence."
    return {"source": FROZEN_SOURCE + " / " + SECTIONS[item.section],
            "section": item.section, "requirement": item.requirement,
            "tests": tests, "missing_selectors": missing,
            "status": status, "reason": reason}


def overall(matrix: Mapping[str, Mapping[str, object]]) -> str:
    statuses = {row["status"] for row in matrix.values()}
    if "FAIL" in statuses:
        return "FAIL"
    return "PASS" if statuses == {"PASS"} else "INCOMPLETE"
