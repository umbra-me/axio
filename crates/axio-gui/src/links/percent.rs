//! Percent-decoding for link components.
//!
//! This is decoding only: `+` stays `+`, and the result is checked as
//! UTF-8. Callers reject NUL and other control characters themselves.

/// Why a percent-encoded component could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PercentError {
    /// A `%` was not followed by two hex digits.
    Truncated,
    /// A `%` was followed by a non-hex digit.
    BadHex,
    /// The decoded bytes were not UTF-8.
    InvalidUtf8,
}

/// Decode `%HH` sequences. The input is not modified except for those
/// sequences, and the decoded bytes must be UTF-8.
pub fn percent_decode(input: &str) -> Result<String, PercentError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(PercentError::Truncated);
            }
            let hi = hex(bytes[i + 1]).ok_or(PercentError::BadHex)?;
            let lo = hex(bytes[i + 2]).ok_or(PercentError::BadHex)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| PercentError::InvalidUtf8)
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_hex_and_leaves_plus_alone() {
        assert_eq!(percent_decode("a%20b").unwrap(), "a b");
        assert_eq!(percent_decode("a+b").unwrap(), "a+b");
        assert_eq!(percent_decode("%2F").unwrap(), "/");
        assert_eq!(percent_decode("%2e%2e").unwrap(), "..");
        assert_eq!(percent_decode("%2E%2E").unwrap(), "..");
        assert_eq!(percent_decode("%25").unwrap(), "%");
        assert_eq!(percent_decode("100%25%20done").unwrap(), "100% done");
        assert_eq!(percent_decode("caf%C3%A9").unwrap(), "café");
        assert_eq!(percent_decode("plain").unwrap(), "plain");
        assert_eq!(percent_decode("").unwrap(), "");
    }

    #[test]
    fn rejects_bad_sequences_and_invalid_utf8() {
        assert_eq!(percent_decode("%").unwrap_err(), PercentError::Truncated);
        assert_eq!(percent_decode("%2").unwrap_err(), PercentError::Truncated);
        assert_eq!(percent_decode("a%2").unwrap_err(), PercentError::Truncated);
        assert_eq!(percent_decode("%ZZ").unwrap_err(), PercentError::BadHex);
        assert_eq!(percent_decode("%2g").unwrap_err(), PercentError::BadHex);
        assert_eq!(percent_decode("%GG").unwrap_err(), PercentError::BadHex);
        assert_eq!(
            percent_decode("%FF").unwrap_err(),
            PercentError::InvalidUtf8
        );
        assert_eq!(
            percent_decode("%C0%80").unwrap_err(),
            PercentError::InvalidUtf8
        );
        assert_eq!(
            percent_decode("%E0%80%80").unwrap_err(),
            PercentError::InvalidUtf8
        );
        assert_eq!(
            percent_decode("%C3%28").unwrap_err(),
            PercentError::InvalidUtf8
        );
    }

    #[test]
    fn nul_is_a_decoded_byte_not_a_decode_error() {
        assert_eq!(percent_decode("%00").unwrap(), "\0");
    }
}
