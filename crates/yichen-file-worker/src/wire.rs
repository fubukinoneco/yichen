use serde::{Deserialize, Serialize};
use std::{
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};
use yichen_file_native::{
    ConnectedRoot, NativeError, ObjectIdentity, ObjectSnapshot, WindowsApiEvidence,
    WindowsContinuityProfile, WindowsDirectoryIdentityProof, WindowsIdentityScheme,
    WindowsRemoteProtocolEvidence, WindowsRootContinuityEvidence, WindowsSourceProvider,
    WindowsVolumeEvidence,
};

pub(crate) fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().collect()
}
pub(crate) fn os(value: &[u16]) -> OsString {
    OsString::from_wide(value)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Scheme {
    Id128,
    Index64,
}
impl From<WindowsIdentityScheme> for Scheme {
    fn from(value: WindowsIdentityScheme) -> Self {
        match value {
            WindowsIdentityScheme::WindowsFileId128 => Self::Id128,
            WindowsIdentityScheme::WindowsFileIndex64 => Self::Index64,
        }
    }
}
impl From<Scheme> for WindowsIdentityScheme {
    fn from(value: Scheme) -> Self {
        match value {
            Scheme::Id128 => Self::WindowsFileId128,
            Scheme::Index64 => Self::WindowsFileIndex64,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Identity {
    Id128 { volume: u64, file_id: [u8; 16] },
    Index64 { volume: u32, file_index: u64 },
}
impl From<ObjectIdentity> for Identity {
    fn from(value: ObjectIdentity) -> Self {
        match value {
            ObjectIdentity::WindowsFileId128 { volume, file_id } => Self::Id128 { volume, file_id },
            ObjectIdentity::WindowsFileIndex64 { volume, file_index } => {
                Self::Index64 { volume, file_index }
            }
        }
    }
}
impl From<Identity> for ObjectIdentity {
    fn from(value: Identity) -> Self {
        match value {
            Identity::Id128 { volume, file_id } => Self::WindowsFileId128 { volume, file_id },
            Identity::Index64 { volume, file_index } => {
                Self::WindowsFileIndex64 { volume, file_index }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    pub identity: Identity,
    pub directory: bool,
    pub length: u64,
    pub creation_time: i64,
    pub last_write_time: i64,
    pub change_time: i64,
    pub attributes: u32,
}
impl From<ObjectSnapshot> for Snapshot {
    fn from(s: ObjectSnapshot) -> Self {
        Self {
            identity: s.identity.into(),
            directory: s.directory,
            length: s.length,
            creation_time: s.creation_time,
            last_write_time: s.last_write_time,
            change_time: s.change_time,
            attributes: s.attributes,
        }
    }
}
impl From<Snapshot> for ObjectSnapshot {
    fn from(s: Snapshot) -> Self {
        Self {
            identity: s.identity.into(),
            directory: s.directory,
            length: s.length,
            creation_time: s.creation_time,
            last_write_time: s.last_write_time,
            change_time: s.change_time,
            attributes: s.attributes,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Error {
    InvalidName,
    Unavailable,
    SourceUnsupported,
    SourceUnavailable,
    Conflict,
    NotFound,
    AccessDenied,
    EffectUncertain,
    UnsafeObject,
    UnsupportedIdentityProfile,
    VersionConflict,
    LimitExceeded,
}
impl From<NativeError> for Error {
    fn from(value: NativeError) -> Self {
        match value {
            NativeError::InvalidName => Self::InvalidName,
            NativeError::Unavailable => Self::Unavailable,
            NativeError::SourceUnsupported => Self::SourceUnsupported,
            NativeError::SourceUnavailable => Self::SourceUnavailable,
            NativeError::Conflict => Self::Conflict,
            NativeError::NotFound => Self::NotFound,
            NativeError::AccessDenied => Self::AccessDenied,
            NativeError::EffectUncertain => Self::EffectUncertain,
            NativeError::UnsafeObject => Self::UnsafeObject,
            NativeError::UnsupportedIdentityProfile => Self::UnsupportedIdentityProfile,
            NativeError::VersionConflict => Self::VersionConflict,
            NativeError::LimitExceeded => Self::LimitExceeded,
        }
    }
}
impl From<Error> for NativeError {
    fn from(value: Error) -> Self {
        match value {
            Error::InvalidName => Self::InvalidName,
            Error::Unavailable => Self::Unavailable,
            Error::SourceUnsupported => Self::SourceUnsupported,
            Error::SourceUnavailable => Self::SourceUnavailable,
            Error::Conflict => Self::Conflict,
            Error::NotFound => Self::NotFound,
            Error::AccessDenied => Self::AccessDenied,
            Error::EffectUncertain => Self::EffectUncertain,
            Error::UnsafeObject => Self::UnsafeObject,
            Error::UnsupportedIdentityProfile => Self::UnsupportedIdentityProfile,
            Error::VersionConflict => Self::VersionConflict,
            Error::LimitExceeded => Self::LimitExceeded,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Root {
    pub path: Vec<u16>,
    pub source: Vec<u16>,
    pub label: String,
    pub network: bool,
}
impl From<&ConnectedRoot> for Root {
    fn from(root: &ConnectedRoot) -> Self {
        Self {
            path: wide(root.path.as_os_str()),
            source: wide(&root.source),
            label: root.label.clone(),
            network: root.network,
        }
    }
}
impl From<Root> for ConnectedRoot {
    fn from(root: Root) -> Self {
        Self {
            path: PathBuf::from(os(&root.path)),
            source: os(&root.source),
            label: root.label,
            network: root.network,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum Provider {
    Local,
    Lanman { remote_source: Vec<u16> },
    Unverified,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum RemoteProtocol {
    Available {
        protocol: u32,
        major: u16,
        minor: u16,
        revision: u16,
        flags: u32,
    },
    Unavailable {
        windows_error: u32,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Volume {
    Available {
        filesystem_name: Vec<u16>,
        volume_serial: u32,
        flags: u32,
        maximum_component_length: u32,
    },
    Unavailable { windows_error: u32 },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Continuity {
    pub scheme: Scheme,
    pub provider: Provider,
    pub volume: Volume,
    pub directories: Vec<(Identity, i64)>,
    pub remote_protocol: RemoteProtocol,
}
impl From<WindowsRootContinuityEvidence> for Continuity {
    fn from(value: WindowsRootContinuityEvidence) -> Self {
        let p = value.profile;
        Self {
            scheme: p.scheme.into(),
            provider: match p.provider {
                WindowsSourceProvider::LocalKernelVolume => Provider::Local,
                WindowsSourceProvider::WindowsLanmanRedirector { remote_source } => {
                    Provider::Lanman {
                        remote_source: wide(&remote_source),
                    }
                }
                WindowsSourceProvider::Unverified => Provider::Unverified,
            },
            volume: match p.volume {
                WindowsApiEvidence::Available(volume) => Volume::Available {
                    filesystem_name: wide(&volume.filesystem_name),
                    volume_serial: volume.volume_serial,
                    flags: volume.flags,
                    maximum_component_length: volume.maximum_component_length,
                },
                WindowsApiEvidence::Unavailable { windows_error } => Volume::Unavailable { windows_error },
            },
            directories: value
                .directories
                .into_iter()
                .map(|v| (v.identity.into(), v.creation_time))
                .collect(),
            remote_protocol: match p.remote_protocol {
                WindowsApiEvidence::Available(v) => RemoteProtocol::Available {
                    protocol: v.protocol,
                    major: v.major_version,
                    minor: v.minor_version,
                    revision: v.revision,
                    flags: v.flags,
                },
                WindowsApiEvidence::Unavailable { windows_error } => {
                    RemoteProtocol::Unavailable { windows_error }
                }
            },
        }
    }
}
impl From<Continuity> for WindowsRootContinuityEvidence {
    fn from(value: Continuity) -> Self {
        Self {
            profile: WindowsContinuityProfile {
                scheme: value.scheme.into(),
                provider: match value.provider {
                    Provider::Local => WindowsSourceProvider::LocalKernelVolume,
                    Provider::Lanman { remote_source } => {
                        WindowsSourceProvider::WindowsLanmanRedirector {
                            remote_source: os(&remote_source),
                        }
                    }
                    Provider::Unverified => WindowsSourceProvider::Unverified,
                },
                volume: match value.volume {
                    Volume::Available { filesystem_name, volume_serial, flags, maximum_component_length } =>
                        WindowsApiEvidence::Available(WindowsVolumeEvidence {
                            filesystem_name: os(&filesystem_name), volume_serial, flags, maximum_component_length,
                        }),
                    Volume::Unavailable { windows_error } => WindowsApiEvidence::Unavailable { windows_error },
                },
                remote_protocol: match value.remote_protocol {
                    RemoteProtocol::Available {
                        protocol,
                        major,
                        minor,
                        revision,
                        flags,
                    } => WindowsApiEvidence::Available(WindowsRemoteProtocolEvidence {
                        protocol,
                        major_version: major,
                        minor_version: minor,
                        revision,
                        flags,
                    }),
                    RemoteProtocol::Unavailable { windows_error } => {
                        WindowsApiEvidence::Unavailable { windows_error }
                    }
                },
            },
            directories: value
                .directories
                .into_iter()
                .map(|(identity, creation_time)| WindowsDirectoryIdentityProof {
                    identity: identity.into(),
                    creation_time,
                })
                .collect(),
        }
    }
}

impl Continuity {
    pub fn validate(&self, expected: WindowsIdentityScheme) -> bool {
        if WindowsIdentityScheme::from(self.scheme) != expected
            || self.directories.is_empty() || self.directories.len() > 512 {
            return false;
        }
        match &self.provider {
            Provider::Lanman { remote_source } if !remote_source.is_empty()
                && remote_source.len() < 32768 && !remote_source.contains(&0) => {}
            Provider::Local if expected == WindowsIdentityScheme::WindowsFileId128 => {
                let Volume::Available { filesystem_name, volume_serial, .. } = &self.volume else { return false; };
                let name = os(filesystem_name);
                if *volume_serial == 0 || !name.to_str().is_some_and(|name|
                    name.eq_ignore_ascii_case("NTFS") || name.eq_ignore_ascii_case("ReFS")) {
                    return false;
                }
            }
            _ => return false,
        }
        if let Volume::Available { filesystem_name, .. } = &self.volume {
            if filesystem_name.len() > 255 || filesystem_name.contains(&0) { return false; }
        }
        let volume = ObjectIdentity::from(self.directories[0].0).volume();
        self.directories.iter().all(|(identity, birth)| {
            let identity = ObjectIdentity::from(*identity);
            *birth > 0 && identity.scheme() == expected && identity.volume() == volume
                && match identity {
                    ObjectIdentity::WindowsFileId128 { volume, file_id } => volume != 0 && file_id != [0; 16],
                    ObjectIdentity::WindowsFileIndex64 { volume, file_index } => volume != 0 && file_index != 0,
                }
        })
    }
}

#[cfg(test)]
mod continuity_tests {
    use super::*;

    #[test]
    fn network_continuity_wire_preserves_optional_errors_fixed_width_and_finite_proofs() {
        let evidence = WindowsRootContinuityEvidence {
            profile: WindowsContinuityProfile {
                scheme: WindowsIdentityScheme::WindowsFileIndex64,
                provider: WindowsSourceProvider::WindowsLanmanRedirector { remote_source: r"\\fixture\share".into() },
                volume: WindowsApiEvidence::Unavailable { windows_error: 50 },
                remote_protocol: WindowsApiEvidence::Unavailable { windows_error: 998 },
            },
            directories: vec![WindowsDirectoryIdentityProof {
                identity: ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 }, creation_time: 11,
            }],
        };
        let wire: Continuity = evidence.clone().into();
        assert!(wire.validate(WindowsIdentityScheme::WindowsFileIndex64));
        assert!(!wire.validate(WindowsIdentityScheme::WindowsFileId128));
        let decoded: Continuity = serde_json::from_slice(&serde_json::to_vec(&wire).unwrap()).unwrap();
        assert_eq!(WindowsRootContinuityEvidence::from(decoded), evidence);
        let mut available = evidence.clone();
        available.profile.volume = WindowsApiEvidence::Available(WindowsVolumeEvidence {
            filesystem_name: "synthetic-network-filesystem".into(), volume_serial: 19,
            flags: 23, maximum_component_length: 255,
        });
        let available_wire: Continuity = available.clone().into();
        assert!(available_wire.validate(WindowsIdentityScheme::WindowsFileIndex64));
        let decoded: Continuity = serde_json::from_slice(&serde_json::to_vec(&available_wire).unwrap()).unwrap();
        assert_eq!(WindowsRootContinuityEvidence::from(decoded), available);
        let mut invalid = wire.clone();
        invalid.directories[0].1 = 0;
        assert!(!invalid.validate(WindowsIdentityScheme::WindowsFileIndex64));
        invalid = wire.clone();
        invalid.directories.resize(513, invalid.directories[0]);
        assert!(!invalid.validate(WindowsIdentityScheme::WindowsFileIndex64));
        invalid = wire.clone();
        invalid.directories.push((Identity::Id128 { volume: 7, file_id: [1; 16] }, 11));
        assert!(!invalid.validate(WindowsIdentityScheme::WindowsFileIndex64));
        invalid = wire.clone();
        invalid.provider = Provider::Local;
        assert!(!invalid.validate(WindowsIdentityScheme::WindowsFileIndex64));
        invalid = wire;
        invalid.provider = Provider::Unverified;
        assert!(!invalid.validate(WindowsIdentityScheme::WindowsFileIndex64));
        assert_eq!(NativeError::from(Error::from(NativeError::SourceUnavailable)), NativeError::SourceUnavailable);
        assert_eq!(NativeError::from(Error::from(NativeError::SourceUnsupported)), NativeError::SourceUnsupported);
    }
}
