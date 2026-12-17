use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

use yichen_contracts::InterconnectListenScope;

pub fn listen_address(scope: InterconnectListenScope, port: u16) -> SocketAddr {
    let host = match scope {
        InterconnectListenScope::AllInterfaces => Ipv4Addr::UNSPECIFIED,
        InterconnectListenScope::LoopbackOnly => Ipv4Addr::LOCALHOST,
    };
    SocketAddr::from((host, port))
}

pub fn loopback_https_candidate(port: u16) -> String {
    format!("https://127.0.0.1:{port}")
}

pub fn scoped_https_candidates(
    scope: InterconnectListenScope,
    port: u16,
    supplied: &[String],
) -> Vec<String> {
    if scope.is_all_interfaces() {
        if supplied.is_empty() {
            local_https_candidates(port)
        } else {
            merge_https_candidates(port, supplied)
        }
    } else {
        vec![loopback_https_candidate(port)]
    }
}

pub fn https_candidates_match_scope(
    addresses: &[String],
    port: u16,
    scope: InterconnectListenScope,
) -> bool {
    if scope.is_all_interfaces() {
        https_candidates_use_port(addresses, port)
    } else {
        addresses == [loopback_https_candidate(port)]
    }
}

pub fn local_https_candidates(port: u16) -> Vec<String> {
    local_candidates_from_addresses(
        port,
        routed_local_ipv4(),
        yichen_platform_windows::local_interface_ipv4_addresses(),
    )
}

fn local_candidates_from_addresses(
    port: u16,
    routed: Option<Ipv4Addr>,
    interfaces: impl IntoIterator<Item = Ipv4Addr>,
) -> Vec<String> {
    // Keep the selected route (including VPNs), but do not let it hide LAN adapters.
    let usable = |address: &Ipv4Addr| {
        !address.is_unspecified()
            && !address.is_loopback()
            && !address.is_multicast()
            && !address.is_broadcast()
    };
    let mut selected = BTreeSet::new();
    if let Some(address) = routed.filter(usable) {
        selected.insert(address);
    }
    for address in interfaces
        .into_iter()
        .filter(usable)
        .collect::<BTreeSet<_>>()
    {
        if selected.len() == 7 {
            break;
        }
        selected.insert(address);
    }
    let mut addresses = selected
        .into_iter()
        .map(|address| format!("https://{address}:{port}"))
        .collect::<BTreeSet<_>>();
    addresses.insert(loopback_https_candidate(port));
    addresses.into_iter().collect()
}

pub fn merge_https_candidates(port: u16, supplied: &[String]) -> Vec<String> {
    let mut addresses = BTreeSet::new();
    for address in supplied {
        if addresses.len() == 8 {
            break;
        }
        addresses.insert(address.clone());
    }
    for address in local_https_candidates(port) {
        if addresses.len() == 8 {
            break;
        }
        addresses.insert(address);
    }
    addresses.into_iter().collect()
}

pub fn https_candidates_use_port(addresses: &[String], expected_port: u16) -> bool {
    !addresses.is_empty()
        && addresses
            .iter()
            .all(|address| https_candidate_port(address) == Some(expected_port))
}

pub fn rebind_https_candidates(addresses: &[String], port: u16) -> Option<Vec<String>> {
    if port == 0 || addresses.is_empty() {
        return None;
    }
    let mut rebound = BTreeSet::new();
    for address in addresses {
        let authority = address.strip_prefix("https://")?;
        if authority.is_empty()
            || authority.contains(['/', '?', '#', '@'])
            || authority.bytes().any(|byte| byte.is_ascii_whitespace())
        {
            return None;
        }
        let host = if let Some(rest) = authority.strip_prefix('[') {
            let (host, _) = rest.split_once("]:")?;
            if host.is_empty() {
                return None;
            }
            format!("[{host}]")
        } else {
            let (host, _) = authority.rsplit_once(':')?;
            if host.is_empty() || host.contains(':') {
                return None;
            }
            host.to_owned()
        };
        rebound.insert(format!("https://{host}:{port}"));
    }
    Some(rebound.into_iter().take(8).collect())
}

fn https_candidate_port(address: &str) -> Option<u16> {
    let authority = address.strip_prefix("https://")?;
    if authority.is_empty()
        || !authority.is_ascii()
        || authority.contains(['/', '?', '#', '@'])
        || authority.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return None;
    }
    let port = if let Some(rest) = authority.strip_prefix('[') {
        let (host, port) = rest.split_once("]:")?;
        if host.is_empty() {
            return None;
        }
        port
    } else {
        let (host, port) = authority.rsplit_once(':')?;
        if host.is_empty() || host.contains(':') {
            return None;
        }
        port
    };
    port.parse::<u16>().ok().filter(|port| *port != 0)
}

fn routed_local_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).ok()?;
    // UDP connect only asks Windows for the selected route; no packet is sent here.
    socket.connect(SocketAddr::from(([192, 0, 2, 1], 9))).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) if !address.is_unspecified() && !address.is_loopback() => Some(address),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        SERVER_LICENSE_SCHEMA_VERSION, SERVER_REGISTRATION_PATH, ServerLicenseClaims,
        TRUSTED_DEVICE_INVITATION_SCHEMA_VERSION, TrustedDeviceInvitationClaims,
    };

    #[test]
    fn loopback_scope_binds_only_ipv4_loopback_and_never_uses_supplied_lan_candidates() {
        use std::net::TcpListener;

        let scope = InterconnectListenScope::LoopbackOnly;
        let personal = TcpListener::bind(listen_address(scope, 0)).unwrap();
        let server = TcpListener::bind(listen_address(scope, 0)).unwrap();
        for listener in [personal, server] {
            let bound = listener.local_addr().unwrap();
            let port = bound.port();
            assert_eq!(bound.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
            let external = vec![format!("https://192.168.1.8:{port}")];
            assert_eq!(scoped_https_candidates(scope, port, &external), [format!("https://{bound}")]);
            assert!(!https_candidates_match_scope(&external, port, scope));
        }
        assert_eq!(listen_address(InterconnectListenScope::AllInterfaces, 28450), SocketAddr::from((Ipv4Addr::UNSPECIFIED, 28450)));
    }

    #[test]
    fn lan_adapters_are_advertised_even_when_default_route_uses_another_interface() {
        let candidates = local_candidates_from_addresses(
            28_450,
            Some(Ipv4Addr::new(198, 18, 0, 1)),
            [Ipv4Addr::new(192, 168, 5, 20), Ipv4Addr::new(10, 0, 0, 8)],
        );
        assert_eq!(
            candidates,
            vec![
                "https://10.0.0.8:28450",
                "https://127.0.0.1:28450",
                "https://192.168.5.20:28450",
                "https://198.18.0.1:28450",
            ]
        );
        trusted_device_claims(candidates)
            .validate()
            .expect("candidate contract");
    }

    #[test]
    fn interface_candidates_are_bounded_deduplicated_and_exclude_non_unicast_addresses() {
        let route = Ipv4Addr::new(198, 18, 0, 1);
        let candidates = local_candidates_from_addresses(
            28_450,
            Some(route),
            [
                Ipv4Addr::UNSPECIFIED,
                Ipv4Addr::LOCALHOST,
                Ipv4Addr::BROADCAST,
                Ipv4Addr::new(224, 0, 0, 1),
                route,
                route,
            ]
            .into_iter()
            .chain((1..=12).map(|last| Ipv4Addr::new(192, 168, 5, last))),
        );
        assert_eq!(candidates.len(), 8);
        assert!(candidates.contains(&"https://127.0.0.1:28450".to_owned()));
        assert!(candidates.contains(&"https://198.18.0.1:28450".to_owned()));
        assert!(candidates.windows(2).all(|pair| pair[0] < pair[1]));
        trusted_device_claims(candidates)
            .validate()
            .expect("bounded candidate contract");
        assert_eq!(
            local_candidates_from_addresses(28_450, None, []),
            vec!["https://127.0.0.1:28450"]
        );
    }

    #[test]
    fn candidates_are_canonical_and_pass_signed_connection_contracts() {
        let addresses = merge_https_candidates(
            28_451,
            &[
                "https://127.0.0.1:28451".into(),
                "https://192.168.1.8:28451".into(),
                "https://192.168.1.8:28451".into(),
            ],
        );
        assert!(addresses.contains(&"https://127.0.0.1:28451".to_owned()));
        assert!(addresses.contains(&"https://192.168.1.8:28451".to_owned()));
        assert!(addresses.windows(2).all(|pair| pair[0] < pair[1]));

        server_claims(addresses.clone())
            .validate()
            .expect("canonical candidates must pass the server license contract");
        trusted_device_claims(addresses)
            .validate()
            .expect("canonical candidates must pass the trusted-device invitation contract");
    }

    #[test]
    fn supplied_candidates_keep_the_eight_slots_before_local_fallbacks() {
        let supplied = (1..=8)
            .map(|octet| format!("https://192.168.10.{octet}:28451"))
            .collect::<Vec<_>>();
        let addresses = merge_https_candidates(28_451, &supplied);

        assert_eq!(addresses.len(), 8);
        assert!(supplied.iter().all(|address| addresses.contains(address)));
        assert!(!addresses.contains(&"https://127.0.0.1:28451".to_owned()));
        assert!(addresses.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn duplicate_supplied_candidates_do_not_consume_fallback_capacity() {
        let addresses = merge_https_candidates(
            28_451,
            &[
                "https://192.168.10.2:28451".to_owned(),
                "https://192.168.10.2:28451".to_owned(),
            ],
        );

        assert!(addresses.contains(&"https://192.168.10.2:28451".to_owned()));
        assert!(addresses.contains(&"https://127.0.0.1:28451".to_owned()));
        assert_eq!(
            addresses.iter().collect::<BTreeSet<_>>().len(),
            addresses.len()
        );
        assert!(addresses.len() <= 8);
    }

    #[test]
    fn candidate_port_check_supports_hostnames_ipv4_and_bracketed_ipv6() {
        assert!(https_candidates_use_port(
            &[
                "https://127.0.0.1:28451".into(),
                "https://device.local:28451".into(),
                "https://[::1]:28451".into(),
            ],
            28_451,
        ));
        assert!(!https_candidates_use_port(
            &["https://device.local:28452".into()],
            28_451,
        ));
        assert!(!https_candidates_use_port(
            &["https://device.local".into()],
            28_451,
        ));
    }

    #[test]
    fn candidate_rebind_preserves_hosts_and_replaces_only_the_port() {
        let rebound = rebind_https_candidates(
            &[
                "https://127.0.0.1:28451".into(),
                "https://device.local:28451".into(),
                "https://[::1]:28451".into(),
            ],
            30_001,
        )
        .expect("rebound candidates");
        assert_eq!(
            rebound,
            vec![
                "https://127.0.0.1:30001",
                "https://[::1]:30001",
                "https://device.local:30001",
            ]
        );
        assert!(https_candidates_use_port(&rebound, 30_001));
    }

    fn server_claims(candidate_addresses: Vec<String>) -> ServerLicenseClaims {
        ServerLicenseClaims {
            schema_version: SERVER_LICENSE_SCHEMA_VERSION,
            server_id: "1".repeat(32),
            workspace_id: "2".repeat(32),
            display_name: "Local server".to_owned(),
            server_public_key: "3".repeat(64),
            tls_server_name: format!("{}.yichen.local", "1".repeat(32)),
            tls_certificate_der_base64: "YWJj".to_owned(),
            tls_certificate_sha256: "4".repeat(64),
            candidate_addresses,
            registration_path: SERVER_REGISTRATION_PATH.to_owned(),
            created_at_unix_ms: 1,
            expires_at_unix_ms: None,
        }
    }

    fn trusted_device_claims(candidate_addresses: Vec<String>) -> TrustedDeviceInvitationClaims {
        TrustedDeviceInvitationClaims {
            schema_version: TRUSTED_DEVICE_INVITATION_SCHEMA_VERSION,
            host_person_id: "1".repeat(64),
            host_device_id: "2".repeat(32),
            workspace_id: "workspace01".to_owned(),
            display_name: "Local device".to_owned(),
            candidate_addresses,
            tls_certificate_der_base64: "YWJj".to_owned(),
            tls_certificate_sha256: "3".repeat(64),
            host_device_license_base64: "YWJj".to_owned(),
            issued_at_unix_ms: 1,
            expires_at_unix_ms: 2,
        }
    }
}
