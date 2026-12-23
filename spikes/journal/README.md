# Journal spike 2-00

This disposable PostgreSQL/SQLx experiment is separate from product code and root Cargo
workspace. PostgreSQL facts, driver facts and prototype policy have distinct requirement IDs
in [requirements.json](requirements.json). [The report](../../docs/reviews/spike-journal.md)
records contradictions and the gate status.

Prerequisites: Docker Compose, Python 3.14, Rust 1.99.1 with rustfmt/clippy; 127.0.0.1 ports
26432, 26433 and 26434 free; more than 10 GiB disk available. The pinned PostgreSQL image
must be available. This uses only the unique `metrilark-spike-journal-200` compose project.
Synthetic fixture roles use local trust authentication; no real `.env` is loaded.

From the worktree root:

```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
df -h /
cargo build --release --locked --manifest-path spikes/journal/Cargo.toml
python3 -B spikes/journal/coordinator/run.py full
```

The full run takes at least twenty minutes for the timed strict matched pair, plus setup,
functional tests and conditional borderline repeats. Its exit code is 2 when all required
observations are valid but the ADR requires review, 1 for missing/invalid evidence, and 0 only
when every assertion meets its requirement. Contradictions must remain in evidence.

The supported complete runtime entrypoint is `run.py full` above. It installs lock_keys
before capacity/load, runs the 48-writer case, resets benchmark journal leaves between
topologies, audits schema and sanitizes metadata. Direct module commands are diagnostic
building blocks, not an alternative complete recipe. The reference experiment ran phases
individually; a monolithic fresh full invocation has not been runtime-verified.

Read-only review and explicit cleanup:

```sh
python3 -B spikes/journal/coordinator/validate.py --check
python3 -B spikes/journal/coordinator/run.py cleanup
```

Run stateful experiments serially. `promote.py` is last: it fences the own old primary, raises
the own replica to 3 GiB/1 GiB shared buffers, restarts it and performs real promotion.
Cleanup removes only this compose project's containers, network and volumes. It resumes
stopped own processes first. Existing evidence is archived by `save` before replacement.
A second full run requires cleanup of an existing owned fixture first.

`benchmark.py` and `src/benchmark.rs` preserve the earlier unlimited diagnostic harness.
Capacity evidence uses `strict_benchmark.py` and the frozen `benchmark-strict` binary mode.
Do not silently replace a failed original result with corrected or fallback measurements.
The corrected offline sidecar tests replay selection/accepted-identity ordering from captured PG suffix; historical fake-sink fields are superseded. It does not test ClickHouse restore deduplication;
that remains the real integration test in ticket 3-07.

Reviewers use `validate.py --check`: it is read-only and returns expected exit2 for the recorded ADR contradictions. Default mode regenerates artifacts and belongs to the developer. Full quantiles were computed in memory; published raw_samples are systematic subsamples, not full latency vectors.

A rerun archives exact existing JSON, stderr and freeze provenance before replacing named
benchmark files. `strict_setup.py` labels the old coordination timestamps as historical
reference only; the harness does not establish current host exclusivity. Coordinate a
current measurement window explicitly when interpreting a new run.

Independent acceptance requires exact measured/warmup phases and all required borderline repeats. Real downstream restore/dedup remains NOT_TESTED (owner3-07), distinct from a valid offline policy observation.
