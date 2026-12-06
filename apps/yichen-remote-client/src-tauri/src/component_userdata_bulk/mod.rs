//! Finite native byte ownership for the original component userdata tools.
//! This is not a transfer queue, credential store or remote invocation proxy.
mod consumer;
mod driver;
mod intent;
mod result;
mod stage;

pub(crate) use consumer::{CapturedUserDataCall, UserDataBulkKind};
pub(crate) use driver::HeldUserDataUpload;
pub(crate) use intent::UserDataToolIntent;
pub(crate) use result::{
    CapturedUserDataDownload, UserDataResultChunk, UserDataResultReference, VerifiedUserDataResult,
};
pub(crate) use stage::{OwnedByteStage, SealedOwnedBytes, UserDataStageReference};

pub(crate) const USER_DATA_MAX_BYTES: usize = yichen_contracts::COMPONENT_USER_DATA_TRANSFER_MAX_BYTES as usize;
pub(crate) const USER_DATA_BRIDGE_BYTES: usize = 32 * 1024;
pub(crate) const USER_DATA_BULK_DOMAIN: &str = yichen_contracts::COMPONENT_USER_DATA_TRANSFER_DOMAIN;

// A legal list contains at most 4096 entries, each with at most 128
// characters. JSON escaping costs at most six UTF-8 bytes per character;
// eighty further bytes cover the fixed entry fields and separators.
pub(crate) const USER_DATA_LIST_MAX_BYTES: usize = yichen_contracts::COMPONENT_USER_DATA_LIST_TRANSFER_MAX_BYTES as usize;

#[cfg(test)]
mod result_tests;
#[cfg(test)]
mod stage_tests;
