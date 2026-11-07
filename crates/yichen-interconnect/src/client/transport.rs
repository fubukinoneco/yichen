use crate::RemoteTransportErrorKind;

pub fn transport_error_code(kind: RemoteTransportErrorKind) -> &'static str {
    match kind {
        RemoteTransportErrorKind::NoCandidateAddresses => "remote.no_candidate_addresses",
        RemoteTransportErrorKind::InvalidCandidateAddress | RemoteTransportErrorKind::TooManyResolvedAddresses => "remote.candidate_address_invalid",
        RemoteTransportErrorKind::AddressResolutionFailed => "remote.name_resolution_failed",
        RemoteTransportErrorKind::ConnectTimedOut => "remote.connection_timed_out",
        RemoteTransportErrorKind::ConnectFailed => "remote.port_closed_or_unreachable",
        RemoteTransportErrorKind::TlsConfigurationFailed => "remote.tls_configuration_failed",
        RemoteTransportErrorKind::TlsHandshakeFailed => "remote.tls_handshake_failed",
        RemoteTransportErrorKind::TlsHandshakeTimedOut => "remote.tls_handshake_timed_out",
        RemoteTransportErrorKind::AlpnMismatch => "remote.protocol_mismatch",
        _ => "remote.connection_failed",
    }
}
