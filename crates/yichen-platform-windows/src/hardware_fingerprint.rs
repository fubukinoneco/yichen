use std::error::Error;
use std::fmt;

use sha2::{Digest, Sha256};
use sysinfo::Motherboard;

const FINGERPRINT_DOMAIN: &[u8] = b"yichen.windows.hardware.v1\0";

pub fn current_hardware_fingerprint() -> Result<String, HardwareFingerprintError> {
    let motherboard = Motherboard::new().ok_or(HardwareFingerprintError)?;
    let identifiers = [
        ("serial", motherboard.serial_number()),
        ("vendor", motherboard.vendor_name()),
        ("name", motherboard.name()),
        ("version", motherboard.version()),
    ];
    let mut hasher = Sha256::new();
    hasher.update(FINGERPRINT_DOMAIN);
    let mut included = 0_u8;
    for (label, value) in identifiers {
        let Some(value) = value.map(|value| value.trim().to_owned()) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        included = included.saturating_add(1);
        hasher.update(label.as_bytes());
        hasher.update([0]);
        hasher.update(value.as_bytes());
        hasher.update([0]);
    }
    if included == 0 {
        return Err(HardwareFingerprintError);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareFingerprintError;

impl fmt::Display for HardwareFingerprintError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Windows hardware fingerprint is unavailable")
    }
}

impl Error for HardwareFingerprintError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_fingerprint_is_a_stable_sha256_projection_when_available() {
        let Ok(first) = current_hardware_fingerprint() else {
            return;
        };
        let second = current_hardware_fingerprint().expect("second motherboard read");
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}
