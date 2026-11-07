use std::net::IpAddr;

use tauri::Url;

use crate::browser_financial_policy::{require_nonfinancial_destination, require_nonfinancial_url};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserNetworkError {
    InvalidDestination,
    PrivateDestination,
    ResolutionUnavailable,
    RedirectDenied,
    FinancialPolicyDenied,
}

/// A short-lived authorization for one management-approved origin.
///
/// BrowserService rejects any currently resolved private address before
/// navigation. That preflight is not connection pinning: DNS can change after
/// the lookup. The WebView request fence separately accepts only this exact
/// scheme, host and port, so redirects and subresources cannot silently cross
/// into another origin. DNS rebinding for the same approved hostname remains a
/// documented residual until a socket-owning network boundary exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BrowserNavigationGrant {
    scheme: String,
    host: String,
    port: u16,
}

impl BrowserNavigationGrant {
    pub(crate) fn for_resolved_destination(
        destination: &str,
        resolved_addresses: &[IpAddr],
    ) -> Result<Self, BrowserNetworkError> {
        let url = parse_remote_url(destination)?;
        if resolved_addresses.is_empty() {
            return Err(BrowserNetworkError::ResolutionUnavailable);
        }
        if resolved_addresses
            .iter()
            .any(|address| !is_public_ip(*address))
        {
            return Err(BrowserNetworkError::PrivateDestination);
        }
        if let Some(literal) = parse_ip_literal(
            url.host_str()
                .ok_or(BrowserNetworkError::InvalidDestination)?,
        ) && !resolved_addresses.contains(&literal)
        {
            return Err(BrowserNetworkError::ResolutionUnavailable);
        }
        Ok(Self {
            scheme: url.scheme().to_owned(),
            host: url
                .host_str()
                .ok_or(BrowserNetworkError::InvalidDestination)?
                .to_ascii_lowercase(),
            port: url
                .port_or_known_default()
                .ok_or(BrowserNetworkError::InvalidDestination)?,
        })
    }

    pub(crate) fn permits(&self, destination: &Url) -> bool {
        destination.scheme() == self.scheme
            && destination
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case(&self.host))
            && destination.port_or_known_default() == Some(self.port)
            && destination.username().is_empty()
            && destination.password().is_none()
            && require_nonfinancial_destination(destination).is_ok()
    }

    pub(crate) fn validate_navigation(&self, destination: &Url) -> Result<(), BrowserNetworkError> {
        require_nonfinancial_destination(destination)
            .map_err(|_| BrowserNetworkError::FinancialPolicyDenied)?;
        if self.permits(destination) {
            Ok(())
        } else {
            Err(BrowserNetworkError::RedirectDenied)
        }
    }

    #[cfg(feature = "browser-service-real-e2e")]
    pub(super) fn for_registered_loopback(destination: &str, port: u16) -> Option<Self> {
        let url = destination.parse::<Url>().ok()?;
        (port != 0
            && url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && url.port() == Some(port)
            && url.username().is_empty()
            && url.password().is_none())
        .then(|| Self {
            scheme: "http".to_owned(),
            host: "127.0.0.1".to_owned(),
            port,
        })
    }
}

pub(crate) fn destination_resolution_target(
    destination: &str,
) -> Result<(String, u16), BrowserNetworkError> {
    let url = parse_remote_url(destination)?;
    let host = url
        .host_str()
        .ok_or(BrowserNetworkError::InvalidDestination)?
        .to_ascii_lowercase();
    Ok((
        parse_ip_literal(&host).map_or(host, |address| address.to_string()),
        url.port_or_known_default()
            .ok_or(BrowserNetworkError::InvalidDestination)?,
    ))
}

fn parse_remote_url(destination: &str) -> Result<Url, BrowserNetworkError> {
    if destination.is_empty()
        || destination.len() > 8_192
        || !destination.is_ascii()
        || destination
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(BrowserNetworkError::InvalidDestination);
    }
    let url = destination
        .parse::<Url>()
        .map_err(|_| BrowserNetworkError::InvalidDestination)?;
    require_nonfinancial_url(destination)
        .map_err(|_| BrowserNetworkError::FinancialPolicyDenied)?;
    let host = url
        .host_str()
        .ok_or(BrowserNetworkError::InvalidDestination)?
        .to_ascii_lowercase();
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port_or_known_default().is_none()
        || is_local_hostname(&host)
        || parse_ip_literal(&host).is_some_and(|address| !is_public_ip(address))
    {
        return Err(BrowserNetworkError::PrivateDestination);
    }
    Ok(url)
}

fn is_local_hostname(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || (!host.contains('.') && parse_ip_literal(host).is_none())
}

fn parse_ip_literal(host: &str) -> Option<IpAddr> {
    host.strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host)
        .parse()
        .ok()
}

fn is_public_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let octets = address.octets();
            !address.is_private()
                && !address.is_loopback()
                && !address.is_link_local()
                && !address.is_broadcast()
                && !address.is_documentation()
                && !address.is_unspecified()
                && !address.is_multicast()
                && octets[0] != 0
                && !(octets[0] == 100 && (64..=127).contains(&octets[1]))
                && !(octets[0] == 198 && matches!(octets[1], 18 | 19))
                && !(octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
                && octets[0] < 240
        }
        IpAddr::V6(address) => {
            if let Some(ipv4) = address.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(ipv4));
            }
            let segments = address.segments();
            (segments[0] & 0xe000) == 0x2000
                && !(segments[0] == 0x2001 && matches!(segments[1], 0x0000 | 0x0002 | 0x0db8))
                && segments[0] != 0x2002
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn financial_destinations_fail_before_dns_and_same_origin_redirects() {
        for destination in [
            "https://open.alipay.com/",
            "https://example.com/checkout",
            "https://93.184.216.34/catalog",
        ] {
            assert_eq!(
                destination_resolution_target(destination),
                Err(BrowserNetworkError::FinancialPolicyDenied)
            );
        }
        let grant = BrowserNavigationGrant::for_resolved_destination(
            "https://example.com/products",
            &["93.184.216.34".parse().unwrap()],
        )
        .unwrap();
        let denied: Url = "https://example.com/#/wallet".parse().unwrap();
        assert!(!grant.permits(&denied));
        assert_eq!(
            grant.validate_navigation(&denied),
            Err(BrowserNetworkError::FinancialPolicyDenied)
        );
    }

    #[test]
    fn public_destination_grant_is_exact_origin_only() {
        let grant = BrowserNavigationGrant::for_resolved_destination(
            "https://example.com/path",
            &["93.184.216.34".parse().expect("public address")],
        )
        .expect("grant");
        assert!(grant.permits(&"https://example.com/next".parse().expect("URL")));
        assert!(!grant.permits(&"http://example.com/next".parse().expect("URL")));
        assert!(!grant.permits(&"https://other.example/".parse().expect("URL")));
        assert!(!grant.permits(&"https://example.com:444/".parse().expect("URL")));
    }

    #[test]
    fn private_literals_names_and_mixed_dns_fail_closed() {
        for destination in [
            "http://127.0.0.1/",
            "https://[::1]/",
            "https://localhost/",
            "https://service.internal/",
            "https://printer/",
        ] {
            assert_eq!(
                destination_resolution_target(destination),
                Err(BrowserNetworkError::PrivateDestination)
            );
        }
        assert_eq!(
            BrowserNavigationGrant::for_resolved_destination(
                "https://example.com/",
                &[
                    "93.184.216.34".parse().expect("public address"),
                    "127.0.0.1".parse().expect("private address"),
                ],
            ),
            Err(BrowserNetworkError::PrivateDestination)
        );
    }

    #[test]
    fn ipv4_mapped_private_ipv6_is_rejected() {
        assert!(!is_public_ip(
            "::ffff:127.0.0.1".parse().expect("mapped address")
        ));
    }
}
