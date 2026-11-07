#![cfg(windows)]

use std::ffi::OsString;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BAD_NETPATH, ERROR_BAD_NET_NAME, ERROR_CONNECTION_UNAVAIL,
    ERROR_HOST_UNREACHABLE, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER,
    ERROR_NETWORK_UNREACHABLE, ERROR_NETNAME_DELETED, ERROR_NOT_CONNECTED, ERROR_NOT_SUPPORTED,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use yichen_file_native::{
    NativeError, WindowsApiEvidence, WindowsFileIdentity, WindowsHandleIdentityEvidence,
    WindowsIdentityScheme, WindowsObjectMetadata, WindowsRemoteProtocolEvidence,
    WindowsSourceProvider, WindowsVolumeEvidence,
};

// Pure contract packet for the leaf now used by the shared Windows module.
#[path = "../src/windows/network_profile.rs"]
mod network_profile;
use network_profile::{qualify_network_handle, qualify_network_identity};

fn provider() -> WindowsSourceProvider {
    WindowsSourceProvider::WindowsLanmanRedirector {
        remote_source: OsString::from(r"\\synthetic\share"),
    }
}

fn evidence() -> WindowsHandleIdentityEvidence {
    WindowsHandleIdentityEvidence {
        metadata: WindowsObjectMetadata {
            directory: false,
            length: 7,
            creation_time: 11,
            last_write_time: 13,
            change_time: 17,
            attributes: 0,
            number_of_links: 1,
        },
        file_id_128: WindowsApiEvidence::Available(WindowsFileIdentity::WindowsFileId128 {
            volume: 19,
            file_id: [23; 16],
        }),
        file_index_64: WindowsApiEvidence::Available(WindowsFileIdentity::WindowsFileIndex64 {
            volume: 19,
            file_index: 29,
        }),
        volume: WindowsApiEvidence::Unavailable { windows_error: 50 },
        remote_protocol: WindowsApiEvidence::Unavailable { windows_error: 998 },
    }
}

#[test]
fn enrollment_prefers_available_128_without_volume_or_protocol() {
    let input = evidence();
    let qualified = qualify_network_handle(&input, &provider(), None).unwrap();
    assert_eq!(
        qualified.identity,
        match input.file_id_128 {
            WindowsApiEvidence::Available(identity) => identity,
            _ => unreachable!(),
        }
    );
    assert_eq!(qualified.metadata, input.metadata);
    assert_eq!(qualified.volume, input.volume);
    assert_eq!(qualified.remote_protocol, input.remote_protocol);
}

#[test]
fn enrollment_64_requires_explicit_128_unsupported() {
    for windows_error in [1, 50, 87] {
        let mut input = evidence();
        input.file_id_128 = WindowsApiEvidence::Unavailable { windows_error };
        let qualified = qualify_network_handle(&input, &provider(), None).unwrap();
        assert_eq!(
            qualified.identity.scheme(),
            WindowsIdentityScheme::WindowsFileIndex64
        );
    }
    for windows_error in [0, 121, 998] {
        let mut input = evidence();
        input.file_id_128 = WindowsApiEvidence::Unavailable { windows_error };
        assert_eq!(
            qualify_network_handle(&input, &provider(), None),
            Err(NativeError::Unavailable)
        );
    }
    for (windows_error, expected) in [(5, NativeError::AccessDenied),
        (53, NativeError::SourceUnavailable), (64, NativeError::SourceUnavailable),
        (1231, NativeError::SourceUnavailable)] {
        let mut input = evidence();
        input.file_id_128 = WindowsApiEvidence::Unavailable { windows_error };
        assert_eq!(qualify_network_handle(&input, &provider(), None), Err(expected));
    }
}

#[test]
fn reopen_keeps_fixed_width_without_fallback_or_upgrade() {
    let mut input = evidence();
    input.file_id_128 = WindowsApiEvidence::Unavailable { windows_error: 87 };
    assert_eq!(
        qualify_network_handle(
            &input,
            &provider(),
            Some(WindowsIdentityScheme::WindowsFileId128)
        ),
        Err(NativeError::SourceUnsupported)
    );
    input = evidence();
    let qualified = qualify_network_handle(
        &input,
        &provider(),
        Some(WindowsIdentityScheme::WindowsFileIndex64),
    )
    .unwrap();
    assert_eq!(
        qualified.identity.scheme(),
        WindowsIdentityScheme::WindowsFileIndex64
    );
    input.file_index_64 = WindowsApiEvidence::Unavailable { windows_error: 53 };
    assert_eq!(
        qualify_network_handle(
            &input,
            &provider(),
            Some(WindowsIdentityScheme::WindowsFileIndex64)
        ),
        Err(NativeError::SourceUnavailable)
    );
}

#[test]
fn available_invalid_128_is_not_a_downgrade_trigger() {
    for identity in [
        WindowsFileIdentity::WindowsFileId128 {
            volume: 0,
            file_id: [23; 16],
        },
        WindowsFileIdentity::WindowsFileId128 {
            volume: 19,
            file_id: [0; 16],
        },
        WindowsFileIdentity::WindowsFileIndex64 {
            volume: 19,
            file_index: 29,
        },
    ] {
        let mut input = evidence();
        input.file_id_128 = WindowsApiEvidence::Available(identity);
        assert_eq!(
            qualify_network_handle(&input, &provider(), None),
            Err(NativeError::Unavailable)
        );
    }
}

#[test]
fn selected_64_must_be_available_nonzero_and_correct_width() {
    for selected in [
        WindowsApiEvidence::Unavailable { windows_error: 50 },
        WindowsApiEvidence::Available(WindowsFileIdentity::WindowsFileIndex64 {
            volume: 0,
            file_index: 29,
        }),
        WindowsApiEvidence::Available(WindowsFileIdentity::WindowsFileIndex64 {
            volume: 19,
            file_index: 0,
        }),
        WindowsApiEvidence::Available(WindowsFileIdentity::WindowsFileId128 {
            volume: 19,
            file_id: [23; 16],
        }),
    ] {
        let mut input = evidence();
        input.file_id_128 = WindowsApiEvidence::Unavailable { windows_error: 87 };
        input.file_index_64 = selected;
        assert_eq!(
            qualify_network_handle(&input, &provider(), None),
            Err(if matches!(selected, WindowsApiEvidence::Unavailable { .. }) {
                NativeError::SourceUnsupported
            } else { NativeError::Unavailable })
        );
    }
}

#[test]
fn network_leaf_does_not_qualify_local_unverified_or_empty_sources() {
    for source in [
        WindowsSourceProvider::LocalKernelVolume,
        WindowsSourceProvider::Unverified,
        WindowsSourceProvider::WindowsLanmanRedirector {
            remote_source: OsString::new(),
        },
    ] {
        assert_eq!(
            qualify_network_handle(&evidence(), &source, None),
            Err(NativeError::UnsupportedIdentityProfile)
        );
    }
}

#[test]
fn invalid_birth_reparse_and_file_multilink_are_refusals() {
    for creation_time in [0, -1] {
        let mut input = evidence();
        input.metadata.creation_time = creation_time;
        assert_eq!(
            qualify_network_handle(&input, &provider(), None),
            Err(NativeError::Unavailable)
        );
    }
    let mut input = evidence();
    input.metadata.attributes |= FILE_ATTRIBUTE_REPARSE_POINT;
    assert_eq!(
        qualify_network_handle(&input, &provider(), None),
        Err(NativeError::UnsafeObject)
    );
    for number_of_links in [0, 2] {
        input = evidence();
        input.metadata.number_of_links = number_of_links;
        assert_eq!(
            qualify_network_handle(&input, &provider(), None),
            Err(NativeError::UnsafeObject)
        );
    }
    input.metadata.directory = true;
    assert!(qualify_network_handle(&input, &provider(), None).is_ok());
}

#[test]
fn optional_diagnostics_are_preserved_without_changing_selected_identity() {
    let mut input = evidence();
    input.file_id_128 = WindowsApiEvidence::Unavailable { windows_error: 87 };
    let before = qualify_network_handle(&input, &provider(), None).unwrap();
    input.volume = WindowsApiEvidence::Available(WindowsVolumeEvidence {
        filesystem_name: OsString::from("synthetic-network-filesystem"),
        volume_serial: 19,
        flags: 0,
        maximum_component_length: 255,
    });
    input.remote_protocol = WindowsApiEvidence::Available(WindowsRemoteProtocolEvidence {
        protocol: 0x0002_0000,
        major_version: 3,
        minor_version: 1,
        revision: 1,
        flags: 0,
    });
    let after = qualify_network_handle(&input, &provider(), None).unwrap();
    assert_eq!(before.identity, after.identity);
    assert_eq!(before.metadata, after.metadata);
    assert_eq!(after.volume, input.volume);
    assert_eq!(after.remote_protocol, input.remote_protocol);
}

#[test]
fn hot_required_facts_keep_provider_birth_width_and_safety_without_optional_queries() {
    let input = evidence();
    let WindowsApiEvidence::Available(identity) = input.file_index_64 else { unreachable!() };
    let fixed = WindowsIdentityScheme::WindowsFileIndex64;
    assert_eq!(qualify_network_identity(identity, input.metadata, &provider(), fixed), Ok(()));
    assert_eq!(qualify_network_identity(identity, input.metadata, &WindowsSourceProvider::LocalKernelVolume, fixed),
        Err(NativeError::UnsupportedIdentityProfile));
    assert_eq!(qualify_network_identity(identity, input.metadata, &provider(), WindowsIdentityScheme::WindowsFileId128),
        Err(NativeError::Unavailable));
    let mut metadata = input.metadata;
    metadata.creation_time = 0;
    assert_eq!(qualify_network_identity(identity, metadata, &provider(), fixed), Err(NativeError::Unavailable));
    metadata = input.metadata;
    metadata.attributes = FILE_ATTRIBUTE_REPARSE_POINT;
    assert_eq!(qualify_network_identity(identity, metadata, &provider(), fixed), Err(NativeError::UnsafeObject));
}
