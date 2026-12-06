use serde::{Deserialize, Serialize};

use crate::Ciphertext;
use crate::encoding::{decode, encode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SealedContainerErrorKind {
    Empty,
    TooLarge,
    Malformed,
}

pub(crate) struct SealedContainer {
    pub(crate) magic: String,
    pub(crate) version: u16,
    pub(crate) header_bytes: Vec<u8>,
    pub(crate) ciphertext: Ciphertext,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SealedContainerWire {
    pub(crate) magic: String,
    pub(crate) container_version: u16,
    pub(crate) header: String,
    pub(crate) ciphertext: String,
}

pub(crate) fn seal_container(
    magic: &str,
    version: u16,
    header_bytes: &[u8],
    ciphertext: &Ciphertext,
) -> Result<Vec<u8>, SealedContainerErrorKind> {
    serde_json::to_vec(&SealedContainerWire {
        magic: magic.to_owned(),
        container_version: version,
        header: encode(header_bytes),
        ciphertext: encode(ciphertext.as_bytes()),
    })
    .map_err(|_| SealedContainerErrorKind::Malformed)
}

pub(crate) fn parse_container(
    bytes: &[u8],
    max_bytes: u64,
) -> Result<SealedContainer, SealedContainerErrorKind> {
    if bytes.is_empty() {
        return Err(SealedContainerErrorKind::Empty);
    }
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(SealedContainerErrorKind::TooLarge);
    }
    let wire: SealedContainerWire =
        serde_json::from_slice(bytes).map_err(|_| SealedContainerErrorKind::Malformed)?;
    if serde_json::to_vec(&wire).map_err(|_| SealedContainerErrorKind::Malformed)? != bytes {
        return Err(SealedContainerErrorKind::Malformed);
    }
    let header_bytes = decode(&wire.header).map_err(|()| SealedContainerErrorKind::Malformed)?;
    let ciphertext = Ciphertext::from_bytes(
        decode(&wire.ciphertext).map_err(|()| SealedContainerErrorKind::Malformed)?,
    )
    .map_err(|_| SealedContainerErrorKind::Malformed)?;
    Ok(SealedContainer {
        magic: wire.magic,
        version: wire.container_version,
        header_bytes,
        ciphertext,
    })
}
