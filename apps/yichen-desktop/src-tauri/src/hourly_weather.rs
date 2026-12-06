use std::sync::OnceLock;
use std::time::Duration;

use reqwest::{Client, StatusCode, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    Retryability, TraceContext,
};

use crate::ipc;

pub const HOURLY_WEATHER_CURRENT_COMMAND: &str = "weather.hourly_current";
const OPEN_METEO_CURRENT_ENDPOINT: &str = "https://api.open-meteo.com/v1/forecast";
const WEATHER_REQUEST_TIMEOUT: Duration = Duration::from_secs(7);
const WEATHER_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const WEATHER_RESPONSE_MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HourlyWeatherCurrentRequest {
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HourlyWeatherCurrent {
    pub temperature_c: f64,
    pub weather_code: i64,
}

#[derive(Debug, Deserialize)]
struct OpenMeteoResponse {
    current: Option<OpenMeteoCurrent>,
}

#[derive(Debug, Deserialize)]
struct OpenMeteoCurrent {
    temperature_2m: Option<f64>,
    weather_code: Option<i64>,
}

pub struct DesktopHourlyWeatherState {
    client: OnceLock<Option<Client>>,
}

impl DesktopHourlyWeatherState {
    pub fn new() -> Self {
        Self {
            client: OnceLock::new(),
        }
    }

    pub async fn handle_current(
        &self,
        request: CommandEnvelope<HourlyWeatherCurrentRequest>,
    ) -> Result<CommandResponseEnvelope<HourlyWeatherCurrent>, &'static str> {
        let trace = validate_request(&request)?;
        if !valid_coordinates(request.payload.latitude, request.payload.longitude) {
            return failed(
                trace,
                request.command_id,
                "weather.coordinates_invalid",
                ErrorCategory::Validation,
                Retryability::Never,
            );
        }
        let Some(client) = self.client() else {
            return failed(
                trace,
                request.command_id,
                "weather.client_unavailable",
                ErrorCategory::TemporarilyUnavailable,
                Retryability::Manual,
            );
        };
        let endpoint = weather_endpoint(request.payload.latitude, request.payload.longitude)?;
        let response = match client.get(endpoint).send().await {
            Ok(response) => response,
            Err(error) => {
                let code = if error.is_timeout() {
                    "weather.upstream_timeout"
                } else {
                    "weather.upstream_unavailable"
                };
                return failed(
                    trace,
                    request.command_id,
                    code,
                    ErrorCategory::TemporarilyUnavailable,
                    Retryability::Manual,
                );
            }
        };
        if response.status() != StatusCode::OK {
            return failed(
                trace,
                request.command_id,
                "weather.upstream_unavailable",
                ErrorCategory::TemporarilyUnavailable,
                Retryability::Manual,
            );
        }
        let payload = match read_bounded_response(response).await {
            Ok(payload) => payload,
            Err(WeatherResponseError::Transport { timed_out }) => {
                let code = if timed_out {
                    "weather.upstream_timeout"
                } else {
                    "weather.upstream_unavailable"
                };
                return failed(
                    trace,
                    request.command_id,
                    code,
                    ErrorCategory::TemporarilyUnavailable,
                    Retryability::Manual,
                );
            }
            Err(WeatherResponseError::TooLarge) => {
                return failed(
                    trace,
                    request.command_id,
                    "weather.upstream_response_invalid",
                    ErrorCategory::TemporarilyUnavailable,
                    Retryability::Manual,
                );
            }
        };
        let current = match parse_weather_response(&payload) {
            Ok(current) => current,
            Err(()) => {
                return failed(
                    trace,
                    request.command_id,
                    "weather.upstream_response_invalid",
                    ErrorCategory::TemporarilyUnavailable,
                    Retryability::Manual,
                );
            }
        };
        CommandResponseEnvelope::succeeded(trace, request.command_id, current)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    fn client(&self) -> Option<&Client> {
        self.client
            .get_or_init(|| {
                Client::builder()
                    .https_only(true)
                    .redirect(Policy::none())
                    .connect_timeout(WEATHER_CONNECT_TIMEOUT)
                    .timeout(WEATHER_REQUEST_TIMEOUT)
                    .user_agent("YiChen-Desktop/0.1 hourly-weather")
                    .build()
                    .ok()
            })
            .as_ref()
    }
}

impl Default for DesktopHourlyWeatherState {
    fn default() -> Self {
        Self::new()
    }
}

enum WeatherResponseError {
    Transport { timed_out: bool },
    TooLarge,
}

async fn read_bounded_response(
    mut response: reqwest::Response,
) -> Result<Vec<u8>, WeatherResponseError> {
    let mut payload = Vec::new();
    while let Some(chunk) =
        response
            .chunk()
            .await
            .map_err(|error| WeatherResponseError::Transport {
                timed_out: error.is_timeout(),
            })?
    {
        let remaining = WEATHER_RESPONSE_MAX_BYTES.saturating_sub(payload.len());
        if chunk.len() > remaining {
            return Err(WeatherResponseError::TooLarge);
        }
        payload.extend_from_slice(&chunk);
    }
    Ok(payload)
}

fn validate_request(
    request: &CommandEnvelope<HourlyWeatherCurrentRequest>,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != HOURLY_WEATHER_CURRENT_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn weather_endpoint(latitude: f64, longitude: f64) -> Result<Url, &'static str> {
    let mut endpoint = Url::parse(OPEN_METEO_CURRENT_ENDPOINT)
        .map_err(|_| "weather.endpoint_configuration_invalid")?;
    endpoint.query_pairs_mut().extend_pairs([
        ("latitude", format!("{latitude:.4}")),
        ("longitude", format!("{longitude:.4}")),
        ("current", "temperature_2m,weather_code".to_owned()),
        ("timezone", "auto".to_owned()),
    ]);
    Ok(endpoint)
}

fn valid_coordinates(latitude: f64, longitude: f64) -> bool {
    latitude.is_finite()
        && (-90.0..=90.0).contains(&latitude)
        && longitude.is_finite()
        && (-180.0..=180.0).contains(&longitude)
}

fn parse_weather_response(payload: &[u8]) -> Result<HourlyWeatherCurrent, ()> {
    let payload = serde_json::from_slice::<OpenMeteoResponse>(payload).map_err(|_| ())?;
    let current = payload.current.ok_or(())?;
    let temperature_c = current
        .temperature_2m
        .filter(|value| value.is_finite())
        .ok_or(())?;
    let weather_code = current.weather_code.ok_or(())?;
    Ok(HourlyWeatherCurrent {
        temperature_c,
        weather_code,
    })
}

fn failed<T>(
    trace: TraceContext,
    command_id: String,
    code: &'static str,
    category: ErrorCategory,
    retryability: Retryability,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    CommandResponseEnvelope::failed(trace, command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
mod tests {
    use super::{
        DesktopHourlyWeatherState, WEATHER_REQUEST_TIMEOUT, WEATHER_RESPONSE_MAX_BYTES,
        parse_weather_response, valid_coordinates, weather_endpoint,
    };

    #[test]
    fn weather_client_is_not_initialized_on_the_desktop_startup_path() {
        let state = DesktopHourlyWeatherState::new();
        assert!(state.client.get().is_none());
        assert!(state.client().is_some());
        assert!(state.client.get().is_some());
    }

    #[test]
    fn endpoint_is_fixed_https_and_encodes_only_validated_coordinates() {
        let endpoint = weather_endpoint(22.3193, 114.1694).expect("weather endpoint");
        assert_eq!(endpoint.scheme(), "https");
        assert_eq!(endpoint.host_str(), Some("api.open-meteo.com"));
        assert_eq!(endpoint.path(), "/v1/forecast");
        let query = endpoint
            .query_pairs()
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(
            query.get("latitude").map(|value| value.as_ref()),
            Some("22.3193")
        );
        assert_eq!(
            query.get("longitude").map(|value| value.as_ref()),
            Some("114.1694")
        );
        assert_eq!(
            query.get("current").map(|value| value.as_ref()),
            Some("temperature_2m,weather_code")
        );
        assert_eq!(
            query.get("timezone").map(|value| value.as_ref()),
            Some("auto")
        );
    }

    #[test]
    fn coordinates_must_be_finite_and_within_world_bounds() {
        assert!(valid_coordinates(-90.0, -180.0));
        assert!(valid_coordinates(90.0, 180.0));
        for (latitude, longitude) in [
            (f64::NAN, 0.0),
            (f64::INFINITY, 0.0),
            (0.0, f64::NEG_INFINITY),
            (-90.000_1, 0.0),
            (90.000_1, 0.0),
            (0.0, -180.000_1),
            (0.0, 180.000_1),
        ] {
            assert!(!valid_coordinates(latitude, longitude));
        }
    }

    #[test]
    fn response_requires_finite_temperature_and_integer_weather_code() {
        assert_eq!(
            parse_weather_response(br#"{"current":{"temperature_2m":24.75,"weather_code":2}}"#)
                .expect("valid response"),
            super::HourlyWeatherCurrent {
                temperature_c: 24.75,
                weather_code: 2,
            }
        );
        for invalid in [
            br#"{}"#.as_slice(),
            br#"{"current":{}}"#.as_slice(),
            br#"{"current":{"temperature_2m":"24","weather_code":2}}"#.as_slice(),
            br#"{"current":{"temperature_2m":24,"weather_code":2.5}}"#.as_slice(),
            br#"{"current":{"temperature_2m":1e999,"weather_code":2}}"#.as_slice(),
        ] {
            assert!(parse_weather_response(invalid).is_err());
        }
    }

    #[test]
    fn transport_limits_are_explicit_and_small() {
        assert_eq!(WEATHER_REQUEST_TIMEOUT.as_millis(), 7_000);
        assert_eq!(WEATHER_RESPONSE_MAX_BYTES, 64 * 1024);
    }

    #[test]
    fn webview_csp_does_not_retain_the_old_weather_network_permission() {
        let config = serde_json::from_str::<serde_json::Value>(include_str!("../tauri.conf.json"))
            .expect("valid Tauri configuration");
        let csp = config["app"]["security"]["csp"]
            .as_str()
            .expect("string CSP");
        assert!(!csp.contains("api.open-meteo.com"));
    }
}
