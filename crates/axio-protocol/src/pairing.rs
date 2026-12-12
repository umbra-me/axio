use crate::{AxioMeta, Empty, Host};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

pub type PairConfirmParams = Empty;
pub type PairConfirmResult = Empty;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairClaimParams {
    pub device_name: String,
    pub platform: String,
    pub proof: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairClaimResult {
    pub device_id: String,
    #[serde(rename = "_meta")]
    pub meta: AxioMeta<PairClaimMeta>,
    pub proof: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairClaimMeta {
    pub host: Host,
}

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct PairCode([u8; 10]);

impl PairCode {
    pub fn from_bytes(bytes: [u8; 10]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 10] {
        &self.0
    }
}

impl fmt::Debug for PairCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairCode([redacted])")
    }
}

impl fmt::Display for PairCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut bytes = [0; 16];
        bytes[6..].copy_from_slice(&self.0);
        let bits = u128::from_be_bytes(bytes);
        for index in (0..16).rev() {
            write!(
                f,
                "{}",
                char::from(ALPHABET[((bits >> (index * 5)) & 31) as usize])
            )?;
            if index != 0 && index % 4 == 0 {
                f.write_str("-")?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidPairCode;

impl fmt::Display for InvalidPairCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected 16 Crockford base32 characters")
    }
}

impl std::error::Error for InvalidPairCode {}

impl FromStr for PairCode {
    type Err = InvalidPairCode;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut bits = 0_u128;
        let mut count = 0;
        for byte in text.bytes().filter(|&byte| byte != b'-') {
            if count == 16 {
                return Err(InvalidPairCode);
            }
            let digit = match byte.to_ascii_uppercase() {
                b'O' => b'0',
                b'I' | b'L' => b'1',
                digit => digit,
            };
            let value = ALPHABET
                .iter()
                .position(|&c| c == digit)
                .ok_or(InvalidPairCode)?;
            bits = (bits << 5) | value as u128;
            count += 1;
        }
        if count != 16 {
            return Err(InvalidPairCode);
        }
        let mut bytes = [0; 10];
        bytes.copy_from_slice(&bits.to_be_bytes()[6..]);
        Ok(Self(bytes))
    }
}
