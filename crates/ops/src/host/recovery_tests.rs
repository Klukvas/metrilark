use super::*;
use serde_json::{Value, json};
use std::ffi::OsStr;

fn snapshot() -> Value {
    json!({
        "version":2,"slot":"slot_a","environment":"test","sampler_uid":22002,"sampler_gid":22002,
        "ledger":{"host":"control-pg","port":5432,"database":"metrilark"},
        "sampler":{"host":"journal-pg","port":5433,"database":"journal"}
    })
}
fn parse(input: Value) -> Result<Registration, Closed> {
    Registration::parse(
        input.to_string().as_bytes(),
        Slot::A,
        NodePaths::production().slot_owners,
    )
}

#[test]
fn rejects_aliases_unknown_fields_and_positional_configuration() {
    for uid in [0, u32::MAX, WORKER_UID, 2101, 2102] {
        let mut v = snapshot();
        v["sampler_uid"] = uid.into();
        assert!(parse(v).is_err());
    }
    for (name, value) in [
        ("slot", json!("slot_b")),
        ("version", json!(1)),
        ("version", json!(3)),
        ("command", json!("outside")),
        ("environment", json!("unknown")),
        ("ledger", json!(["db", 1, "metrilark"])),
    ] {
        let mut v = snapshot();
        v[name] = value;
        assert!(parse(v).is_err());
    }
    for name in ["user", "password", "password_file", "options", "sslmode"] {
        let mut v = snapshot();
        v["ledger"][name] = json!("override");
        assert!(parse(v).is_err());
    }
    let dup = snapshot().to_string().replacen('{', "{\"version\":2,", 1);
    assert!(
        Registration::parse(dup.as_bytes(), Slot::A, NodePaths::production().slot_owners).is_err()
    );
}

/// Children run under the registration's own group, never the sampler
/// uid reused as a gid, root's group or a system group (item 5).
#[test]
fn the_sampler_group_is_named_and_never_a_system_group() {
    let mut legacy = snapshot();
    legacy["version"] = json!(1);
    legacy
        .as_object_mut()
        .expect("object")
        .remove("sampler_gid");
    assert!(parse(legacy).is_err(), "a version 1 file has no group");
    let mut missing = snapshot();
    missing
        .as_object_mut()
        .expect("object")
        .remove("sampler_gid");
    assert!(parse(missing).is_err());
    for gid in [
        0,
        4,
        27,
        MIN_SERVICE_GID - 1,
        u32::MAX,
        WORKER_UID,
        2101,
        2102,
    ] {
        let mut v = snapshot();
        v["sampler_gid"] = gid.into();
        assert!(parse(v).is_err(), "gid {gid}");
    }
    let mut own = snapshot();
    own["sampler_gid"] = json!(22010);
    let config = parse(own).expect("a service group");
    assert_eq!(config.account(Login::Sampler).1, 22010);
    assert_eq!(config.account(Login::Ledger).1, WORKER_UID);
    assert_eq!(service_gid(0), Err(Closed::Session));
    assert_eq!(service_gid(MIN_SERVICE_GID), Ok(MIN_SERVICE_GID));
}

#[test]
fn only_expected_logins_are_consulted_before_any_child_or_reservation() {
    let c = parse(snapshot()).expect("fixture");
    for (plan, expected) in [
        (
            Plan::BeforeArchive,
            vec![
                (Login::Ledger, WORKER_UID),
                (Login::Sampler, 22002),
                (Login::Sampler, 22002),
            ],
        ),
        (Plan::ConfirmOnly, vec![(Login::Sampler, 22002)]),
        (Plan::Gap, vec![(Login::Ledger, WORKER_UID)]),
        (
            Plan::Verify,
            vec![(Login::Ledger, WORKER_UID), (Login::Sampler, 22002)],
        ),
    ] {
        let mut seen = Vec::new();
        c.check(plan, |login, uid| {
            seen.push((login, uid));
            Ok(())
        })
        .expect("checked");
        assert_eq!(seen, expected);
        assert!(c.check(plan, |_, _| Err(Closed::Session)).is_err());
    }
    let mut broken = snapshot();
    broken["sampler"]["host"] = json!("postgres://bad");
    let broken = parse(broken).expect("syntax");
    let mut touched = false;
    for (config, plan) in [(&broken, Plan::BeforeArchive), (&broken, Plan::Verify)] {
        assert!(
            config
                .check(plan, |_, _| {
                    touched = true;
                    Ok(())
                })
                .is_err()
        );
        assert!(!touched);
    }
    assert!(broken.check(Plan::Gap, |_, _| Ok(())).is_ok());
}

#[test]
fn exact_entry_point_and_non_secret_environment_round_trip() {
    let c = parse(snapshot()).expect("fixture");
    for mode in [
        Program::WorkerSeal,
        Program::WorkerActuals,
        Program::WorkerHours,
        Program::JournalHold,
        Program::JournalConfirm,
        Program::JournalHours,
    ] {
        let cmd = c.command(mode).expect("allowlisted command");
        assert_eq!(cmd.get_program(), OsStr::new(PROGRAM));
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/")));
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args.len(), 2);
        assert_eq!(args[0], "recovery-service");
        assert_eq!(
            profile::program(args[1].to_str().expect("mode")),
            Some(mode)
        );
        let mut fields = Vec::new();
        for (name, value) in cmd.get_envs() {
            let value = value.expect("value").to_str().expect("text");
            if name == "METRILARK__ENV" {
                assert_eq!(value, "test");
                continue;
            }
            fields.push((name.to_str().expect("key").to_owned(), value.to_owned()));
        }
        let profile = Profile::parse(mode, fields).expect("producer accepts");
        match profile.login {
            Login::Ledger => {
                assert_eq!((profile.host.as_str(), profile.port), ("control-pg", 5432))
            }
            Login::Sampler => {
                assert_eq!((profile.host.as_str(), profile.port), ("journal-pg", 5433))
            }
        }
    }
}

use super::wire::{Intent, Job, ResultPin, Step};
use crate::restore::{
    core::adjudication::{ExposureState, ParentHighwater, Position, RecoverySuffix},
    journal::exposure::ExposureSnapshot,
};
use metrilark_ingestion::budget_sampler::seed::{
    self, ArtifactKind, Cursor, Operation, Origin, Scope, SourceContext,
    sink_actor::gap::ReceiptRef,
};
use metrilark_metering::OriginIdentity;
use tokio::{io::AsyncWriteExt, net::UnixStream};
use uuid::Uuid;

pub(super) fn job() -> Job {
    let origin = Origin {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(2),
        epoch: 1,
    };
    let identity = OriginIdentity {
        dataset_id: origin.dataset_id,
        activation_id: origin.activation_id,
        epoch: 1,
    };
    let high = Some(Position { txid: 10, seq: 10 });
    let hour = "2026-01-01T10:00:00Z".parse().expect("hour");
    let frozen_cut = Cursor {
        origin,
        position: Some(seed::Position { txid: 20, seq: 20 }),
    };
    let journal = ExposureSnapshot {
        frozen_cut,
        h0_hour: Some(hour),
        h0_positions: Some([2; 32]),
        oldest: Some(seed::Position { txid: 19, seq: 19 }),
        highwater: ParentHighwater {
            origin: identity.clone(),
            state: ExposureState::KnownClear,
            covered_cut: high,
            qualified_floor_p: Some(hour),
            continuity_id: Some(Uuid::from_u128(3)),
        },
        suffix: RecoverySuffix {
            origin: identity,
            after: high,
            cut: Some(Position { txid: 20, seq: 20 }),
            count: 2,
            min_accepted_at: Some(hour),
            all_hours: true,
        },
    };
    Job {
        slot: "slot_a".into(),
        sampler_uid: 22002,
        op: Operation {
            operation_id: Uuid::from_u128(4),
            target: Origin {
                activation_id: Uuid::from_u128(5),
                epoch: 2,
                ..origin
            },
            scope: Scope {
                organization: seed::OrganizationScope::All,
                from_hour: hour,
                to_hour: hour + chrono::Duration::hours(1),
            },
            source: SourceContext {
                cp_cursor: Cursor {
                    origin,
                    position: Some(seed::Position { txid: 10, seq: 10 }),
                },
                frozen_cut,
                ordinary_certificate_id: Uuid::from_u128(6),
                hourly_body: None,
                prior_input_body: None,
            },
        },
        step: Step::Before {
            exposure_id: Uuid::from_u128(7),
            journal: Box::new(journal),
        },
    }
}

#[test]
fn retained_capture_and_confirmation_cannot_substitute_for_each_other() -> Result<(), Closed> {
    let mut request = job();
    request.op.target = request.op.source.frozen_cut.origin;
    let Step::Before {
        exposure_id: pause,
        mut journal,
    } = request.step
    else {
        unreachable!()
    };
    journal.oldest = request.op.source.cp_cursor.position;
    let answer = |pause, digest| ResultPin::Retained {
        pause,
        operation: request.op.operation_id,
        digest,
    };
    let digest = Some([5; 32]);
    request.step = Step::Retained {
        pause,
        journal: journal.clone(),
        expected: None,
    };
    assert_eq!(
        request.authorize(Intent::CaptureSource)?,
        Some(Plan::BeforeArchive)
    );
    assert!(request.authorize(Intent::ConfirmOnly).is_err());
    request.validate(&answer(pause, None))?;
    assert!(request.validate(&answer(pause, digest)).is_err());
    assert!(
        request
            .validate(&answer(Uuid::from_u128(99), None))
            .is_err()
    );

    request.step = Step::Retained {
        pause,
        journal: journal.clone(),
        expected: Some([6; 32]),
    };
    assert_eq!(
        request.authorize(Intent::ConfirmOnly)?,
        Some(Plan::ConfirmOnly)
    );
    assert!(request.authorize(Intent::CaptureSource).is_err());
    request.validate(&answer(pause, digest))?;
    assert!(request.validate(&answer(pause, None)).is_err());
    assert!(request.validate(&answer(pause, Some([0; 32]))).is_err());
    request.step = Step::Retained {
        pause,
        journal: journal.clone(),
        expected: Some([0; 32]),
    };
    assert!(request.binding().is_err());
    journal.oldest = journal.frozen_cut.position;
    request.step = Step::Retained {
        pause,
        journal,
        expected: None,
    };
    assert!(request.binding().is_err());
    Ok(())
}

#[tokio::test]
async fn exactly_one_authorized_actor_exchange_including_replay_and_eof() -> Result<(), Closed> {
    let mut before = job();
    let source = ReceiptRef {
        id: Uuid::from_u128(7),
        sha256: [5; 32],
    };
    let mut gap = job();
    gap.step = Step::Gap {
        source,
        archive: None,
        expected: None,
    };
    let mut reopen = job();
    reopen.step = Step::Reopen { source };
    for intent in [
        Intent::CaptureSource,
        Intent::CaptureGap,
        Intent::ConfirmOnly,
        Intent::ReplayGap,
    ] {
        assert_eq!(reopen.authorize(intent), Err(Closed::Session));
    }
    assert_eq!(before.authorize(Intent::CaptureGap), Err(Closed::Session));
    assert_eq!(before.authorize(Intent::ReplayGap), Err(Closed::Session));
    assert_eq!(gap.authorize(Intent::ConfirmOnly), Err(Closed::Session));
    assert_eq!(gap.authorize(Intent::CaptureSource), Err(Closed::Session));
    for (j, intent, plan) in [
        (&before, Intent::CaptureSource, Some(Plan::BeforeArchive)),
        (&before, Intent::ConfirmOnly, Some(Plan::ConfirmOnly)),
        (&reopen, Intent::Reopen, None),
        (&gap, Intent::CaptureGap, Some(Plan::Gap)),
        (&gap, Intent::ReplayGap, None),
    ] {
        let (mut root, mut actor) = UnixStream::pair().expect("pair");
        wire::write(&mut root, j).await?;
        let received: Job = wire::read(&mut actor).await?;
        assert_eq!(received.binding()?, j.binding()?);
        wire::write(&mut actor, &intent).await?;
        assert_eq!(j.authorize(wire::read(&mut root).await?)?, plan);
        let pin = match received.step {
            Step::RetainedAudit { .. } | Step::Retained { .. } | Step::Hours { .. } => {
                unreachable!()
            }
            Step::Prepare { .. } => unreachable!(),
            Step::Before { .. } | Step::Reopen { .. } => ResultPin::Before {
                source,
                window: None,
                sealed_until: j.op.scope.from_hour,
            },
            Step::Gap { .. } => ResultPin::Gap {
                corrections: crate::restore::cp_restore::ledger::held::CorrectionPin {
                    count: 2,
                    sha256: [8; 32],
                },
                receipt: Box::new(seed::Receipt {
                    receipt_id: Uuid::from_u128(8),
                    envelope: seed::Envelope {
                        binding: j.op.binding(ArtifactKind::SeedGapActuals),
                        cursor: j.op.source.cp_cursor,
                        row_count: 2,
                        byte_count: 1000,
                        sha256: [3; 32],
                    },
                }),
            },
        };
        wire::write(&mut actor, &pin).await?;
        actor.shutdown().await.expect("close");
        let answer = wire::read(&mut root).await?;
        wire::end(&mut root).await?;
        j.validate(&answer)?;
        match answer {
            ResultPin::Retained { .. }
            | ResultPin::Collected { .. }
            | ResultPin::Hours { .. }
            | ResultPin::Rechecked { .. }
            | ResultPin::Compared { .. } => {
                unreachable!()
            }
            ResultPin::Prepared { .. } => unreachable!(),
            ResultPin::Before {
                source,
                window,
                sealed_until,
            } => {
                let unaligned = ResultPin::Before {
                    source,
                    window,
                    sealed_until: sealed_until + chrono::Duration::minutes(1),
                };
                assert_eq!(j.validate(&unaligned), Err(Closed::Conflict));
            }
            ResultPin::Gap {
                receipt,
                corrections,
            } => {
                let mut replay = job();
                replay.step = Step::Gap {
                    source,
                    archive: None,
                    expected: Some(receipt.clone()),
                };
                assert_eq!(replay.authorize(Intent::CaptureGap), Err(Closed::Session));
                assert_eq!(replay.authorize(Intent::ReplayGap), Ok(None));
                replay.validate(&ResultPin::Gap {
                    corrections,
                    receipt: receipt.clone(),
                })?;
                let mut changed = receipt.clone();
                changed.receipt_id = Uuid::from_u128(123);
                assert_eq!(
                    replay.validate(&ResultPin::Gap {
                        receipt: changed,
                        corrections
                    }),
                    Err(Closed::Conflict)
                );
                for case in 0..7 {
                    let mut changed = receipt.clone();
                    match case {
                        0 => changed.envelope.binding.operation_id = Uuid::from_u128(404),
                        1 => changed.envelope.cursor = j.op.source.frozen_cut,
                        2 => changed.envelope.row_count = 0,
                        3 => changed.envelope.byte_count = seed::MAX_FILE_BYTES + 1,
                        4 => changed.envelope.sha256 = [0; 32],
                        5 => changed.envelope.binding.target.activation_id = Uuid::from_u128(405),
                        _ => changed.receipt_id = Uuid::nil(),
                    }
                    assert_eq!(
                        j.validate(&ResultPin::Gap {
                            receipt: changed,
                            corrections
                        }),
                        Err(Closed::Conflict)
                    );
                }
            }
        }
    }
    let Step::Before { exposure_id, .. } = &mut before.step else {
        unreachable!()
    };
    *exposure_id = Uuid::from_u128(90);
    assert_eq!(
        before.validate(&ResultPin::Before {
            source,
            window: None,
            sealed_until: before.op.scope.from_hour
        }),
        Err(Closed::Conflict)
    );
    Ok(())
}

#[test]
fn live_source_reply_requires_the_original_cursor_and_its_matching_status() {
    use crate::restore::cp_restore::ledger::held::HeldWindow;
    let mut before = job();
    let cut = before.op.source.frozen_cut;
    before.op.target = cut.origin;
    let exact = HeldWindow {
        cursor: cut,
        status: before.op.live_window_reference(cut).unwrap(),
    };
    let lag = HeldWindow {
        cursor: before.op.source.cp_cursor,
        status: None,
    };
    let source = ReceiptRef {
        id: Uuid::from_u128(7),
        sha256: [9; 32],
    };
    let sealed_until = before.op.scope.from_hour;
    for step in [before.step.clone(), Step::Reopen { source }] {
        before.step = step;
        let valid = |window| {
            before.validate(&ResultPin::Before {
                source,
                sealed_until,
                window,
            })
        };
        assert!(valid(Some(exact)).is_ok());
        assert!(valid(Some(lag)).is_ok());
        assert!(valid(None).is_err());
        assert!(
            valid(Some(HeldWindow {
                status: None,
                ..exact
            }))
            .is_err()
        );
        assert!(
            valid(Some(HeldWindow {
                status: Some(Uuid::new_v4()),
                ..exact
            }))
            .is_err()
        );
        assert!(
            valid(Some(HeldWindow {
                status: exact.status,
                ..lag
            }))
            .is_err()
        );
        let mut wrong = lag;
        wrong.cursor.origin.activation_id = Uuid::new_v4();
        assert!(valid(Some(wrong)).is_err());
        wrong = lag;
        wrong.cursor.position.as_mut().unwrap().txid = 21;
        assert!(valid(Some(wrong)).is_err());
    }
}

#[test]
fn broken_exposure_is_rejected_before_launch_or_reservation() {
    for case in 0..10 {
        let mut j = job();
        let Step::Before { journal, .. } = &mut j.step else {
            unreachable!()
        };
        match case {
            0 => journal.highwater.state = ExposureState::Poisoned,
            1 => journal.highwater.origin.dataset_id = Uuid::from_u128(33),
            2 => journal.suffix.count = 0,
            3 => journal.suffix.all_hours = false,
            4 => journal.h0_positions = None,
            5 => journal.suffix.cut = Some(Position { txid: 19, seq: 19 }),
            6 => journal.oldest = j.op.source.cp_cursor.position,
            7 => journal.highwater.qualified_floor_p = None,
            8 => journal.h0_hour = None,
            _ => journal.highwater.continuity_id = None,
        }
        assert!(j.binding().is_err());
    }
}

#[tokio::test]
async fn refusal_and_trailing_actor_data_are_not_an_acknowledgement() {
    for value in [vec![], vec![0], vec![1, 1], vec![2], vec![1]] {
        let (mut root, mut actor) = UnixStream::pair().expect("pair");
        root.write_all(&value).await.expect("write");
        root.shutdown().await.expect("close");
        let result = super::storage::request(&mut actor, Intent::ConfirmOnly).await;
        assert_eq!(result.is_ok(), value == [1]);
    }
}

#[tokio::test]
async fn prepared_rows_are_bounded_ordered_and_complete() -> Result<(), Closed> {
    use crate::restore::cp_restore::ledger::{
        gap::{GapCorrection, GapKey},
        held::CorrectionPin,
    };
    let hour = job().op.scope.from_hour;
    let rows: Vec<_> = (1..=201)
        .map(|id| GapCorrection {
            key: GapKey {
                organization_id: Uuid::from_u128(id),
                project_id: Uuid::from_u128(77),
                env_kind: "production".into(),
                source_class: "trusted_server".into(),
                hour_utc: hour,
            },
            units: i64::MAX,
            expected_cp_units: 0,
            source_units: i64::MAX,
            retained_overlap_units: 0,
        })
        .collect();
    let pin = |count| CorrectionPin {
        count,
        sha256: [5; 32],
    };
    for n in [0, 1, 95, 96, 97, 201] {
        let (mut actor, mut root) = UnixStream::pair().expect("pair");
        let p = pin(n as u64);
        let send = async {
            wire::write_rows(&mut actor, &rows[..n], p).await?;
            actor.shutdown().await.map_err(|_| Closed::Session)
        };
        let collect = async {
            let got = wire::read_rows(&mut root, p).await?;
            wire::end(&mut root).await?;
            assert_eq!(got, rows[..n]);
            Ok(())
        };
        tokio::try_join!(send, collect)?;
    }
    for case in 0..6 {
        let (mut actor, mut root) = UnixStream::pair().expect("pair");
        let mut bad = rows[..97].to_vec();
        let n = match case {
            0 => {
                bad[96] = bad[95].clone();
                97
            }
            1 => {
                bad.swap(0, 1);
                97
            }
            2 => {
                bad[96].key.env_kind = "x".repeat(17);
                97
            }
            3 => 96,
            4 => 0,
            _ => 97,
        };
        let send = async {
            if case == 5 {
                wire::write(&mut actor, &&bad[..95]).await?;
            } else {
                wire::write_rows(&mut actor, &bad, pin(97)).await?;
            }
            actor.shutdown().await.map_err(|_| Closed::Session)
        };
        let collect = async move {
            wire::read_rows(&mut root, pin(n)).await?;
            wire::end(&mut root).await
        };
        let (_, read) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(send, collect)
        })
        .await
        .expect("refusal must release the peer");
        assert!(read.is_err());
    }
    Ok(())
}
