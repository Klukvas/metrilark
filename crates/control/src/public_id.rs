//! Public identifier packing (ADR-0003 §10). Entropy is supplied by the caller.
const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// 128 bits, padded at the end, followed by the padded IEEE CRC32 of the body.
pub fn encode(environment: &str, entropy: &[u8; 16]) -> Option<String> {
    let prefix = match environment {
        "production" => "mlk_prod_pk_",
        "staging" => "mlk_stg_pk_",
        _ => return None,
    };
    let body = encode_bytes(entropy);
    let checksum = encode_bytes(&crc32(body.as_bytes()).to_be_bytes());
    Some(format!("{prefix}{body}{checksum}"))
}

/// ASCII is checked before case folding; ambiguous Crockford letters are refused.
pub fn normalize(raw: &str) -> Option<String> {
    if !raw.is_ascii() {
        return None;
    }
    let value = raw.to_ascii_lowercase();
    let payload = value
        .strip_prefix("mlk_prod_pk_")
        .or_else(|| value.strip_prefix("mlk_stg_pk_"))?;
    if payload.len() != 33 {
        return None;
    }
    let values: Option<Vec<usize>> = payload
        .bytes()
        .map(|b| ALPHABET.iter().position(|a| *a == b))
        .collect();
    let values = values?;
    if values[25] & 3 != 0 || values[32] & 7 != 0 {
        return None;
    }
    let (body, checksum) = payload.split_at(26);
    (encode_bytes(&crc32(body.as_bytes()).to_be_bytes()) == checksum).then_some(value)
}

fn encode_bytes(bytes: &[u8]) -> String {
    let bits = bytes.len() * 8;
    (0..bits.div_ceil(5))
        .map(|group| {
            let index = (0..5).fold(0usize, |value, bit| {
                let position = group * 5 + bit;
                (value << 1)
                    | if position < bits {
                        usize::from((bytes[position / 8] >> (7 - position % 8)) & 1)
                    } else {
                        0
                    }
            });
            char::from(ALPHABET[index])
        })
        .collect()
}

fn crc32(bytes: &[u8]) -> u32 {
    let crc = bytes.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |value, _| {
            (value >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(value & 1))
        })
    });
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normative_vectors_and_padding() {
        let vectors = [
            (
                "production",
                [0; 16],
                "mlk_prod_pk_00000000000000000000000000tsp03gg",
            ),
            (
                "production",
                [255; 16],
                "mlk_prod_pk_zzzzzzzzzzzzzzzzzzzzzzzzzwnne140g",
            ),
            (
                "staging",
                [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
                "mlk_stg_pk_000g40r40m30e209185gr38e1wgt96pd8",
            ),
        ];
        for (env, bytes, wire) in vectors {
            assert_eq!(encode(env, &bytes).as_deref(), Some(wire));
            assert_eq!(normalize(&wire.to_uppercase()).as_deref(), Some(wire));
        }
        assert!(normalize("mlK_prod_pk_00000000000000000000000000tsp03gg").is_none());
        assert!(normalize("mlk_prod_pk_00000000000000000000000000tsp03gh").is_none());
    }
}
