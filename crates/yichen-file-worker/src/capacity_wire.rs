//! Finite read-only capacity reply; names are native-observed volume scopes.
use serde::{Deserialize, Serialize};
use yichen_file_native::{NativeError, ObjectIdentity, WindowsAvailableSpace,
    WindowsCapacityNamespace, WindowsDirectoryIdentityProof, WindowsIdentityScheme};

use crate::wire::Identity;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Namespace {
    LocalVolume { namespace_utf16: Vec<u16> },
    NetworkShare { source_utf16: Vec<u16> },
}

impl From<WindowsCapacityNamespace> for Namespace {
    fn from(namespace: WindowsCapacityNamespace) -> Self {
        match namespace {
            WindowsCapacityNamespace::LocalVolume { namespace_utf16 } => Self::LocalVolume { namespace_utf16 },
            WindowsCapacityNamespace::NetworkShare { source_utf16 } => Self::NetworkShare { source_utf16 },
        }
    }
}

impl Namespace {
    fn try_native(self) -> Result<WindowsCapacityNamespace, NativeError> {
        let namespace = match self {
            Self::LocalVolume { namespace_utf16 } => WindowsCapacityNamespace::LocalVolume { namespace_utf16 },
            Self::NetworkShare { source_utf16 } => WindowsCapacityNamespace::NetworkShare { source_utf16 },
        };
        if !namespace.validate() { return Err(NativeError::Unavailable); }
        Ok(namespace)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    directory: Identity,
    creation_time: i64,
    volume_serial: u64,
    namespace: Namespace,
    available_to_caller: u64,
}

impl From<WindowsAvailableSpace> for Observation {
    fn from(space: WindowsAvailableSpace) -> Self {
        Self { directory: space.directory.identity.into(), creation_time: space.directory.creation_time,
            volume_serial: space.volume_serial, namespace: space.namespace.into(),
            available_to_caller: space.available_to_caller }
    }
}

impl Observation {
    pub(crate) fn try_native(self, expected_scheme: WindowsIdentityScheme) -> Result<WindowsAvailableSpace, NativeError> {
        let identity = ObjectIdentity::from(self.directory);
        if identity.scheme() != expected_scheme || identity.volume() == 0
            || identity.volume() != self.volume_serial || self.creation_time <= 0 {
            return Err(NativeError::Unavailable);
        }
        Ok(WindowsAvailableSpace {
            directory: WindowsDirectoryIdentityProof { identity, creation_time: self.creation_time },
            volume_serial: self.volume_serial, namespace: self.namespace.try_native()?,
            available_to_caller: self.available_to_caller,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn original() -> Observation {
        WindowsAvailableSpace { directory: WindowsDirectoryIdentityProof {
            identity: ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [9; 16] }, creation_time: 1 },
            volume_serial: 7,
            namespace: WindowsCapacityNamespace::NetworkShare { source_utf16: r"\\server\share".encode_utf16().collect() },
            available_to_caller: 0 }.into()
    }

    #[test]
    fn zero_space_is_truthful_and_wire_roundtrip_preserves_the_original_proof() {
        let encoded = serde_json::to_vec(&original()).unwrap();
        let decoded: Observation = serde_json::from_slice(&encoded).unwrap();
        let space = decoded.try_native(WindowsIdentityScheme::WindowsFileId128).unwrap();
        assert_eq!(space.available_to_caller, 0);
        assert_eq!(space.directory.identity.volume(), 7);
        assert!(space.namespace.validate());
    }

    #[test]
    fn finite_reply_rejects_namespace_suffixes_nuls_and_wrong_original_volume_or_scheme() {
        for units in [vec![], vec![0], vec![1; 32768], r"\\server\share\private".encode_utf16().collect()] {
            let mut reply = original();
            reply.namespace = Namespace::NetworkShare { source_utf16: units };
            assert!(matches!(reply.try_native(WindowsIdentityScheme::WindowsFileId128), Err(NativeError::Unavailable)));
        }
        let mut volume = original(); volume.volume_serial = 8;
        assert!(matches!(volume.try_native(WindowsIdentityScheme::WindowsFileId128), Err(NativeError::Unavailable)));
        let mut birth = original(); birth.creation_time = 0;
        assert!(matches!(birth.try_native(WindowsIdentityScheme::WindowsFileId128), Err(NativeError::Unavailable)));
        assert!(matches!(original().try_native(WindowsIdentityScheme::WindowsFileIndex64), Err(NativeError::Unavailable)));
        let mut value = serde_json::to_value(original()).unwrap();
        value.as_object_mut().unwrap().insert("path".into(), serde_json::json!("not authority"));
        assert!(serde_json::from_value::<Observation>(value).is_err());
    }
}
