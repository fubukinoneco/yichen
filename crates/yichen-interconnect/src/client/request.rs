use std::time::{SystemTime, UNIX_EPOCH};

use yichen_contracts::{
    REMOTE_PROTOCOL_SUPPORT, RemoteHandshakeHello, RemoteHandshakeIntent, TraceContext,
};
use yichen_identity::IdentityCrypto;

pub fn unix_time_ms() -> Result<u64, &'static str> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .ok_or("desktop.clock_unavailable")
}

pub fn random_hex<const N: usize>() -> Result<String, &'static str> {
    if N == 0 || N > 64 {
        return Err("desktop.random_unavailable");
    }
    let bytes = IdentityCrypto::new().random_identifier::<64>()
        .map_err(|_| "desktop.random_unavailable")?;
    if bytes[..N].iter().all(|byte| *byte == 0) {
        return Err("desktop.random_unavailable");
    }
    Ok(hex(&bytes[..N]))
}

pub fn member_hello(
    person_id: &str,
    device_id: &str,
    workspace_id: &str,
    mut requested_capabilities: Vec<String>,
    now: u64,
) -> Result<RemoteHandshakeHello, &'static str> {
    requested_capabilities.sort();
    let hello = RemoteHandshakeHello {
        protocol_support: REMOTE_PROTOCOL_SUPPORT,
        trace: TraceContext::root(random_hex::<16>()?, random_hex::<8>()?)
            .map_err(|_| "remote.trace_unavailable")?,
        handshake_id: random_hex::<16>()?,
        target_workspace_id: workspace_id.to_owned(),
        person_id: person_id.to_owned(),
        device_id: device_id.to_owned(),
        intent: RemoteHandshakeIntent::MemberAuthentication,
        requested_capabilities,
        client_nonce: random_hex::<32>()?,
        client_time_unix_ms: now,
    };
    hello.validate().map_err(|_| "remote.hello_invalid")?;
    Ok(hello)
}

pub(super) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

pub(super) fn decode_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    if value.len() != N * 2 || !value.is_ascii() {
        return None;
    }
    let mut result = [0; N];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        let digit = |byte| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        result[index] = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(result)
}
pub use yichen_contracts::WORKSPACE_LOCAL_FILES_METADATA_CAPABILITY as LOCAL_FILES_METADATA_CAPABILITY;

