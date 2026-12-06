use std::time::Duration;

use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use yichen_contracts::BeichenFrontendEmbedInfo;

const BEICHEN_EMBED_PREFIX: &str = "http://127.0.0.1:";
const BEICHEN_EMBED_PATH: &str = "/settings#access_token=";
const BEICHEN_TERMINAL_PATH: &str = "/api/terminal?limit=100";
const MAX_RESPONSE_BYTES: u64 = 512 * 1024;
const MAX_LINES: usize = 100;
const MAX_LINE_CHARS: usize = 2_048;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct BeichenTerminalSnapshotRequest {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BeichenTerminalSnapshot {
    pub lines: Vec<String>,
}

#[derive(Deserialize)]
struct BeichenTerminalWireSnapshot {
    #[serde(default)]
    terminal_lines: Vec<BeichenTerminalWireLine>,
}

#[derive(Deserialize)]
struct BeichenTerminalWireLine {
    line: String,
}

struct BeichenTerminalEndpoint {
    url: String,
    access_token: String,
}

pub async fn read_beichen_terminal(
    embed_info: &BeichenFrontendEmbedInfo,
) -> Result<BeichenTerminalSnapshot, &'static str> {
    let endpoint = terminal_endpoint(embed_info)?;
    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|_| "beichen.terminal_unavailable")?;
    let response = client
        .get(endpoint.url)
        .header("X-Yichen-Embed-Token", endpoint.access_token)
        .send()
        .await
        .map_err(|_| "beichen.terminal_unavailable")?;
    if !response.status().is_success() {
        return Err("beichen.terminal_unavailable");
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES)
    {
        return Err("beichen.terminal_response_invalid");
    }
    let body = response
        .bytes()
        .await
        .map_err(|_| "beichen.terminal_unavailable")?;
    if body.len() as u64 > MAX_RESPONSE_BYTES {
        return Err("beichen.terminal_response_invalid");
    }
    let snapshot: BeichenTerminalWireSnapshot =
        serde_json::from_slice(&body).map_err(|_| "beichen.terminal_response_invalid")?;
    Ok(BeichenTerminalSnapshot {
        lines: normalized_lines(snapshot.terminal_lines),
    })
}

fn terminal_endpoint(
    embed_info: &BeichenFrontendEmbedInfo,
) -> Result<BeichenTerminalEndpoint, &'static str> {
    embed_info
        .validate()
        .map_err(|_| "beichen.terminal_endpoint_invalid")?;
    let remainder = embed_info
        .url
        .strip_prefix(BEICHEN_EMBED_PREFIX)
        .ok_or("beichen.terminal_endpoint_invalid")?;
    let (port, access_token) = remainder
        .split_once(BEICHEN_EMBED_PATH)
        .ok_or("beichen.terminal_endpoint_invalid")?;
    Ok(BeichenTerminalEndpoint {
        url: format!("{BEICHEN_EMBED_PREFIX}{port}{BEICHEN_TERMINAL_PATH}"),
        access_token: access_token.to_owned(),
    })
}

fn normalized_lines(lines: Vec<BeichenTerminalWireLine>) -> Vec<String> {
    lines
        .into_iter()
        .flat_map(|entry| {
            entry
                .line
                .lines()
                .map(str::trim_end)
                .filter(|line| !line.is_empty())
                .map(|line| line.chars().take(MAX_LINE_CHARS).collect::<String>())
                .collect::<Vec<_>>()
        })
        .take(MAX_LINES)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_endpoint_uses_only_the_validated_loopback_origin() {
        let info = BeichenFrontendEmbedInfo {
            url: format!(
                "http://127.0.0.1:8765/settings#access_token={}",
                "a".repeat(64)
            ),
            ..Default::default()
        };

        let endpoint = terminal_endpoint(&info).expect("valid terminal endpoint");

        assert_eq!(endpoint.url, "http://127.0.0.1:8765/api/terminal?limit=100");
        assert_eq!(endpoint.access_token, "a".repeat(64));
    }

    #[test]
    fn terminal_endpoint_rejects_non_loopback_and_invalid_tokens() {
        for url in [
            format!(
                "http://example.test:8765/settings#access_token={}",
                "a".repeat(64)
            ),
            "http://127.0.0.1:8765/settings#access_token=short".to_owned(),
        ] {
            assert!(
                terminal_endpoint(&BeichenFrontendEmbedInfo {
                    url,
                    ..Default::default()
                })
                .is_err()
            );
        }
    }

    #[test]
    fn terminal_lines_are_bounded_and_split_before_projection() {
        let lines = normalized_lines(vec![
            BeichenTerminalWireLine {
                line: "first\nsecond\n".to_owned(),
            },
            BeichenTerminalWireLine {
                line: "x".repeat(MAX_LINE_CHARS + 10),
            },
        ]);

        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "first");
        assert_eq!(lines[1], "second");
        assert_eq!(lines[2].chars().count(), MAX_LINE_CHARS);
    }
}
