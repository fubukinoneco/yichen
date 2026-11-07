use std::net::IpAddr;

use http::Uri;
use url::{Host, Url};

use crate::ContractValidationError;

pub const WORKSPACE_TARGET_LOCATOR_MAX_BYTES: usize = 512;

/// A location only. Its host is never a TLS name or a source of peer authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceTargetLocator {
    canonical_url: String,
    host: String,
    port: u16,
}

impl WorkspaceTargetLocator {
    #[must_use]
    pub fn canonical_url(&self) -> &str {
        &self.canonical_url
    }

    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }
}

fn invalid() -> ContractValidationError {
    ContractValidationError::new("target_locator", "must be an HTTPS host with an explicit port")
}

fn forbidden() -> ContractValidationError {
    ContractValidationError::new("target_locator", "must not address a forbidden network destination")
}

/// This check must also run on every actual DNS result before selecting a socket.
pub fn validate_workspace_target_ip(address: IpAddr) -> Result<(), ContractValidationError> {
    let address = match address {
        IpAddr::V6(address) => address
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(address)),
        address => address,
    };
    let disallowed = match address {
        IpAddr::V4(address) => {
            let first = address.octets()[0];
            address.is_unspecified()
                || address.is_loopback()
                || address.is_multicast()
                || address.is_broadcast()
                || first == 0
                || first >= 224
        }
        IpAddr::V6(address) => {
            address.is_unspecified() || address.is_loopback() || address.is_multicast()
        }
    };
    if disallowed { Err(forbidden()) } else { Ok(()) }
}

/// Parses without doing DNS. Successful parsing is not permission to dial.
pub fn parse_workspace_target_locator(raw: &str) -> Result<WorkspaceTargetLocator, ContractValidationError> {
    if raw.is_empty()
        || raw.len() > WORKSPACE_TARGET_LOCATOR_MAX_BYTES
        || !raw.is_ascii()
        || raw.bytes().any(|byte| byte <= b' ' || matches!(byte, b'\\' | b'%' | b'@' | b'#' | b'?'))
    {
        return Err(invalid());
    }
    // Uri retains an explicitly supplied :443; Url intentionally removes it.
    let uri: Uri = raw.parse().map_err(|_| invalid())?;
    let authority = uri.authority().ok_or_else(invalid)?;
    let port = authority.port_u16().filter(|port| *port != 0).ok_or_else(invalid)?;
    if uri.scheme_str() != Some("https")
        || uri.path_and_query().is_some_and(|path| !matches!(path.as_str(), "" | "/"))
    {
        return Err(invalid());
    }
    let parsed = Url::parse(raw).map_err(|_| invalid())?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
    {
        return Err(invalid());
    }
    let original_host = authority.host();
    let host = match parsed.host().ok_or_else(invalid)? {
        Host::Ipv4(address) => {
            // Reject URL's legacy hexadecimal, octal and short IPv4 normalization.
            if original_host != address.to_string() {
                return Err(invalid());
            }
            validate_workspace_target_ip(IpAddr::V4(address))?;
            address.to_string()
        }
        Host::Ipv6(address) => {
            if !original_host.starts_with('[') || !original_host.ends_with(']') {
                return Err(invalid());
            }
            validate_workspace_target_ip(IpAddr::V6(address))?;
            address.to_string()
        }
        Host::Domain(domain) => {
            let domain = domain.to_ascii_lowercase();
            if domain == "localhost" || domain.ends_with(".localhost") {
                return Err(forbidden());
            }
            if domain.len() > 253
                || original_host.to_ascii_lowercase() != domain
                || domain.split('.').any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || !label.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                        || !label.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
                        || !label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                })
            {
                return Err(invalid());
            }
            domain
        }
    };
    let display_host = if host.contains(':') { format!("[{host}]") } else { host.clone() };
    Ok(WorkspaceTargetLocator {
        canonical_url: format!("https://{display_host}:{port}"),
        host,
        port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_locator_accepts_explicit_default_port_dns_lan_and_bracketed_ipv6() {
        for (raw, expected, host, port) in [
            ("https://DDNS.Example:443/", "https://ddns.example:443", "ddns.example", 443),
            ("https://192.168.1.8:28450", "https://192.168.1.8:28450", "192.168.1.8", 28450),
            ("https://[fd00::a]:28450", "https://[fd00::a]:28450", "fd00::a", 28450),
        ] {
            let parsed = parse_workspace_target_locator(raw).unwrap();
            assert_eq!(parsed.canonical_url(), expected);
            assert_eq!(parsed.host(), host);
            assert_eq!(parsed.port(), port);
        }
    }

    #[test]
    fn target_locator_rejects_ambiguous_urls_and_forbidden_ip_forms() {
        for raw in [
            "https://example.com", "http://example.com:443", "https://example.com:0",
            "https://user@example.com:443", "https://example.com:443/path",
            "https://example.com:443?", "https://example.com:443#",
            "https://example.com:443//", "https://example.com.:443",
            "https://a_b.example:443", "https://-a.example:443", "https://a..example:443",
            "https://127.0.0.1:443", "https://0.0.0.0:443", "https://0.1.2.3:443",
            "https://localhost:443", "https://a.localhost:443", "https://224.0.0.1:443",
            "https://255.255.255.255:443", "https://240.0.0.1:443",
            "https://[::]:443", "https://[::1]:443", "https://[ff02::1]:443",
            "https://[::ffff:127.0.0.1]:443", "https://[fe80::1%25eth0]:443",
            "https://127.1:443", "https://0xc0000201:443", "https://0300.0.2.1:443",
            "https://3221225985:443", "https://[fd00::a]", "https://fd00::a:443",
            " https://example.com:443", "https://example.com:443 ",
        ] {
            assert!(parse_workspace_target_locator(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn target_dns_results_receive_the_same_ip_check_as_literal_addresses() {
        for address in ["127.0.0.1", "0.0.0.0", "224.0.0.1", "::1", "::", "ff02::1", "::ffff:127.0.0.1"] {
            assert!(validate_workspace_target_ip(address.parse().unwrap()).is_err(), "{address}");
        }
        for address in ["192.168.1.8", "10.0.0.2", "fd00::a", "2001:db8::1", "::ffff:192.168.1.8"] {
            assert!(validate_workspace_target_ip(address.parse().unwrap()).is_ok(), "{address}");
        }
    }
}
