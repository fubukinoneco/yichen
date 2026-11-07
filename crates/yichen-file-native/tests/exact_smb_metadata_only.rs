#![cfg(windows)]

use std::ffi::OsStr;
use std::fmt::Write as _;
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT};
use yichen_file_native::{
    NativeError, WindowsApiEvidence, WindowsFileIdentity, WindowsHandleIdentityEvidence,
    WindowsRouteKind,
};

#[cfg(feature = "read-diagnostics")]
use yichen_file_native::{
    ConnectedRoot, LogicalDrive, NativeConnectedRootIdentityEvidence, NativeReadObservation,
    observe_native_reads, resolve_logical_drive,
};

const APPROVED_ROOT: &str = "Z:/database/codex\u{6d4b}\u{8bd5}\u{7528}";
const APPROVED_ACK: &str = "EXACT_Z_METADATA_ONLY_V1";

fn explicitly_authorized(root: Option<&OsStr>, acknowledgement: Option<&OsStr>) -> bool {
    root == Some(OsStr::new(APPROVED_ROOT)) && acknowledgement == Some(OsStr::new(APPROVED_ACK))
}

enum ProbeOutcome {
    MappingError(NativeError),
    NotNetwork,
    ExactOpenError(NativeError),
    Snapshot {
        route: WindowsRouteKind,
        result: Result<WindowsHandleIdentityEvidence, NativeError>,
    },
}

#[cfg(feature = "read-diagnostics")]
fn capture_metadata() -> ProbeOutcome {
    let drive = LogicalDrive::new(b'Z').expect("fixed uppercase drive letter");
    let mapped = match resolve_logical_drive(drive) {
        Ok(mapped) => mapped,
        Err(error) => return ProbeOutcome::MappingError(error),
    };
    if !mapped.network {
        return ProbeOutcome::NotNetwork;
    }
    let source = ConnectedRoot {
        path: std::path::PathBuf::from(APPROVED_ROOT),
        source: mapped.source,
        label: String::new(),
        network: true,
    };
    let held = match NativeConnectedRootIdentityEvidence::open_exact_connected(&source) {
        Ok(held) => held,
        Err(error) => return ProbeOutcome::ExactOpenError(error),
    };
    let route = held.route_kind();
    let result = held.snapshot();
    // No retry, parent handle, child operation or retention beyond this snapshot.
    drop(held);
    ProbeOutcome::Snapshot { route, result }
}

fn render_identity(
    output: &mut String,
    label: &str,
    expected_width: u16,
    evidence: Option<&WindowsApiEvidence<WindowsFileIdentity>>,
) {
    match evidence {
        Some(WindowsApiEvidence::Available(identity)) => {
            let (width, entity_nonzero) = match identity {
                WindowsFileIdentity::WindowsFileId128 { file_id, .. } => {
                    (128, *file_id != [0; 16])
                }
                WindowsFileIdentity::WindowsFileIndex64 { file_index, .. } => {
                    (64, *file_index != 0)
                }
            };
            writeln!(
                output,
                "{label} status=available windows_error=none width={width} expected_width={expected_width} entity_nonzero={entity_nonzero} volume_serial={} volume_serial_nonzero={}",
                identity.volume(),
                identity.volume() != 0
            )
            .expect("String formatting");
        }
        Some(WindowsApiEvidence::Unavailable { windows_error }) => {
            writeln!(output, "{label} status=unavailable windows_error={windows_error} width=unknown entity_nonzero=unknown volume_serial=unknown")
                .expect("String formatting");
        }
        None => {
            writeln!(output, "{label} status=unknown windows_error=unknown width=unknown entity_nonzero=unknown volume_serial=unknown")
                .expect("String formatting");
        }
    }
}

fn safe_filesystem_label(name: &OsStr) -> &'static str {
    if name == OsStr::new("NTFS") {
        "NTFS"
    } else if name == OsStr::new("ReFS") {
        "ReFS"
    } else {
        "other_observed_redacted"
    }
}

fn render_outcome(outcome: &ProbeOutcome) -> String {
    let (stage, native_error, mapping, route, evidence) = match outcome {
        ProbeOutcome::MappingError(error) => {
            ("resolve_logical_drive", Some(error), "unknown", None, None)
        }
        ProbeOutcome::NotNetwork => ("resolve_logical_drive", None, "not_network", None, None),
        ProbeOutcome::ExactOpenError(error) => (
            "open_exact_connected",
            Some(error),
            "network_source_captured_not_revalidated",
            None,
            None,
        ),
        ProbeOutcome::Snapshot { route, result } => (
            "snapshot",
            result.as_ref().err(),
            if result.is_ok() {
                "unchanged_at_exact_open_and_snapshot_checks"
            } else {
                "exact_open_checks_completed_snapshot_continuity_unknown"
            },
            Some(*route),
            result.as_ref().ok(),
        ),
    };
    let mut output = String::from("YICHEN_EXACT_SMB_METADATA_ONLY_V1\n");
    writeln!(
        output,
        "stage={stage} native_error={}",
        native_error.map_or_else(|| "none".to_owned(), ToString::to_string)
    )
    .expect("String formatting");
    writeln!(output, "native_substage=unknown native_windows_error=unknown root_cause=unknown")
        .expect("String formatting");
    writeln!(
        output,
        "mapping={mapping} provider_route_at_exact_open={} provider_qualification=not_attempted",
        match route {
            Some(WindowsRouteKind::ObservedLanmanRedirector) => "observed_lanman_redirector",
            Some(WindowsRouteKind::OtherObservedDeviceRoute) => "other_observed_device_route",
            None => "unknown",
        }
    )
    .expect("String formatting");
    render_identity(
        &mut output,
        "file_id_128",
        128,
        evidence.map(|e| &e.file_id_128),
    );
    render_identity(
        &mut output,
        "file_index_64",
        64,
        evidence.map(|e| &e.file_index_64),
    );
    match evidence {
        Some(evidence) => {
            let metadata = evidence.metadata;
            writeln!(
                output,
                "metadata status=available directory={} creation_time={} birth_positive={} attributes=0x{:08x} readonly={} reparse={} number_of_links={}",
                metadata.directory,
                metadata.creation_time,
                metadata.creation_time > 0,
                metadata.attributes,
                metadata.attributes & FILE_ATTRIBUTE_READONLY != 0,
                metadata.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0,
                metadata.number_of_links
            )
            .expect("String formatting");
            match &evidence.volume {
                WindowsApiEvidence::Available(volume) => {
                    writeln!(
                        output,
                        "volume status=available windows_error=none filesystem_name={} volume_serial={} flags=0x{:08x} maximum_component_length={}",
                        safe_filesystem_label(&volume.filesystem_name),
                        volume.volume_serial,
                        volume.flags,
                        volume.maximum_component_length
                    )
                    .expect("String formatting");
                }
                WindowsApiEvidence::Unavailable { windows_error } => {
                    writeln!(output, "volume status=unavailable windows_error={windows_error}")
                        .expect("String formatting");
                }
            }
            match evidence.remote_protocol {
                WindowsApiEvidence::Available(protocol) => {
                    writeln!(
                        output,
                        "remote_protocol status=available windows_error=none protocol=0x{:08x} major={} minor={} revision={} flags=0x{:08x}",
                        protocol.protocol,
                        protocol.major_version,
                        protocol.minor_version,
                        protocol.revision,
                        protocol.flags
                    )
                    .expect("String formatting");
                }
                WindowsApiEvidence::Unavailable { windows_error } => {
                    writeln!(output, "remote_protocol status=unavailable windows_error={windows_error}")
                        .expect("String formatting");
                }
            }
        }
        None => {
            writeln!(output, "metadata status=unknown creation_time=unknown attributes=unknown")
                .expect("String formatting");
            writeln!(output, "volume status=unknown windows_error=unknown")
                .expect("String formatting");
            writeln!(output, "remote_protocol status=unknown windows_error=unknown")
                .expect("String formatting");
        }
    }
    writeln!(output, "product_root_enrollment=not_attempted held_directory_after_capture=none")
        .expect("String formatting");
    output
}

#[cfg(feature = "read-diagnostics")]
fn assert_metadata_only(observation: &NativeReadObservation) {
    assert_eq!(observation.logical_drive_index_requests, 0);
    assert!(
        observation.native_open_requests <= 1,
        "no parent or second filesystem handle"
    );
    assert_eq!(observation.enumeration_api_requests, 0);
    assert_eq!(observation.enumeration_buffer_capacity_bytes, 0);
    assert_eq!(observation.observed_directory_records, 0);
    assert!(observation.enumerated_directories.is_empty());
    assert_eq!(observation.data_read_requests, 0);
}

#[test]
#[ignore = "requires explicit fixed-Z metadata-only path and acknowledgement; never a default network test"]
fn exact_authorized_z_root_metadata_only() {
    let root = std::env::var_os("YICHEN_SMB_METADATA_ONLY_ROOT");
    let acknowledgement = std::env::var_os("YICHEN_SMB_METADATA_ONLY_ACK");
    assert!(
        explicitly_authorized(root.as_deref(), acknowledgement.as_deref()),
        "metadata-only probe requires the exact approved fixed path and acknowledgement; no native call attempted"
    );
    #[cfg(feature = "read-diagnostics")]
    {
        let (outcome, observation) = observe_native_reads(capture_metadata);
        print!("{}", render_outcome(&outcome));
        println!(
            "native_observation logical_drive_index={} drive_type={} network_connection={} drive_mapping={} network_provider={} native_open={} metadata_api={} enumeration_api={} data_read={}",
            observation.logical_drive_index_requests,
            observation.drive_type_requests,
            observation.network_connection_requests,
            observation.drive_mapping_requests,
            observation.network_provider_requests,
            observation.native_open_requests,
            observation.metadata_api_requests,
            observation.enumeration_api_requests,
            observation.data_read_requests
        );
        assert_metadata_only(&observation);
        assert!(
            matches!(
                outcome,
                ProbeOutcome::Snapshot {
                    result: Ok(_),
                    ..
                }
            ),
            "native metadata snapshot unavailable; the reported public boundary is evidence, not a root-cause determination"
        );
    }
    #[cfg(not(feature = "read-diagnostics"))]
    panic!("read-diagnostics feature is required; no native call attempted");
}

#[test]
fn authorization_requires_exact_path_and_acknowledgement_without_io() {
    let root = Some(OsStr::new(APPROVED_ROOT));
    let acknowledgement = Some(OsStr::new(APPROVED_ACK));
    assert!(explicitly_authorized(root, acknowledgement));
    for other in [
        None,
        Some(OsStr::new("Z:/")),
        Some(OsStr::new("Z:/database")),
        Some(OsStr::new("I:/yichen")),
        Some(OsStr::new(
            "Z:/database/../database/codex\u{6d4b}\u{8bd5}\u{7528}",
        )),
    ] {
        assert!(!explicitly_authorized(other, acknowledgement));
    }
    for other in [None, Some(OsStr::new("")), Some(OsStr::new("true"))] {
        assert!(!explicitly_authorized(root, other));
    }
}

#[test]
fn failed_public_boundaries_preserve_unknown_substage_and_api_evidence() {
    for (outcome, stage) in [
        (
            ProbeOutcome::MappingError(NativeError::Unavailable),
            "resolve_logical_drive",
        ),
        (
            ProbeOutcome::ExactOpenError(NativeError::AccessDenied),
            "open_exact_connected",
        ),
        (
            ProbeOutcome::Snapshot {
                route: WindowsRouteKind::ObservedLanmanRedirector,
                result: Err(NativeError::VersionConflict),
            },
            "snapshot",
        ),
    ] {
        let output = render_outcome(&outcome);
        assert!(output.contains(&format!("stage={stage} native_error=native_file.")));
        assert!(output.contains(
            "native_substage=unknown native_windows_error=unknown root_cause=unknown"
        ));
        assert!(output.contains("file_id_128 status=unknown windows_error=unknown"));
        assert!(output.contains("file_index_64 status=unknown windows_error=unknown"));
        assert!(output.contains("volume status=unknown windows_error=unknown"));
    }
    let output = render_outcome(&ProbeOutcome::NotNetwork);
    assert!(output.contains("mapping=not_network provider_route_at_exact_open=unknown"));
}

#[test]
fn evidence_output_keeps_api_errors_and_birth_facts_without_qualification_or_paths() {
    use std::ffi::OsString;
    use yichen_file_native::{WindowsObjectMetadata, WindowsVolumeEvidence};

    let outcome = ProbeOutcome::Snapshot {
        route: WindowsRouteKind::ObservedLanmanRedirector,
        result: Ok(WindowsHandleIdentityEvidence {
            metadata: WindowsObjectMetadata {
                directory: true,
                length: 0,
                creation_time: 0,
                last_write_time: 0,
                change_time: 0,
                attributes: FILE_ATTRIBUTE_READONLY,
                number_of_links: 1,
            },
            file_id_128: WindowsApiEvidence::Unavailable { windows_error: 87 },
            file_index_64: WindowsApiEvidence::Available(WindowsFileIdentity::WindowsFileIndex64 {
                volume: 0,
                file_index: 17,
            }),
            volume: WindowsApiEvidence::Available(WindowsVolumeEvidence {
                filesystem_name: OsString::from("never-output-an-unrelated-source"),
                volume_serial: 0,
                flags: 0,
                maximum_component_length: 255,
            }),
            remote_protocol: WindowsApiEvidence::Unavailable { windows_error: 50 },
        }),
    };
    let output = render_outcome(&outcome);
    assert!(output.contains("file_id_128 status=unavailable windows_error=87"));
    assert!(output.contains("file_index_64 status=available windows_error=none width=64 expected_width=64 entity_nonzero=true volume_serial=0 volume_serial_nonzero=false"));
    assert!(output.contains("creation_time=0 birth_positive=false"));
    assert!(output.contains("readonly=true reparse=false"));
    assert!(output.contains("filesystem_name=other_observed_redacted"));
    assert!(!output.contains("never-output-an-unrelated-source"));
    assert!(output.contains("remote_protocol status=unavailable windows_error=50"));
    assert!(output.contains("provider_qualification=not_attempted"));
    assert!(output.contains("product_root_enrollment=not_attempted"));
}
