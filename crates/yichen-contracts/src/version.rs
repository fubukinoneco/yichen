use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

impl ProtocolVersion {
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }

    pub fn validate_current(self) -> Result<(), ContractValidationError> {
        if self != CURRENT_PROTOCOL_VERSION {
            return Err(ContractValidationError::new(
                "protocol_version",
                "is not supported by this local contract boundary",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ProtocolCompatibility {
    Compatible,
    PeerTooOld,
    PeerTooNew,
    IncompatibleMajor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ProtocolSupport {
    pub minimum: ProtocolVersion,
    pub current: ProtocolVersion,
}

impl ProtocolSupport {
    pub fn classify(
        self,
        peer: ProtocolVersion,
    ) -> Result<ProtocolCompatibility, ContractValidationError> {
        self.validate()?;
        if peer.major != self.current.major {
            return Ok(ProtocolCompatibility::IncompatibleMajor);
        }
        if peer.minor < self.minimum.minor {
            return Ok(ProtocolCompatibility::PeerTooOld);
        }
        if peer.minor > self.current.minor {
            return Ok(ProtocolCompatibility::PeerTooNew);
        }
        Ok(ProtocolCompatibility::Compatible)
    }

    pub fn validate(self) -> Result<(), ContractValidationError> {
        if self.minimum.major != self.current.major {
            return Err(ContractValidationError::new(
                "protocol_support",
                "minimum and current major versions must match",
            ));
        }
        if self.minimum.minor > self.current.minor {
            return Err(ContractValidationError::new(
                "protocol_support",
                "minimum version must not exceed current version",
            ));
        }
        Ok(())
    }
}

pub const MINIMUM_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(0, 1);
pub const CURRENT_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(0, 1);
pub const CURRENT_PROTOCOL_SUPPORT: ProtocolSupport = ProtocolSupport {
    minimum: MINIMUM_PROTOCOL_VERSION,
    current: CURRENT_PROTOCOL_VERSION,
};

#[cfg(test)]
mod tests {
    use super::{
        CURRENT_PROTOCOL_SUPPORT, ProtocolCompatibility, ProtocolSupport, ProtocolVersion,
    };

    #[test]
    fn support_window_classifies_old_new_and_other_major_peers() {
        let support = ProtocolSupport {
            minimum: ProtocolVersion::new(0, 2),
            current: ProtocolVersion::new(0, 4),
        };
        assert_eq!(
            support
                .classify(ProtocolVersion::new(0, 1))
                .expect("valid support window"),
            ProtocolCompatibility::PeerTooOld
        );
        assert_eq!(
            support
                .classify(ProtocolVersion::new(0, 3))
                .expect("valid support window"),
            ProtocolCompatibility::Compatible
        );
        assert_eq!(
            support
                .classify(ProtocolVersion::new(0, 5))
                .expect("valid support window"),
            ProtocolCompatibility::PeerTooNew
        );
        assert_eq!(
            support
                .classify(ProtocolVersion::new(1, 0))
                .expect("valid support window"),
            ProtocolCompatibility::IncompatibleMajor
        );
        assert_eq!(
            CURRENT_PROTOCOL_SUPPORT
                .classify(ProtocolVersion::new(0, 1))
                .expect("current support window"),
            ProtocolCompatibility::Compatible
        );
    }

    #[test]
    fn invalid_support_window_is_rejected() {
        let support = ProtocolSupport {
            minimum: ProtocolVersion::new(0, 4),
            current: ProtocolVersion::new(0, 2),
        };
        assert!(support.classify(ProtocolVersion::new(0, 3)).is_err());
    }

    #[test]
    fn local_contract_boundaries_require_the_current_version() {
        assert!(CURRENT_PROTOCOL_SUPPORT.current.validate_current().is_ok());
        assert!(ProtocolVersion::new(0, 2).validate_current().is_err());
        assert!(ProtocolVersion::new(1, 0).validate_current().is_err());
    }
}
