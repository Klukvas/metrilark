use super::*;

fn hour() -> DateTime<Utc> {
    "2026-01-02T03:00:00Z".parse().unwrap()
}

pub(crate) fn header() -> Header {
    Header {
        operation: Uuid::from_u128(1),
        pause: Uuid::from_u128(6),
        coverage: Uuid::from_u128(2),
        dataset: Uuid::from_u128(3),
        activation: Uuid::from_u128(4),
        volume: Uuid::from_u128(5),
        bootstrap_sha256: [7; 32],
        source_sha256: [13; 32],
        registrations_sha256: [14; 32],
        system_identifier: u64::MAX,
        timeline: 3,
        flush_lsn: 0x1_abcd1234,
        certified: Position { txid: 90, seq: 90 },
        closed_h: 95,
        partitions: vec![
            Partition {
                oid: 8,
                lower: hour(),
                upper: hour() + Duration::hours(1),
            },
            Partition {
                oid: 7,
                lower: hour() + Duration::hours(2),
                upper: hour() + Duration::hours(3),
            },
        ],
    }
}

fn point(n: i64) -> Position {
    Position { txid: 100, seq: n }
}

fn write<W: Write>(w: W, header: &Header) -> (W, Manifest) {
    Body::start(w, header)
        .unwrap()
        .append(point(1), hour() + Duration::hours(2))
        .unwrap()
        .append(point(2), hour() + Duration::microseconds(1))
        .unwrap()
        .finish()
        .unwrap()
}

#[test]
fn the_complete_stream_is_measured_and_verified_against_external_facts() {
    let h = header();
    let (bytes, m) = write(Vec::new(), &h);
    assert_eq!(m, write(io::sink(), &h).1);
    assert_eq!(m.bytes(), bytes.len() as u64);
    assert_eq!(m.rows(), 2);
    assert_eq!(m.sha256(), <[u8; 32]>::from(Sha256::digest(&bytes)));
    let encoded = std::str::from_utf8(&bytes).unwrap();
    assert_eq!(encoded.lines().count(), 3);
    assert!(encoded.contains("\"flush_lsn\":\"1/ABCD1234\""));
    assert!(encoded.contains("\"system_identifier\":\"18446744073709551615\""));
    verify(bytes.as_slice(), &h, m).unwrap();
    let (empty, none) = Body::start(Vec::new(), &h).unwrap().finish().unwrap();
    assert_eq!(none.rows(), 0);
    verify(empty.as_slice(), &h, none).unwrap();
    assert!(verify(empty.as_slice(), &h, m).is_err());
    let mut bad = m;
    bad.sha256[0] ^= 1;
    assert!(verify(bytes.as_slice(), &h, bad).is_err());
    bad.bytes = MAX_PROOF_BODY_BYTES + 1;
    assert!(verify(bytes.as_slice(), &h, bad).is_err());
    for end in [0, 1, empty.len() - 1, bytes.len() - 1] {
        assert!(verify(&bytes[..end], &h, m).is_err());
    }
    for change in [
        encoded.replace("ABCD", "ABCE"),
        encoded.replace("000001Z", "000003Z"),
        encoded.replace("\"oid\":8", "\"oid\":9"),
        encoded.replace("\"100\",\"2\"", "\"100\",\"1\""),
        format!("{encoded}{encoded}"),
    ] {
        assert_ne!(change, encoded);
        assert!(verify(change.as_bytes(), &h, m).is_err());
    }
}

#[test]
fn no_rebinding_even_when_a_replacement_body_is_internally_consistent() {
    let h = header();
    let (bytes, m) = write(Vec::new(), &h);
    for toggle in 0..15 {
        let mut other = h.clone();
        let id = Uuid::from_u128(99);
        match toggle {
            0 => other.operation = id,
            1 => other.dataset = id,
            2 => other.activation = id,
            3 => other.coverage = id,
            4 => other.volume = id,
            5 => other.timeline += 1,
            6 => other.flush_lsn += 1,
            7 => other.closed_h += 1,
            8 => other.certified.seq += 1,
            9 => other.partitions[0].oid += 1,
            10 => other.system_identifier -= 1,
            11 => other.pause = id,
            12 => other.source_sha256[0] ^= 1,
            13 => other.registrations_sha256[0] ^= 1,
            _ => other.bootstrap_sha256[1] ^= 1,
        }
        let (replacement, swapped) = write(Vec::new(), &other);
        assert_ne!(m, swapped);
        assert!(verify(bytes.as_slice(), &other, m).is_err());
        assert!(verify(replacement.as_slice(), &h, swapped).is_err());
    }
}

#[test]
fn only_complete_ordered_hour_children_can_cover_a_row() {
    let h = header();
    for at in [
        hour() - Duration::microseconds(1),
        hour() + Duration::hours(1),
        hour() + Duration::hours(3),
    ] {
        assert!(
            Body::start(Vec::new(), &h)
                .unwrap()
                .append(point(1), at)
                .is_err()
        );
    }
    for toggle in 0..9 {
        let mut bad = h.clone();
        match toggle {
            0 => bad.partitions.clear(),
            1 => bad.partitions.reverse(),
            2 => bad.partitions[0].oid = bad.partitions[1].oid,
            3 => bad.partitions[0].upper += Duration::hours(1),
            4 => bad.partitions[0].lower += Duration::seconds(1),
            5 => bad.partitions.resize(MAX_PARTITIONS + 1, bad.partitions[0]),
            6 => bad.closed_h = 90,
            7 => bad.flush_lsn = 0,
            _ => bad.operation = Uuid::nil(),
        }
        assert!(Body::start(Vec::new(), &bad).is_err());
    }
}
