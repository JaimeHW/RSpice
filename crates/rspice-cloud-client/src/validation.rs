use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(crate) fn valid_timestamp_text(value: &str) -> bool {
    parse_timestamp_text(value).is_some()
}

pub(crate) fn parse_timestamp_text(value: &str) -> Option<OffsetDateTime> {
    if value.is_empty() || value.len() > 64 {
        return None;
    }
    let timestamp = OffsetDateTime::parse(value, &Rfc3339).ok()?;
    (timestamp.format(&Rfc3339).ok().as_deref() == Some(value)).then_some(timestamp)
}

pub(crate) fn decode_lower_hex_sha256(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 {
        return None;
    }
    let mut digest = [0_u8; 32];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        digest[index] = (hex_value(pair[0])? << 4) | hex_value(pair[1])?;
    }
    Some(digest)
}

const fn hex_value(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_and_digests_require_canonical_wire_shapes() {
        assert!(valid_timestamp_text("2026-07-19T00:05:00Z"));
        assert!(valid_timestamp_text("2026-07-19T00:05:00.123456Z"));
        assert!(!valid_timestamp_text("not-a-timestamp"));
        assert!(!valid_timestamp_text("2026-07-19 00:05:00Z"));
        assert!(!valid_timestamp_text("2026-07-19T00:05:00+00:00"));

        assert_eq!(decode_lower_hex_sha256(&"0a".repeat(32)), Some([10; 32]));
        assert!(decode_lower_hex_sha256(&"0A".repeat(32)).is_none());
        assert!(decode_lower_hex_sha256(&"0".repeat(63)).is_none());
    }
}
