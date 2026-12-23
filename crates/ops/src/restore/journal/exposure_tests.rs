use super::*;

fn pos(txid: u64, seq: i64) -> Position {
    Position { txid, seq }
}

fn hour(h: u8) -> DateTime<Utc> {
    format!("2026-01-01T{h:02}:00:00Z").parse().expect("hour")
}

fn evidence(after: Option<Position>) -> (ParentHighwater, RecoverySuffix) {
    let origin = OriginIdentity {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(2),
        epoch: 1,
    };
    (
        ParentHighwater {
            origin: origin.clone(),
            covered_cut: after,
            state: ExposureState::KnownClear,
            qualified_floor_p: Some(hour(8)),
            continuity_id: Some(Uuid::from_u128(3)),
        },
        RecoverySuffix {
            origin,
            after,
            cut: None,
            count: 0,
            min_accepted_at: None,
            all_hours: true,
        },
    )
}

#[test]
fn positive_positions_are_bounded_by_the_epoch() {
    assert_eq!(position(None, None, 1), Ok(None));
    let end = 1_i64 << 40;
    assert_eq!(
        position(Some("1".into()), Some(end), 1),
        Ok(Some(pos(1, end)))
    );
    for (txid, seq) in [
        (None, Some(1)),
        (Some("1"), None),
        (Some("0"), Some(1)),
        (Some("9223372036854775808"), Some(1)),
        (Some("1"), Some(-1)),
        (Some("1"), Some(0)),
        (Some("1"), Some(end + 1)),
    ] {
        assert!(position(txid.map(str::to_owned), seq, 1).is_err());
    }
}

#[test]
fn no_retained_suffix_preserves_the_covered_cut_including_explicit_bottom() {
    for after in [None, Some(pos(30, 3))] {
        let (h, suffix) = evidence(after);
        let snap = finish(h, None, suffix).expect("empty");
        assert_eq!(snap.frozen_cut.position, after.map(wire));
        assert_eq!(snap.h0_hour, None);
        assert_eq!(snap.oldest, None);
        assert_eq!(snap.suffix.cut, None);
    }
    let (h, suffix) = evidence(Some(pos(30, 3)));
    let snap = finish(h, Some((pos(9, 8), hour(4))), suffix).expect("prefix only");
    assert_eq!(snap.frozen_cut.position, Some(wire(pos(30, 3))));
    assert_eq!(snap.oldest, Some(wire(pos(9, 8))));
    assert_eq!(snap.h0_hour, Some(hour(4)));
}

#[test]
fn first_hour_is_separate_from_the_minimum_and_the_frozen_position_is_exact() {
    let (h, mut suffix) = evidence(Some(pos(90, 12)));
    suffix.cut = Some(pos(101, 2));
    suffix.count = 2;
    suffix.min_accepted_at = Some(hour(7));
    let snap = finish(h, Some((pos(99, 13), hour(9))), suffix).expect("suffix");
    assert_eq!(snap.h0_hour, Some(hour(9)));
    assert_eq!(snap.oldest, Some(wire(pos(99, 13))));
    assert_eq!(snap.suffix.min_accepted_at, Some(hour(7)));
    assert_eq!(snap.frozen_cut.position, Some(wire(pos(101, 2))));
    let mut op = seed::Operation {
        operation_id: Uuid::from_u128(4),
        target: snap.frozen_cut.origin,
        scope: seed::Scope {
            organization: seed::OrganizationScope::All,
            from_hour: hour(8),
            to_hour: hour(10),
        },
        source: seed::SourceContext {
            ordinary_certificate_id: Uuid::from_u128(5),
            cp_cursor: seed::Cursor {
                origin: snap.frozen_cut.origin,
                position: Some(wire(pos(70, 5))),
            },
            frozen_cut: snap.frozen_cut,
            hourly_body: None,
            prior_input_body: None,
        },
    };
    snap.check_operation(&op).expect("exact");
    for cut in [pos(101, 1), pos(101, 3)] {
        op.source.frozen_cut.position = Some(wire(cut));
        assert!(snap.check_operation(&op).is_err());
    }
    op.source.frozen_cut = snap.frozen_cut;
    op.source.frozen_cut.origin.activation_id = Uuid::from_u128(6);
    op.source.cp_cursor.origin = op.source.frozen_cut.origin;
    assert!(snap.check_operation(&op).is_err());
}

#[test]
fn a_contradictory_suffix_never_yields_an_operation_cut() {
    let (h, mut suffix) = evidence(Some(pos(20, 2)));
    let first = Some((pos(21, 3), hour(9)));
    assert!(finish(h.clone(), first, suffix.clone()).is_err());
    suffix.cut = Some(pos(22, 4));
    assert!(finish(h.clone(), first, suffix.clone()).is_err());
    suffix.count = 2;
    assert!(finish(h.clone(), first, suffix.clone()).is_err());
    suffix.min_accepted_at = Some(hour(8));
    assert!(finish(h.clone(), None, suffix.clone()).is_err());
    suffix.cut = Some(pos(20, 2));
    assert!(finish(h, first, suffix).is_err());
}
