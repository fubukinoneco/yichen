use std::{net::SocketAddr, time::Duration};

use reqwest::{Client, Response, header::CONTENT_LENGTH, redirect::Policy};

/// Callers authorize the URL and every resolved address before using this
/// fresh, credential-free client. It never uses the browser's profile.
pub(crate) fn pinned_client(
    host: &str,
    addresses: &[SocketAddr],
    connect_timeout: Duration,
    timeout: Duration,
    user_agent: &'static str,
) -> Result<Client, reqwest::Error> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .user_agent(user_agent)
        .resolve_to_addrs(host, addresses)
        .build()
}

pub(crate) enum BodyReadError {
    TooLarge,
    NetworkFailed,
}

pub(crate) async fn response_bytes_limited(
    mut response: Response,
    maximum_bytes: usize,
) -> Result<Vec<u8>, BodyReadError> {
    if response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > maximum_bytes as u64)
    {
        return Err(BodyReadError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| BodyReadError::NetworkFailed)?
    {
        if bytes.len().saturating_add(chunk.len()) > maximum_bytes {
            return Err(BodyReadError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
