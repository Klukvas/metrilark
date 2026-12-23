# Private ClickHouse guest, ticket 3-00

Финальный runtime-статус 3-00 — **PARTIAL_STOPPED**, единственный tail исчерпан. Native full run на source HEAD `f18b605d8cf925bb5f37a1eb1a5232107e9ba1f7` / tree `638d119d0957ea5229f45e1cd17607d68623d450` до остановки подтвердил 195 млн distinct identities / 377 дат, но не завершил storage или последующие группы. Owner identity READ ConnectionReset привёл к BLOCKED metadata и requested_shutdown точного QEMU, rc −9. Причина reset неизвестна; это не controlled powercut и не engine SLO refutation. Сохранность после остановки не проверялась. HTTP «0 own queries» после потери endpoint не подтверждён. По финальным наблюдениям владельцев процессы и listeners остановлены; диск/runtime/logs сохранены, без нового restart/retry/resume/reseed.

Факты/ограничения и переносимые proofs: final inventory (kept outside the repository). Storage NOT ENTERED; performance, full mutation/fallback, parts-retention peak, fsync-powercut, negative control и ABBA NOT RUN. Исторические NOT RUN статусы ниже относятся к source-preparation границе; команды и протокол не изменены. Сохранённый `vm/runtime/8b04e240e47d48dfb284d43ea9613833/guest.qcow2` не читался для hash/recovery, не перемещался и не удалялся.

Prepared code is **not runtime evidence**. Start only after the parent releases the
heavy slot and writes the exact profile gate accepted by `run.py`. Neither command
creates an authorization gate. Never run powercut alongside full measurements.

From this ticket worktree, after the parent opens the `powercut` gate:

```sh
python3 spikes/clickhouse/run.py --profile powercut \
  --parent-gate spikes/clickhouse/vm/runtime/parent-powercut-gate.json \
  --output spikes/clickhouse/results/powercut-unique-run
```

The exact gate document is `{"ticket":"3-00","profile":"powercut","authorized":true}`.
Direct `powercut.run` calls independently validate it. Choose a fresh output directory
to preserve earlier faults and receipts. A valid data-loss result stays `REFUTED`.

For server-only preparation, the parent opens a separate `full-bootstrap` gate, then keeps this foreground
process alive in its own observable tool session:

```sh
python3 spikes/clickhouse/vm/serve.py \
  --parent-gate spikes/clickhouse/vm/runtime/parent-full-bootstrap-gate.json \
  --output spikes/clickhouse/vm/runtime/full-resources.json
```

The server-only gate is the same exact document with `"profile":"full-bootstrap"`.
It does not authorize a full data run. Full's data runner separately requires a
`"profile":"full"` gate; powercut separately requires `"profile":"powercut"`.
Cross-profile use is refused before mutations in direct and CLI entry points. Feed the resulting
`full_port`, `user` (`default`), and resource JSON into the full runner's endpoint
options. The JSON refreshes every 30 seconds through `Guest.collect_resources`.
It contains actual guest MemTotal, configured memory, CPU count, filesystem free
bytes, service cgroup `memory.max`/`memory.current`, kernel, boot ID, effective QEMU
cache, and ROOT-relative evidence references. After full is finished, interrupt this
one owning process to stop its guest. Both SIGINT and SIGTERM perform cleanup and
publish terminal metadata. A separate guardian owns/reaps the exact QEMU child;
controller pipe EOF (including owner SIGKILL) also kills that child and publishes
`OWNER_LOST`. There is no reconnect/reset/kill-by-pattern CLI. Natural QEMU exit is
never reported as a successful SIGKILL fault: the guardian requires returncode `-9`.
`--http-port` can pin a free loopback port; `--memory-mib`, `--cpus`, `--disk-gib`
and `--clickhouse-memory-mib` expose the bounded resource envelope.

Serving metadata binds resources to the SQL endpoint with `server_uuid`,
`server_version`, `full_port`/`http_port`, `user`, `run_id`, actual `boot_id`,
`status=SERVING`, and `refreshed_at` (UTC). A fresh memory-engine
`spike_vm_identity.binding(run_id String,boot_id String)` has exactly one synthetic
row. The full runner must compare that row and `serverUUID()` through the same
Client/port/user that runs its workload. Missing/restarted/mismatched binding blocks
execution; legitimate VM metadata cannot authorize another Docker endpoint.

The guests use separate UUID runtime directories and separate disks. Powercut uses
2 vCPU, 3072 MiB RAM, a 16 GiB sparse disk and a 1536 MiB ClickHouse service limit.
Full uses 4 vCPU, 16384 MiB RAM, a 128 GiB sparse disk and a verified 12288 MiB service
`MemoryMax`; observed ratio 0.9 gives effective `max_server_memory_usage=11596411699`.
Full uses normal Ubuntu
dirty-page timeouts; powercut deliberately extends both to 600 seconds in positive
and negative experiments. The experiment refuses new heavy work below 10 GiB host
free space. Full's live collector also stops on that boundary.
Bootstrap admission reserves eight additional GiB above that floor. Downloads have
a one-GiB artifact bound and check headroom before each chunk; extraction/seed/
conversion/resize reserve their allocation bounds and monitor exact owned writer
processes. Two additional GiB are reserved before boot/upload; the guardian monitors
that runtime margin every second, stopping only its exact QEMU child on a shortfall.
Failure cleanup removes only exclusive partial files/new disks created by that
operation; existing artifacts and foreign host services are never cleaned by pattern.
External bootstrap writers run under a separate guardian process, not as children
owned only by the controller. Owner-pipe EOF stops/reaps the exact writer and cleans
its previously absent output claims. Extraction create/copy/cleanup is wholly owned
by that guardian; container removal requires the exact name, UUID label, pinned
image and concrete inspected ID. Daemon/ownership uncertainty is reported as blocked.
Artifact downloads also run as independently supervised children, so owner SIGKILL
stops their I/O and removes only the claimed partial. A checksum-verified artifact
is committed without replacement and preserved once complete. Convert, resize and
capacity/backing verification form one guardian-owned disk transaction; any abort
before commit removes only its newly claimed disk, including owner loss during resize.

## Bootstrap and containment

No global installation is needed on the current Mac. Dependencies are Python 3.11+,
`ssh`, `scp`, `ssh-keygen`, `hdiutil`, Docker image extraction, and bundled Docker
QEMU/qemu-img at `/Applications/Docker.app/Contents/MacOS/`. QEMU 8.0.2 was inspected;
HVF execution remains unverified until the authorized run.

`bootstrap.py` pins Ubuntu's dated [20261017 arm64 cloud image](https://cloud-images.ubuntu.com/noble/20261017/)
and matching unpacked kernel/initrd. It checks downloaded files against embedded
SHA-256 values and the official [image checksums](https://cloud-images.ubuntu.com/noble/20261017/SHA256SUMS)
and [kernel/initrd checksums](https://cloud-images.ubuntu.com/noble/20261017/unpacked/SHA256SUMS).
Artifact URLs, hashes, sizes and trust limitations are copied into evidence.
The HTTPS publisher manifest is used; its GPG signature is not independently checked.
The root image is about 588 MB and kernel/initrd about 46 MB; downloads occur only
behind the gate. No artifacts have to be fetched just to run unit tests or `--help`.

The ClickHouse binary comes from the same digest-pinned local image as compose,
using a never-started, UUID-labelled extraction container. The code removes only that
verified container and its own anonymous volumes. It touches no existing ClickHouse
volume. It verifies guest version `26.8.36.3` and records image/binary hashes.
No Docker service, Docker VM power control, firmware install or host setting changes
are involved. The guest has no shared folders, host mounts, virtfs, Docker socket,
host networking or external account. Restricted QEMU user networking exposes only
SSH/HTTP on random loopback ports; guest outbound traffic is disabled. Synthetic
controller/guest-host keys are private-mode files under ignored `vm/runtime/` and
never appear in manifests. [NoCloud](https://docs.cloud-init.io/en/latest/reference/datasources/nocloud.html)
initializes the disposable guest via a private read-only seed image.

## Fault and measurement contract

The virtual disk uses `cache=writeback`, `aio=threads`. Before each fault, QMP
`query-block` must confirm the exact private disk and `cache.no-flush=false`, and
`query-name`/the live child PID command must match the run UUID. See QEMU's
[drive/cache options](https://www.qemu.org/docs/master/system/invocation.html).
QMP uses a mode-0600 Unix socket inside the mode-0700 runtime directory, with a short
relative socket name for Darwin's path limit; it is not exposed on TCP. Metadata
updates use exclusive random temporary files in a private directory and reject
target/parent symlinks, changed ownership, and pre-existing outputs.
The guardian explicitly changes the verified owned socket to 0600 and checks its
inode again; umask alone is not treated as proof of the resulting socket mode.
The guardian then SIGKILLs its unreaped `Popen` child, without a guest shutdown,
QMP quit, sync, cache flush or disk rollback. It boots the **same disk** and requires
a changed Linux boot ID. This discards guest RAM; the host and its storage remain
powered. It does **not** prove physical host/device power-loss behavior.

Positive runs rotate all five worker-table fault placements three times (15 faults).
The five actual worker DDL statements come directly from `full_schema.sql`, including
all columns, types, sort keys, daily partitions and retention. Raw, staging and
quarantine use `ReplacingMergeTree`; dirty/checkpoint use `MergeTree`. Full typed
deterministic rows cover UUIDs, nullable visitors, enums, maps, arrays and timestamps;
the server serializes the complete expected RowBinary **before** the target INSERT.
Dates are explicitly synthetic future storage fixtures (`host UTC date + unique
identifier`), with all actual partition/time fields on that date; they do not prove
that ingestion would admit future-dated events. Guest UTC freshness is checked
before INSERT and a conservative seven-day TTL horizon before recovery loss
classification. Legal expiry or a clock jump blocks the experiment. Actual TTLs
remain enabled and effective DDL/TTL/merge settings are recorded after each reboot.
Before the first dirty control, all binary/helper/service/config and five actual
worker metadata files are verified across a **guest-only** `os.sync()` provisioning
barrier. Its file hashes/DDL and ordering are recorded. No global guest sync or
durability barrier is issued from dirty write through hard cut.
Every table enables both required fsync settings. Persistent merge byte bounds of
one byte prevent merging; effective table settings are saved before/after faults.
Synchronous RowBinary INSERTs have unique row IDs and external fsynced ACK receipts
with HTTP query IDs, exact response-completion timestamps, full-row content hashes
and pre-isolated fresh daily partition IDs. There is **no post-target-ACK query**;
only the necessary external receipt precedes the cut. The test-validity policy is
declared before boot: ACK→confirmed guest death must be ≤250 ms. Kill-call start,
kill-call return and reaped-child death timestamps bracket signal delivery; the
confirmed-death timestamp is the conservative upper bound. Overdue cycles are invalid and
repeat at most three times per placement, then block. This bound is not a production
latency/negligible-cost SLO. After each boot, every ACK so far is checked for exact
full RowBinary content, its isolated partition's active part, `CHECK TABLE`,
empty detached parts and empty physical `detached/broken*` paths.
Intact content with replaced/inactive parts is recorded separately; uncertain part
shape blocks acceptance instead of being mislabelled acknowledged-row loss.
Recovery reads are bounded, buffered with `wait_end_of_query=1`, and require the
exact successful QueryFinish/zero-exception query-log entry before treating bytes
as RowBinary. Late exceptions are protocol-inconclusive; no binary substring scan
is used. Each verified mismatch is adjudicated immediately before any later read.
Physical broken-part scans cover only the five actual worker table UUID data paths;
unrelated system/query-log detached damage is recorded separately as environment
evidence and cannot refute otherwise intact worker ACK content/parts/checks.
Each definitive scoped detached row or verified physical broken path is persisted
and adjudicated immediately, before any later CHECK or read can fail. The same
observation on an invalid/contaminated baseline remains inconclusive/BLOCKED.
Every actual worker data directory must be explicitly accessible; a missing path
cannot pass through an empty glob. Each of the five CHECK TABLE responses must have
a known explicit positive result. Empty/malformed/unknown results block; a valid
explicit negative is a refutation when the fault baseline is valid.
INSERT completion requires `wait_end_of_query=1`, synchronous settings, HTTP200 and
an exactly empty response body. Late exception bytes are preserved as protocol-
inconclusive evidence, without an ACK or fault. This also applies to ABBA inserts.
Invalid-overdue recovery keeps separate raw RowBinary diagnostics. Invalid-trial ACKs
never enter the official valid-trial receipt set. An invalid anomaly discards the
uncertain prior baseline and blocks an overall PASS; later fresh valid trials can
refute only their valid-chain content, not a contaminated earlier receipt set.

Three separate negative faults overwrite a durable baseline on the same guest
filesystem without fsync and persist completion receipts outside the guest.
The guest loops over short writes until all four MiB have been written and reads
the complete guest-visible content back to verify its length/hash, without dirty-
phase fsync, before reporting completion. The controller also validates that receipt.
At least one dirty-content loss is required to establish fault sensitivity. If all
controls persist, positive survival is `BLOCKED`, not strong evidence of durability.
Unexpected bootstrap, acceleration, network or ownership failure is `BLOCKED`.

The separate ABBA measurement schedules 30 one-row INSERTs per block at a 2 INSERT/s
schedule, using identical resources and fixtures with fsync ON/OFF/OFF/ON. Evidence
includes raw HTTP durations, p95, means, ratio, lateness and per-block achieved
cadence. Every slot is checked; missed release slots are skipped rather than issued
in a catch-up burst. Average achieved rate and scheduled-slot coverage are separate.
Both actual table fsync settings are read back for all five targets after every
ALTER group and saved before the block clock starts; mismatches block measurement.
Actual guest RAM/CPU/service cgroup and observed host-load snapshots are collected
before and after every block, outside its clock. A wholly skipped block is preserved
in raw evidence, with rate zero, cadence REFUTED and unavailable p95/ratio as null.
Verified failed blocks and complete measurements are checkpointed with immutable
per-block raw samples and a separate measurement summary before later stages. Each
checkpoint records size and SHA-256 of owned atomic proof copies. Mutable convenience
views and cleanup output are excluded. Empty JSON is rejected; empty RowBinary needs
matching nonempty successful QueryFinish metadata. Worker counterexamples commit their
specific proof immediately, including available ACK/fault-chain receipts. Both outer
error and stop paths reconcile committed facts before marking unfinished work blocked.
Later settings/transport/publication failures retain an earlier
REFUTED fact and record the unfinished work separately. Final fsync restoration is
explicit cleanup: failure records an ERROR hygiene outcome without changing the
completed cadence verdict or unquantified measurement. Stops are recorded after
the known fact and re-raised; validation errors before any verified fact still block.
Missing the scheduled cadence is objectively `REFUTED`. Otherwise this
measurement is `MEASURED_UNQUANTIFIED`, with `criterion_unquantified=true` and
`claim_not_validated=true`: it does not claim that the cost is “незаметна”. Ticket
5-02 should agree numeric p95 overhead and worker-cadence budgets before applying
production SLOs. These one-row inserts do not represent production batches.
The monotonic slot deadline is checked again immediately at the shared INSERT
dispatch boundary; a scheduler pause/oversleep produces a skipped slot without
sending a catch-up request.

## Lightweight verification

The common finish protocol was agreed in the bounded architect/developer/QA
council for this ticket. It reuses `facts.checkpoint`, `resolve_result`,
`record_experiment`, `publish_result`, `reconcile_remaining` and `execute_profile`:

1. Only a validated durable checkpoint with immutable size/SHA-256 proof copies
   authorizes PASS, REFUTED or MEASURED_UNQUANTIFIED. Return values, an in-memory
   Manifest result and convenience sidecars cannot establish a scientific fact.
   Invalid or unreadable proofs replace any previous official projection with
   explicit BLOCKED/unverifiable status; original checkpoint bytes remain intact.
   A positive durability PASS explicitly depends on the same profile's verified
   negative-control PASS checkpoint and pins SHA-256 of the exact validated canonical
   bytes. Every load/publication revalidates that live
   dependency and its proofs. A cached boolean cannot replace it; durability
   REFUTED and the independent ABBA measurement have no sensitivity dependency.
   Canonical evidence-directory/store identities are relative to spike ROOT, so
   relocation does not change the binding. Checkpoints and their immutable proofs
   must belong to that exact evidence directory/store; foreign or symlink targets
   are rejected. No historical/native evidence paths are rewritten.
2. A partial REFUTED fact may become a complete REFUTED fact. Completed facts are
   immutable. Initial critical-proof failure is inconclusive; an exception after
   successful checkpoint replacement reloads the committed fact.
3. Producers commit sufficient counterexample/completion evidence before optional
   cumulative raw output, probe sidecars, logs or progress. Final positive progress
   follows the 15-cut completion commit; ABBA uses the eighth resource snapshot.
   Recovery carries exact RowBinary/completion pairs for every eligible ACK and
   pins both observed body and completion-document digests. Sealing validates every
   body, including nonempty RowBinary, against its QueryFinish metadata and pinned
   digests. A later source change before sealing blocks completion; changing original
   sources after sealing does not alter immutable copies. Completion admits no
   directory-glob evidence. ABBA requires all five proof classes for each of four
   known block indices. The unrelated-damage query follows the positive commit.
4. One resolver handles normal completion, errors, stops and retries. Sidecar and
   manifest writes are independent, bounded projections. Reconciliation visits all
   IDs despite a failed ID; final manifest save is independent of terminal files.
   The bounded final all-ID verification also runs after ordinary completion,
   immediately before final save. Healthy siblings retain their facts; an earlier
   fact whose proof became unverifiable is explicitly projected as BLOCKED.
   A missing checkpoint file or any incomplete required final ID also causes a
   nonzero control outcome after every ID and healthy sibling has been published.
   Rejected evidence paths are described lexically; the error projection does not
   resolve or revalidate that rejected source. A shared VM-owned write guard rejects
   symlink ancestors/foreign targets for sidecars, raw/error responses, receipts,
   immutable proof writes and terminal metadata. Unsafe sidecars are skipped while
   every ID is independently recorded BLOCKED in a safe authoritative Manifest.
   VM callers also guard the Manifest directory before record and final save. If
   that authoritative destination itself is replaced/unavailable, execution fails
   closed/nonzero; it cannot promise persisted BLOCKED there and never writes through
   the foreign link or invents an alternative destination.
5. The first OwnerStopped is sticky across secondary publication/cleanup errors.
   Owned guest close and each final projection are attempted before it is rethrown.
   Ordinary infrastructure/incomplete execution also exits nonzero. A completed
   scientific REFUTED result alone is a normal evidence outcome.
   A VM-only first-signal latch prevents another INSERT, cut or boot after a signal,
   even if a nested layer masks its exception. Stop-preserving cleanup covers real
   recovery metadata, constructor/guest close, controller bootstrap and proof temp
   cleanup. A first stop during final terminal write reaches the remaining control
   sidecar and final manifest metadata. Inconclusive return reasons and measurements
   remain descriptive diagnostics; they do not establish a scientific fact.
   Per-ID controller diagnostic state carries these observations through the final
   manifest/sidecar projection. Requested owned shutdown has a distinct guardian
   command, allowed after admission stops: confirmed cleanup records STOPPED rather
   than unexpected owner EOF/OWNER_LOST, then the original stop propagates. A stop
   before Guest creation records cleanup NOT_STARTED and controller STOPPED.
   The Guest retains its owner handle before launch/initial handshake. If a stop
   interrupts the initial started wait, cleanup queues requested shutdown first,
   then drains at most the optional started frame and shutdown ACK. A consumed or
   already accepted frame never causes a replacement-started wait. The ACK identifies
   the exact child; cleanup retains its confirmed outcome across the constructor's
   exception. Subsequent close uses that outcome, not a false NOT_STARTED claim.
   EOF remains only a genuinely lost-owner or unconfirmed-startup fallback.
6. An invalid-fault anomaly discards old eligible receipts and prevents overall
   PASS. Fresh unique ACKs followed by a valid timely cut can still prove their own
   content loss. Uncertain historical table-health observations remain inconclusive.

The following 12 groups map the agreed matrix to actual test methods. All methods
live in `tests/test_powercut.py` or the imported `vm/test_*.py` modules. Subcases use
tiny private files, actual Manifest disk writes and mocked guest/transport calls.

| Group | Boundary / expected invariant | Actual tests / subcases |
| --- | --- | --- |
| 1 | Before critical proof commit: no fact | `FinishProtocolTests.test_initial_critical_proof_failures_are_ineligible` (`atomic_new`, hash, fsync, link, replace); `PublicationTests.test_initial_counterexample_commit_failure_remains_inconclusive` |
| 2 | Replace committed, then IO error: retain fact and surface infrastructure failure | `FinishProtocolTests.test_postreplace_error_reloads_committed_fact_and_still_surfaces_infra_failure` |
| 3 | Partial enrichment, completed-fact freeze, unsupported metrics | `FinishProtocolTests.test_partial_refutation_can_enrich_to_complete_but_failed_enrichment_keeps_prior`; `test_complete_fact_cannot_be_replaced_by_partial_same_status_or_other_verdict` (PASS/MEASURED/REFUTED); `ControllerTests.test_all_skipped_abba_preserves_raw_zero_rate_null_percentiles_and_block_resources` |
| 4 | Normal return / RAM-only result cannot establish authority | `FinishProtocolTests.test_normal_return_and_ram_only_manifest_never_establish_a_fact`; `test_real_manifest_ram_before_save_failure_is_not_persisted_authority` |
| 5 | Verified row / CHECK / scoped damage commits specific proof immediately | `ControllerTests.test_verified_early_loss_is_adjudicated_before_a_later_read_can_error`; `test_definitive_worker_damage_is_persisted_before_a_later_check_can_fail` (detached/broken × valid/uncertain); `PublicationTests.test_negative_check_commits_specific_proof_before_later_checks`; `FinishProtocolTests.test_definitive_worker_proof_precedes_optional_damage_log` |
| 6 | Independent, bounded sidecar / manifest publication | `FinishProtocolTests.test_persistent_sidecar_failure_still_publishes_fact_and_all_remaining_ids`; `test_real_manifest_ram_before_save_failure_is_not_persisted_authority`; `PublicationTests.test_profile_publication_failures_reconcile_committed_counterexample` |
| 7 | Failed checkpoint resolution does not skip later IDs | `FinishProtocolTests.test_one_checkpoint_resolution_failure_does_not_skip_other_identifiers` |
| 8 | Sticky first stop survives secondary finish failures | `FinishProtocolTests.test_sticky_first_stop_survives_all_secondary_finish_failures` (close, terminal, terminal sidecar, manifest, final save, and three secondary-stop cuts); `PublicationTests.test_profile_stop_after_fact_commit_reconciles_before_unfinished_results` |
| 9 | Terminal artifacts cannot block final manifest save | `FinishProtocolTests.test_stop_outlives_secondary_terminal_sidecar_failure_and_final_save_is_attempted`; same 8 finish-cut subcases |
| 10 | Incomplete control is nonzero; complete scientific refutation may return normally | `FinishProtocolTests.test_incomplete_is_nonzero_but_completed_scientific_refutation_is_normal`; `MeasurementFactTests.test_verified_refuted_block_survives_later_measurement_stage_failure`; restore-failure tests retain the completed fact and surface cleanup failure |
| 11 | Final progress cannot weaken completion; signals still propagate | `MeasurementFactTests.test_closed_stdout_cannot_weaken_either_completed_abba_outcome`; `test_stop_at_last_abba_progress_preserves_completion_and_propagates` (both cadence outcomes); `TrialCompletionTests.test_final_positive_progress_closed_stdout_or_stop_keeps_completed_fact` (actual 15 controller cycles) |
| 12 | Old invalid history versus fresh valid ACK loss | `TrialCompletionTests.test_old_invalid_anomaly_cannot_hide_fresh_timely_ack_loss` (old ACKs 1–5 excluded, fresh missing ACK 6 REFUTED); `ControllerTests.test_invalid_fault_anomaly_is_separate_and_cannot_contaminate_valid_ack_set`; `PublicationTests.test_uncertain_baseline_content_loss_never_commits_official_refutation` |

Additional regressions exercise the same matrix at nested/producer boundaries:

| Existing groups | Actual boundary regressions |
| --- | --- |
| 1, 3 | `TrialCompletionTests.test_positive_cannot_seal_zero_recovery_pairs`; `test_real_recovery_missing_completion_member_cannot_seal_positive`; `MeasurementFactTests.test_each_required_abba_proof_class_is_explicit_and_cannot_be_omitted` (five classes); `test_abba_seals_known_indices_without_a_directory_scan` |
| 4, 6, 7 | `EvidenceBoundaryTests.test_previously_published_fact_becomes_explicit_unverifiable_projection` (PASS/REFUTED × corrupt/remove; actual disk manifest and sidecar, original checkpoint unchanged) |
| 8 | `EvidenceBoundaryTests.test_real_recovery_stop_survives_metadata_io_after_select_or_flush`; `test_nested_guest_close_and_constructor_keep_original_stop`; `test_first_signal_latch_forbids_insert_and_cut_after_a_masked_nested_error` |
| 9 | `FinishProtocolTests.test_first_stop_during_final_terminal_write_updates_remaining_control_metadata` |
| 10 | `EvidenceBoundaryTests.test_inconclusive_return_retains_actual_blocker_without_scientific_authority` |
| 11 | `TrialCompletionTests.test_real_last_recovery_commits_before_optional_unrelated_probe_stop` (real Python recovery/QueryFinish verification with mocked HTTP, 15 cuts, 600 read/completion pairs, 1204 exact proof entries) |

Further same-matrix guards: groups 1/3 use
`TrialCompletionTests.test_retained_nonempty_read_cannot_change_before_final_positive_seal`
and `EvidenceBoundaryTests.test_completion_digest_is_pinned_and_original_sources_may_change_after_sealing`.
Groups 4/7 cover ordinary final revalidation with
`FinishProtocolTests.test_normal_finish_revalidates_old_published_proofs_and_keeps_healthy_siblings`.
Groups 8/9 exercise installed signal handlers, real Guest.close/serve and real guardian
terminal writes with a stub guardian/child in
`RequestedShutdownTests.test_requested_signal_stop_records_real_cleanup_and_terminal_even_before_guest_creation`
and `test_guardian_requested_shutdown_is_stopped_and_distinct_from_owner_eof`.
Group 10 retains all zero-loss observations through real outer finalization in
`FinishProtocolTests.test_outer_finish_keeps_zero_control_candidate_diagnostics`.
The same groups additionally cover live sensitivity dependencies in
`FinishProtocolTests.test_positive_pass_revalidates_sensitivity_dependency_after_later_proof_damage`
(positive PASS, then negative proof loss/corruption) and
`EvidenceBoundaryTests.test_pass_requires_verified_sensitivity_but_refutation_has_no_dependency`;
missing canonical files at ordinary finalization in
`FinishProtocolTests.test_missing_required_checkpoint_at_normal_finish_is_nonzero_after_all_publications`;
and the middle startup window in
`StartupHandoffTests.test_initial_started_wait_stop_keeps_owned_handle_and_confirms_requested_cleanup`
(installed handler, real Guest.boot/OwnedQemu/protocol/terminal paths with a stub
guardian/child, both terminal files STOPPED and the exact mock child reaped).
The boundary matrix additionally includes
`StartupHandoffTests.test_consumed_or_accepted_start_frame_does_not_require_a_second_started_event`
(after readline/before JSON parse, before accept, and already accepted), plus
`EvidenceBoundaryTests.test_intact_foreign_negative_checkpoint_cannot_substitute_for_this_run`
(two real Manifest directories, A negative/positive BLOCKED, A ABBA available,
B unchanged and original checkpoint bytes retained),
`test_positive_dependency_pins_exact_verified_canonical_bytes` and
`test_canonical_proofs_and_sources_reject_symlink_or_foreign_store_targets`.
Whole-directory replacement is covered by
`FinishProtocolTests.test_replaced_whole_evidence_directory_blocks_all_projections_without_foreign_writes`
(two real Manifest directories, non-stop/original-stop branches, all A IDs BLOCKED,
B byte-for-byte unchanged, original A checkpoints preserved) and
`test_replaced_manifest_directory_fails_closed_without_foreign_record_or_finalsave`.
`EvidenceBoundaryTests.test_raw_error_receipt_and_immutable_projection_entrypoints_reject_foreign_ancestor`
checks six direct writer/error entrypoints without an unsafe fallback.

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover \
  -s spikes/clickhouse/tests -p test_powercut.py -v
sh -n spikes/clickhouse/vm/setup.sh
python3 spikes/clickhouse/vm/serve.py --help
```

The source tests cover gate bypass, reused-output byte preservation, no query after
target ACK, bounded overdue faults, sensitivity before first publication, every
cadence slot, natural-exit races, owner EOF/SIGTERM, private relative Unix QMP,
symlink-safe atomic metadata, actual worker DDL, every acknowledged row's content,
sticky refutation, receipt encoding and resource bounds. They start no VM/database.
Current LIGHT preparation checks: 105 unit tests pass; Python AST and shell
syntax checks pass. One unit creates only an owned Unix socket to verify actual
0700→0600 chmod/inode behavior on this Mac; it launches no QEMU. VM launch, native
ClickHouse/query-log probe, ABBA, powercut and full data execution remain NOT RUN.
They require the separate parent VM/heavy agreement after fresh review.
One further unit runs only a tiny owned Python writer to prove independent guardian
EOF stop/reap and partial-file cleanup. No Docker, QEMU, image extraction, download
or database process is started by the unit suite. Check-mode ruff and mypy cover the
25 VM-owned Python files; mypy follows imported modules silently and writes its cache
only below ignored `vm/runtime/`.

Exact current-snapshot check commands, run from this worktree:

Observed GREEN: 105 unit tests; `AST OK: 25 files`; shell syntax and
scoped diff check exit 0; ruff `All checks passed!`; mypy
`Success: no issues found in 25 source files`. These are scoped LIGHT checks,
not native guest/engine or performance evidence.

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s spikes/clickhouse/tests -p test_powercut.py -q
PYTHONDONTWRITEBYTECODE=1 python3 -c 'import ast,pathlib; paths=[pathlib.Path("spikes/clickhouse/powercut.py"),pathlib.Path("spikes/clickhouse/tests/test_powercut.py"),*pathlib.Path("spikes/clickhouse/vm").glob("*.py")]; [ast.parse(p.read_text()) for p in paths]; print("AST OK:",len(paths),"files")'
sh -n spikes/clickhouse/vm/setup.sh
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=spikes/clickhouse/runtime/python-tools python3 -m ruff check --no-cache spikes/clickhouse/powercut.py spikes/clickhouse/vm spikes/clickhouse/tests/test_powercut.py
PYTHONDONTWRITEBYTECODE=1 MYPYPATH=spikes/clickhouse /Library/Frameworks/Python.framework/Versions/3.11/bin/mypy --cache-dir spikes/clickhouse/vm/runtime/mypy-cache --follow-imports=silent spikes/clickhouse/powercut.py spikes/clickhouse/vm spikes/clickhouse/tests/test_powercut.py
git diff --check -- spikes/clickhouse/powercut.py spikes/clickhouse/vm spikes/clickhouse/tests/test_powercut.py
```

Native guest configuration explicitly enables measurement `system.query_log` and
query/profile-event recording. The full runner's preflight must probe one real query
ID and require QueryFinish read/duration/memory/exception metrics before any 195M load.
This synthetic measurement log is separate from production-role/privacy validation.
Resource metadata separates configured values from observations. Actual virtual disk
capacity comes from QMP `inserted.image.virtual-size`, cross-checked with guest vda
sector capacity; it is not copied from the configured 128 GiB value. Full admission
requires configured 16 GiB/4CPU/128 GiB, observed CPU/memory/disk, default user and the
observed 12 GiB service cgroup, with no missing-value defaults.
Private guest isolation does not mean a globally idle host. Foreign host workloads
are never managed by this profile; observed host load/resource context is retained
separately from the guest configuration.
Recovery assigns a query ID before transport begins. Harness TransportError partial
bytes (bounded capture), status and original evidence path are retained in the
protocol-inconclusive diagnostic, even for HTTP body truncation before Reply exists;
partial bytes are never interpreted as a complete RowBinary row.
The independent `full-scrub-tiny` profile is accepted only when a caller explicitly
requests that exact gate scope. It does not authorize full, bootstrap or powercut
execution; cross-profile rejection is covered by the scoped controller tests.

No commit, push, main mutation, next task or external write is part of this VM subtask.
