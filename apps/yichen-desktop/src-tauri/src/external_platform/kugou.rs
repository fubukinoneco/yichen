//! KuGou Music adapter (channel `kugou` of the network music module).
//!
//! Protocol reference: `MakcRe/KuGouMusicApi` (Node.js, MIT).
//! - QR login: login-user.kugou.com `/v2/qrcode` + `/v2/get_userinfo_qrcode`
//! - Password login: gateway.kugou.com `/v9/login_by_pwd` (AES-CBC + raw RSA)
//! - Search: gateway.kugou.com `/v3/search/song`
//! - Playlists: `/v7/get_all_list` + `/v4/get_list_all_file`
//! - Play URL: trackercdn.kugou.com `/v5/url` (+ tracker.kugou.com `/v6/priv_url` for VIP)
//! - Lyrics: lyrics.kugou.com `/search` (with `/v1/search` fallback) + `/download`

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use yichen_contracts::{
    ExternalIndexV2Entry, ExternalIndexV2ImportCandidate, ExternalIndexV2ImportSourcesResult,
    ExternalIndexV2LaunchPreparation, ExternalIndexV2LoginPollResult,
    ExternalIndexV2LoginStartResult, ExternalIndexV2LoginStatusResult,
    ExternalIndexV2UsagePipeline,
};
use yichen_resource::external_collection::PostgresExternalCollectionStore;

use super::common::*;
use super::{
    ExternalPlatformError, ExternalPlatformResult, ExternalPlatformServices, LoginSession,
    LoginSessionKind, NETMUSIC_KUGOU_CHANNEL, NETMUSIC_MODULE_ID, candidate, now_unix_ms,
    qr_matrix_for_content, skipped, source_summary,
};

pub const CREDENTIAL_REFERENCE: &str = "external.kugou.v1";

struct KugouPollGuard<'a> {
    services: &'a ExternalPlatformServices,
    session_id: &'a str,
}

impl Drop for KugouPollGuard<'_> {
    fn drop(&mut self) {
        self.services.finish_login_poll(self.session_id);
    }
}

const APPID: i64 = 1005;
const CLIENTVER: i64 = 20489;
const SRCAPPID: i64 = 2919;
const USER_AGENT: &str = "Android15-1070-11083-46-0-DiscoveryDRADProtocol-wifi";

pub(super) fn kugou_stream_request_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".to_owned(), USER_AGENT.to_owned()),
        ("Referer".to_owned(), "https://www.kugou.com/".to_owned()),
        ("Accept".to_owned(), "*/*".to_owned()),
    ]
}
const ANDROID_SIGN_SALT: &str = "OIlwieks28dk2k092lksi2UIkp";
const WEB_SIGN_SALT: &str = "NVPh5oo715z5DIWAeQlhMDsWXXQV4hwt";
const SIGN_KEY_SALT: &str = "57ae12eb6890223e355ccfcb74edf70d";
const PRIV_KEY_SALT: &str = "185672dd44712f60bb1736df5a377e82";
const KUGOU_TRUSTED_ALBUM_AUDIO_ID_FIELD: &str = "album_audio_id_trusted";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KugouPlaybackStage {
    Primary,
    Vip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KugouPlaybackFailureCause {
    PrimaryNetwork,
    PrimaryHttp,
    PrimaryResponseInvalid,
    PrimaryApiRejected,
    PrimaryAccessDenied,
    PrimaryUrlMissing,
    PrimaryRequestFailed,
    VipNetwork,
    VipHttp,
    VipResponseInvalid,
    VipApiRejected,
    VipUrlMissing,
    VipRequestFailed,
}

impl KugouPlaybackFailureCause {
    const fn cause_code(self) -> &'static str {
        match self {
            Self::PrimaryNetwork => "external_platform.kugou_playback.primary_network",
            Self::PrimaryHttp => "external_platform.kugou_playback.primary_http",
            Self::PrimaryResponseInvalid => {
                "external_platform.kugou_playback.primary_response_invalid"
            }
            Self::PrimaryApiRejected => "external_platform.kugou_playback.primary_api_rejected",
            Self::PrimaryAccessDenied => "external_platform.kugou_playback.primary_access_denied",
            Self::PrimaryUrlMissing => "external_platform.kugou_playback.primary_url_missing",
            Self::PrimaryRequestFailed => "external_platform.kugou_playback.primary_request_failed",
            Self::VipNetwork => "external_platform.kugou_playback.vip_network",
            Self::VipHttp => "external_platform.kugou_playback.vip_http",
            Self::VipResponseInvalid => "external_platform.kugou_playback.vip_response_invalid",
            Self::VipApiRejected => "external_platform.kugou_playback.vip_api_rejected",
            Self::VipUrlMissing => "external_platform.kugou_playback.vip_url_missing",
            Self::VipRequestFailed => "external_platform.kugou_playback.vip_request_failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum KugouPrimaryStreamResolution {
    Ready(String),
    NeedsVip(KugouPlaybackFailureCause),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KugouTrustedResourceIds {
    album_id: i64,
    album_audio_id: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KugouV5RequestAuth {
    add_sign_key: bool,
    skip_signature: bool,
}

const fn kugou_v5_request_auth() -> KugouV5RequestAuth {
    KugouV5RequestAuth {
        add_sign_key: true,
        skip_signature: false,
    }
}

fn kugou_trusted_resource_ids(source_fields: &Value) -> KugouTrustedResourceIds {
    if source_fields
        .get(KUGOU_TRUSTED_ALBUM_AUDIO_ID_FIELD)
        .and_then(Value::as_bool)
        != Some(true)
    {
        return KugouTrustedResourceIds::default();
    }
    KugouTrustedResourceIds {
        album_id: json_i64(source_fields, &["album_id"]).unwrap_or(0).max(0),
        album_audio_id: json_i64(source_fields, &["album_audio_id"])
            .unwrap_or(0)
            .max(0),
    }
}

fn kugou_allows_vip_fallback(
    cause: KugouPlaybackFailureCause,
    vip_token: &str,
    vip_type: &str,
) -> bool {
    // QR login supplies neither VIP field and password login parses them
    // independently, so require both before sending the privilege-only wire.
    let has_vip_identity =
        !vip_token.trim().is_empty() && vip_type.trim().parse::<i64>().is_ok_and(|value| value > 0);
    has_vip_identity
        && matches!(
            cause,
            KugouPlaybackFailureCause::PrimaryAccessDenied
                | KugouPlaybackFailureCause::PrimaryUrlMissing
        )
}

fn kugou_terminal_playback_error(cause: KugouPlaybackFailureCause) -> ExternalPlatformError {
    let (code, message) = if cause == KugouPlaybackFailureCause::PrimaryApiRejected {
        (
            "external_platform.kugou_playback_failed",
            "酷狗播放请求被上游拒绝",
        )
    } else {
        (
            "external_platform.auth_required",
            "该音乐需要酷狗账号权限，或原址已失联",
        )
    };
    ExternalPlatformError::new(code, message).with_cause_code(cause.cause_code())
}

fn kugou_playback_request_failure(
    stage: KugouPlaybackStage,
    error: ExternalPlatformError,
) -> ExternalPlatformError {
    let cause = match (stage, error.code) {
        (KugouPlaybackStage::Primary, "external_platform.kugou_network") => {
            KugouPlaybackFailureCause::PrimaryNetwork
        }
        (KugouPlaybackStage::Primary, "external_platform.kugou_http_error") => {
            KugouPlaybackFailureCause::PrimaryHttp
        }
        (KugouPlaybackStage::Primary, "external_platform.kugou_response_invalid") => {
            KugouPlaybackFailureCause::PrimaryResponseInvalid
        }
        (KugouPlaybackStage::Primary, "external_platform.kugou_api_error") => {
            KugouPlaybackFailureCause::PrimaryApiRejected
        }
        (KugouPlaybackStage::Primary, _) => KugouPlaybackFailureCause::PrimaryRequestFailed,
        (KugouPlaybackStage::Vip, "external_platform.kugou_network") => {
            KugouPlaybackFailureCause::VipNetwork
        }
        (KugouPlaybackStage::Vip, "external_platform.kugou_http_error") => {
            KugouPlaybackFailureCause::VipHttp
        }
        (KugouPlaybackStage::Vip, "external_platform.kugou_response_invalid") => {
            KugouPlaybackFailureCause::VipResponseInvalid
        }
        (KugouPlaybackStage::Vip, "external_platform.kugou_api_error") => {
            KugouPlaybackFailureCause::VipApiRejected
        }
        (KugouPlaybackStage::Vip, _) => KugouPlaybackFailureCause::VipRequestFailed,
    };
    ExternalPlatformError::new(
        "external_platform.kugou_playback_failed",
        "酷狗播放地址请求失败",
    )
    .with_cause_code(cause.cause_code())
}
const RSA_PUBLIC_KEY: &str = "-----BEGIN PUBLIC KEY-----\n\
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDIAG7QOELSYoIJvTFJhMpe1s/g\
bjDJX51HBNnEl5HXqTW6lQ7LC8jr9fWZTwusknp+sVGzwd40MwP6U5yDE27M/X1+\
UR4tvOGOqp94TJtQ1EPnWGWXngpeIW5GxoQGao1rmYWAu6oi1z9XkChrsUdC6DJE\
5E221wf/4WLFxwAtRQIDAQAB\n-----END PUBLIC KEY-----";
const LOGIN_T1: &str = "562a6f12a6e803453647d16a08f5f0c2ff7eee692cba2ab74cc4c8ab47fc467561a7c6b586ce7dc46a63613b246737c03a1dc8f8d162d8ce1d2c71893d19f1d4b797685a4c6d3d81341cbde65e488c4829a9b4d42ef2df470eb102979fa5adcdd9b4eecfea8b909ff7599abeb49867640f10c3c70fc444effca9d15db44a9a6c907731e2bb0f22cd9b3536380169995693e5f0e2424e3378097d3813186e3fe96bbe7023808a0981b4e2b6135a76faac";
const LOGIN_T2: &str = "31c4daf4cf480169ccea1cb7d4a209295865a9d2b788510301694db229b87807469ea0d41b4d4b9173c2151da7294aeebfc9738df154bbdf11a4e117bb5dff6a3af8ce5ce333e681c1f29a44038f27567d58992eb81283e080778ac77db1400fdf49b7cf7e26be2e5af4da7830cc3be4";

#[derive(Clone, Debug)]
pub struct KugouDevice {
    pub guid: String,
    pub mid: String,
    pub dev: String,
    pub mac: String,
    pub webgl: String,
    pub dfid: String,
}

impl KugouDevice {
    pub(crate) fn new() -> Self {
        let guid = md5_hex_str(&random_uuid_v4());
        Self {
            mid: calculate_mid(&guid),
            guid,
            dev: random_alnum(10).to_uppercase(),
            mac: "02:00:00:00:00:00".to_owned(),
            webgl: random_u64_decimal(),
            dfid: random_alnum(24),
        }
    }

    fn cookie_pairs(&self) -> Vec<(String, String)> {
        vec![
            ("dfid".to_owned(), self.dfid.clone()),
            ("KUGOU_API_GUID".to_owned(), self.guid.clone()),
            ("KUGOU_API_MID".to_owned(), self.mid.clone()),
            ("KUGOU_API_DEV".to_owned(), self.dev.clone()),
            ("KUGOU_API_MAC".to_owned(), self.mac.clone()),
            ("KUGOU_API_WEBGL".to_owned(), self.webgl.clone()),
        ]
    }

    fn from_json(value: &Value) -> Option<Self> {
        let device = Self {
            guid: json_str(value, &["guid"])?,
            mid: json_str(value, &["mid"])?,
            dev: json_str(value, &["dev"])?,
            mac: json_str(value, &["mac"])?,
            webgl: json_str(value, &["webgl"])?,
            dfid: json_str(value, &["dfid"])?,
        };
        if [
            &device.guid,
            &device.mid,
            &device.dev,
            &device.mac,
            &device.webgl,
            &device.dfid,
        ]
        .iter()
        .any(|value| value.is_empty())
        {
            None
        } else {
            Some(device)
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "guid": self.guid,
            "mid": self.mid,
            "dev": self.dev,
            "mac": self.mac,
            "webgl": self.webgl,
            "dfid": self.dfid,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct KugouCredential {
    pub token: String,
    pub userid: String,
    pub vip_type: String,
    pub vip_token: String,
    pub t1: String,
    pub account_name: Option<String>,
    pub device: Option<KugouDevice>,
}

impl KugouCredential {
    pub fn from_json(value: &Value) -> Self {
        Self {
            token: json_str(value, &["token"]).unwrap_or_default(),
            userid: json_str(value, &["userid"]).unwrap_or_default(),
            vip_type: json_str(value, &["vip_type"]).unwrap_or_default(),
            vip_token: json_str(value, &["vip_token"]).unwrap_or_default(),
            t1: json_str(value, &["t1"]).unwrap_or_default(),
            account_name: json_str(value, &["account_name"]),
            device: value.get("device").and_then(KugouDevice::from_json),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "token": self.token,
            "userid": self.userid,
            "vip_type": self.vip_type,
            "vip_token": self.vip_token,
            "t1": self.t1,
            "account_name": self.account_name,
            "device": self.device.as_ref().map(KugouDevice::to_json),
        })
    }

    fn cookie_pairs(&self) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        if !self.token.is_empty() {
            pairs.push(("token".to_owned(), self.token.clone()));
        }
        if !self.userid.is_empty() {
            pairs.push(("userid".to_owned(), self.userid.clone()));
        }
        if !self.vip_token.is_empty() {
            pairs.push(("vip_token".to_owned(), self.vip_token.clone()));
        }
        if !self.vip_type.is_empty() {
            pairs.push(("vip_type".to_owned(), self.vip_type.clone()));
        }
        pairs
    }
}

#[derive(Clone, Copy)]
enum KugouEncrypt {
    Android,
    Web,
}

impl ExternalPlatformServices {
    pub(crate) fn kugou_device(&self) -> KugouDevice {
        self.kugou_device
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .unwrap_or_else(KugouDevice::new)
    }

    fn kugou_set_dfid(&self, dfid: String) {
        if let Ok(mut guard) = self.kugou_device.lock() {
            if let Some(device) = guard.as_mut() {
                device.dfid = dfid;
            }
        }
    }

    fn kugou_restore_device(&self, device: &KugouDevice) {
        if let Ok(mut guard) = self.kugou_device.lock() {
            *guard = Some(device.clone());
            self.kugou_register_attempted.store(true, Ordering::SeqCst);
        }
    }

    /// 首次调用时尝试 register_dev 换取真实 dfid；失败时继续使用随机 dfid。
    pub(crate) async fn kugou_register_device(&self) {
        let _registration_guard = self.kugou_registration_gate.lock().await;
        if self.kugou_register_attempted.load(Ordering::SeqCst) {
            return;
        }
        let device = self.kugou_device();
        match self.kugou_register_dev_request(&device).await {
            Ok(Some(dfid)) if !dfid.is_empty() => {
                self.kugou_set_dfid(dfid);
                self.kugou_register_attempted.store(true, Ordering::SeqCst);
            }
            Ok(_) => {
                eprintln!("[kugou-device] registration returned no dfid; using current device")
            }
            Err(error) => eprintln!(
                "[kugou-device] registration failed code={} message={}",
                error.code, error.message
            ),
        }
        // A transient registration failure must not poison the process for the
        // remainder of its lifetime. A later explicit operation may retry.
    }

    async fn kugou_register_dev_request(
        &self,
        device: &KugouDevice,
    ) -> ExternalPlatformResult<Option<String>> {
        let register_key = random_alnum(6).to_lowercase();
        let key_md5 = md5_hex_str(&register_key);
        let data_map = json!({
            "availableRamSize": 4983533568_i64,
            "availableRomSize": 48114719_i64,
            "availableSDSize": 48114717_i64,
            "basebandVer": "",
            "batteryLevel": 100_i64,
            "batteryStatus": 3_i64,
            "brand": "Redmi",
            "buildSerial": "unknown",
            "device": "marble",
            "imei": device.guid,
            "imsi": "",
            "manufacturer": "Xiaomi",
            "uuid": device.guid,
            "accelerometer": false,
            "accelerometerValue": "",
            "gravity": false,
            "gravityValue": "",
            "gyroscope": false,
            "gyroscopeValue": "",
            "light": false,
            "lightValue": "",
            "magnetic": false,
            "magneticValue": "",
            "orientation": false,
            "orientationValue": "",
            "pressure": false,
            "pressureValue": "",
            "step_counter": false,
            "step_counterValue": "",
            "temperature": false,
            "temperatureValue": "",
        });
        let cipher = aes_cbc_encrypt_raw(
            data_map.to_string().as_bytes(),
            &key_md5.as_bytes()[0..16],
            &key_md5.as_bytes()[16..32],
        )?;
        let cipher_base64 = base64_encode(&cipher);
        let rsa_payload = json!({ "aes": register_key, "uid": "0", "token": "" }).to_string();
        let p = rsa_pkcs1_encrypt_hex(rsa_payload.as_bytes(), RSA_PUBLIC_KEY)?;
        let params = vec![
            ("part".to_owned(), json!(1)),
            ("platid".to_owned(), json!(1)),
            ("p".to_owned(), json!(p)),
        ];
        let clienttime = now_unix_secs();
        let mut merged: Vec<(String, Value)> = vec![
            ("dfid".to_owned(), json!(device.dfid)),
            ("mid".to_owned(), json!(device.mid)),
            ("uuid".to_owned(), json!("-")),
            ("appid".to_owned(), json!(APPID)),
            ("clientver".to_owned(), json!(CLIENTVER)),
            ("clienttime".to_owned(), json!(clienttime)),
        ];
        merged.extend(params);
        let mut sorted = merged
            .iter()
            .map(|(key, value)| format!("{key}={}", json_scalar(value)))
            .collect::<Vec<_>>();
        sorted.sort();
        let signature = md5_hex_str(&format!(
            "{ANDROID_SIGN_SALT}{}{cipher_base64}{ANDROID_SIGN_SALT}",
            sorted.join("")
        ));
        merged.push(("signature".to_owned(), json!(signature)));
        let query = merged
            .iter()
            .map(|(key, value)| (key.clone(), json_scalar(value)))
            .collect::<Vec<_>>();
        let request = self
            .http
            .post("https://userservice.kugou.com/risk/v2/r_register_dev")
            .query(&query)
            .header("User-Agent", USER_AGENT)
            .header("dfid", &device.dfid)
            .header("clienttime", clienttime.to_string())
            .header("mid", &device.mid)
            .header("kg-rc", "1")
            .header("kg-thash", "5d816a0")
            .header("kg-rec", "1")
            .header("kg-rf", "B9EDA08A64250DEFFBCADDEE00F8F25F")
            .body(cipher_base64);
        let response = request.send().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.kugou_network", error.to_string())
        })?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.kugou_network", error.to_string())
        })?;
        if !status.is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.kugou_http_error",
                format!("酷狗设备注册返回 HTTP {status}"),
            ));
        }
        let plaintext = aes_cbc_decrypt(
            &bytes,
            &key_md5.as_bytes()[0..16],
            &key_md5.as_bytes()[16..32],
        )?;
        let parsed: Value = serde_json::from_slice(&plaintext).unwrap_or(Value::Null);
        Ok(json_str(&parsed, &["data", "dfid"]))
    }

    #[allow(clippy::too_many_arguments)]
    async fn kugou_request(
        &self,
        device: Option<&KugouDevice>,
        method: &str,
        base_url: &str,
        path: &str,
        params: Vec<(String, Value)>,
        data: Option<Value>,
        encrypt: KugouEncrypt,
        cookie: Vec<(String, String)>,
        extra_headers: Vec<(String, String)>,
        add_sign_key: bool,
        skip_signature: bool,
    ) -> ExternalPlatformResult<Value> {
        let device = device.cloned().unwrap_or_else(|| self.kugou_device());
        let clienttime = now_unix_secs();
        let token = cookie
            .iter()
            .find(|(key, _)| key == "token")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        let userid = cookie
            .iter()
            .find(|(key, _)| key == "userid")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();

        let mut merged: Vec<(String, Value)> = vec![
            ("dfid".to_owned(), json!(device.dfid)),
            ("mid".to_owned(), json!(device.mid)),
            ("uuid".to_owned(), json!("-")),
            ("appid".to_owned(), json!(APPID)),
            ("clientver".to_owned(), json!(CLIENTVER)),
            ("clienttime".to_owned(), json!(clienttime)),
        ];
        if !token.is_empty() {
            merged.push(("token".to_owned(), json!(token)));
        }
        if !userid.is_empty() && userid != "0" {
            merged.push(("userid".to_owned(), json!(userid)));
        }
        for (key, value) in params {
            if let Some(existing) = merged
                .iter_mut()
                .find(|(existing_key, _)| *existing_key == key)
            {
                existing.1 = value;
            } else {
                merged.push((key, value));
            }
        }

        if add_sign_key {
            let hash = merged
                .iter()
                .find(|(key, _)| key == "hash")
                .and_then(|(_, value)| value.as_str())
                .unwrap_or_default()
                .to_owned();
            let key = md5_hex_str(&format!(
                "{hash}{SIGN_KEY_SALT}{APPID}{}{userid}",
                device.mid
            ));
            merged.push(("key".to_owned(), json!(key)));
        }

        if !skip_signature && !merged.iter().any(|(key, _)| key == "signature") {
            let mut sorted = merged
                .iter()
                .map(|(key, value)| format!("{key}={}", json_scalar(value)))
                .collect::<Vec<_>>();
            sorted.sort();
            let joined = sorted.join("");
            let data_str = data.as_ref().map(Value::to_string).unwrap_or_default();
            let signature = match encrypt {
                KugouEncrypt::Android => md5_hex_str(&format!(
                    "{ANDROID_SIGN_SALT}{joined}{data_str}{ANDROID_SIGN_SALT}"
                )),
                KugouEncrypt::Web => {
                    md5_hex_str(&format!("{WEB_SIGN_SALT}{joined}{WEB_SIGN_SALT}"))
                }
            };
            merged.push(("signature".to_owned(), json!(signature)));
        }

        let query = merged
            .iter()
            .map(|(key, value)| (key.clone(), json_scalar(value)))
            .collect::<Vec<_>>();
        let request_method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| {
            ExternalPlatformError::new("external_platform.invalid_method", "HTTP 方法无效")
        })?;
        let mut request = self
            .http
            .request(request_method, format!("{base_url}{path}"))
            .query(&query)
            .header("User-Agent", USER_AGENT)
            .header("dfid", &device.dfid)
            .header("clienttime", clienttime.to_string())
            .header("mid", &device.mid)
            .header("kg-rc", "1")
            .header("kg-thash", "5d816a0")
            .header("kg-rec", "1")
            .header("kg-rf", "B9EDA08A64250DEFFBCADDEE00F8F25F");
        for (key, value) in extra_headers {
            request = request.header(&key, &value);
        }
        let cookie_str = cookie_header(&cookie);
        if !cookie_str.is_empty() {
            request = request.header("Cookie", cookie_str);
        }
        if let Some(data) = data {
            request = request
                .header("Content-Type", "application/json")
                .json(&data);
        }
        let response = request.send().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.kugou_network", error.to_string())
        })?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.kugou_network", error.to_string())
        })?;
        if !status.is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.kugou_http_error",
                format!("酷狗接口返回 HTTP {status}"),
            ));
        }
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if json_i64(&body, &["status"]) == Some(0)
            || json_i64(&body, &["error_code"]).is_some_and(|code| code != 0)
        {
            let message = json_str(&body, &["error_msg"])
                .or_else(|| json_str(&body, &["errmsg"]))
                .or_else(|| json_str(&body, &["msg"]))
                .unwrap_or_else(|| "酷狗接口请求失败".to_owned());
            return Err(ExternalPlatformError::new(
                "external_platform.kugou_api_error",
                message,
            ));
        }
        Ok(body)
    }

    fn kugou_load_credential(&self, owner_id: &str) -> ExternalPlatformResult<KugouCredential> {
        let reference = super::owner_scoped_credential_reference(CREDENTIAL_REFERENCE, owner_id);
        let credential = match self.load_credential(&reference)? {
            Some(payload) => serde_json::from_str::<Value>(&payload)
                .map(|value| KugouCredential::from_json(&value))
                .map_err(|_| {
                    ExternalPlatformError::new(
                        "external_platform.credential_invalid",
                        "酷狗凭据格式无效",
                    )
                }),
            None => Ok(KugouCredential::default()),
        }?;
        if let Some(device) = credential.device.as_ref() {
            self.kugou_restore_device(device);
        }
        Ok(credential)
    }

    fn kugou_commit_login_credential(
        &self,
        owner_id: &str,
        session_id: &str,
        credential: &KugouCredential,
    ) -> ExternalPlatformResult<()> {
        let _credential_guard = self.credential_mutations.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.credential_store_unavailable",
                "凭据更新服务暂时不可用",
            )
        })?;
        if !self.login_session_is_current(
            owner_id,
            NETMUSIC_MODULE_ID,
            Some(NETMUSIC_KUGOU_CHANNEL),
            session_id,
        )? {
            return Err(ExternalPlatformError::new(
                "external_platform.login_session_authority_lost",
                "酷狗登录会话已取消或被新会话替代",
            ));
        }
        let reference = super::owner_scoped_credential_reference(CREDENTIAL_REFERENCE, owner_id);
        self.save_credential_unlocked(&reference, &credential.to_json().to_string())
    }

    pub(crate) fn kugou_login_status(
        &self,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStatusResult> {
        let credential = self.kugou_load_credential(owner_id)?;
        Ok(ExternalIndexV2LoginStatusResult {
            logged_in: !credential.token.is_empty(),
            account_name: credential.account_name.or_else(|| {
                if credential.userid.is_empty() {
                    None
                } else {
                    Some(format!("酷狗用户 {}", credential.userid))
                }
            }),
            expires_at_unix_ms: None,
        })
    }

    pub(crate) async fn kugou_login_start(
        &self,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStartResult> {
        self.kugou_register_device().await;
        let device = self.kugou_device();
        let body = self
            .kugou_request(
                Some(&device),
                "GET",
                "https://login-user.kugou.com",
                "/v2/qrcode",
                vec![
                    ("appid".to_owned(), json!(1001)),
                    ("type".to_owned(), json!(1)),
                    ("plat".to_owned(), json!(4)),
                    (
                        "qrcode_txt".to_owned(),
                        json!(format!(
                            "https://h5.kugou.com/apps/loginQRCode/html/index.html?appid={APPID}&"
                        )),
                    ),
                    ("srcappid".to_owned(), json!(SRCAPPID)),
                ],
                None,
                KugouEncrypt::Web,
                Vec::new(),
                Vec::new(),
                false,
                false,
            )
            .await?;
        let key = json_str(&body, &["data", "qrcode"])
            .or_else(|| json_str(&body, &["data", "key"]))
            .or_else(|| json_str(&body, &["data", "qrcode_key"]))
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.kugou_qr_key_missing",
                    "酷狗二维码 key 获取失败",
                )
            })?;
        let qr_content =
            format!("https://h5.kugou.com/apps/loginQRCode/html/index.html?qrcode={key}");
        let expires_at_unix_ms = now_unix_ms() + 300_000;
        let session_id = self.insert_login_session(LoginSession {
            owner_id: owner_id.to_owned(),
            module_id: NETMUSIC_MODULE_ID.to_owned(),
            provider: Some(NETMUSIC_KUGOU_CHANNEL.to_owned()),
            kind: LoginSessionKind::Kugou { key, device },
            expires_at_unix_ms,
        })?;
        Ok(ExternalIndexV2LoginStartResult {
            login_session_id: session_id,
            qr_content: Some(qr_content.clone()),
            qr_matrix: qr_matrix_for_content(&qr_content),
            qr_image_png_base64: None,
            qr_image_mime_type: None,
            expires_at_unix_ms,
        })
    }

    pub(crate) async fn kugou_login_poll(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginPollResult> {
        let session = self
            .peek_login_session(
                owner_id,
                NETMUSIC_MODULE_ID,
                Some(NETMUSIC_KUGOU_CHANNEL),
                session_id,
            )
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.login_session_expired",
                    "登录会话不存在或已过期",
                )
            })?;
        self.begin_login_poll(session_id)?;
        let _poll_guard = KugouPollGuard {
            services: self,
            session_id,
        };
        let (key, device) = match session.kind {
            LoginSessionKind::KugouPasswordDone { credential } => {
                self.kugou_commit_login_credential(owner_id, session_id, &credential)?;
                self.remove_login_session(session_id);
                return Ok(ExternalIndexV2LoginPollResult {
                    status: "success".to_owned(),
                    account_name: credential.account_name,
                    message: Some("登录成功".to_owned()),
                });
            }
            LoginSessionKind::Kugou { key, device } => (key, device),
            _ => {
                self.remove_login_session(session_id);
                return Err(ExternalPlatformError::new(
                    "external_platform.login_session_invalid",
                    "登录会话类型不匹配",
                ));
            }
        };
        let body = self
            .kugou_request(
                Some(&device),
                "GET",
                "https://login-user.kugou.com",
                "/v2/get_userinfo_qrcode",
                vec![
                    ("plat".to_owned(), json!(4)),
                    ("appid".to_owned(), json!(APPID)),
                    ("srcappid".to_owned(), json!(SRCAPPID)),
                    ("qrcode".to_owned(), json!(key)),
                ],
                None,
                KugouEncrypt::Web,
                Vec::new(),
                Vec::new(),
                false,
                false,
            )
            .await?;
        let status = json_i64(&body, &["data", "status"]).unwrap_or(0);
        match status {
            4 => {
                let token = json_str(&body, &["data", "token"]).ok_or_else(|| {
                    ExternalPlatformError::new(
                        "external_platform.kugou_token_missing",
                        "扫码成功但未返回 token",
                    )
                })?;
                let userid = json_str(&body, &["data", "userid"]).unwrap_or_default();
                let credential = KugouCredential {
                    token,
                    userid,
                    account_name: json_str(&body, &["data", "nickname"])
                        .or_else(|| json_str(&body, &["data", "username"])),
                    device: Some(device.clone()),
                    ..KugouCredential::default()
                };
                self.kugou_commit_login_credential(owner_id, session_id, &credential)?;
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "success".to_owned(),
                    account_name: credential.account_name,
                    message: Some("登录成功".to_owned()),
                })
            }
            0 => {
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "expired".to_owned(),
                    account_name: None,
                    message: Some("二维码已过期".to_owned()),
                })
            }
            2 => Ok(ExternalIndexV2LoginPollResult {
                status: "scanned".to_owned(),
                account_name: None,
                message: Some("已扫码，请在手机上确认".to_owned()),
            }),
            1 => Ok(ExternalIndexV2LoginPollResult {
                status: "pending".to_owned(),
                account_name: None,
                message: Some("等待扫码…".to_owned()),
            }),
            status => {
                self.remove_login_session(session_id);
                let message = json_str(&body, &["data", "error_msg"])
                    .or_else(|| json_str(&body, &["error_msg"]))
                    .or_else(|| json_str(&body, &["msg"]))
                    .unwrap_or_else(|| "未知状态".to_owned());
                eprintln!("[kugou-login] terminal poll status={status} message={message}");
                Err(ExternalPlatformError::new(
                    "external_platform.kugou_login_status_unknown",
                    format!("酷狗登录返回未识别状态 {status}: {message}"),
                ))
            }
        }
    }

    pub(crate) async fn kugou_password_login(
        &self,
        owner_id: &str,
        account: &str,
        password: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStartResult> {
        self.kugou_register_device().await;
        let device = self.kugou_device();
        if account.trim().is_empty() || password.is_empty() {
            return Err(ExternalPlatformError::new(
                "external_platform.credential_invalid",
                "请输入账号和密码",
            ));
        }
        let date_now = now_unix_ms();
        let encrypt_key = random_alnum(16).to_lowercase();
        let key_md5 = md5_hex_str(&encrypt_key);
        let plaintext = json!({
            "pwd": password,
            "code": "",
            "clienttime_ms": date_now,
        })
        .to_string();
        let params = aes_cbc_encrypt_hex(
            plaintext.as_bytes(),
            &key_md5.as_bytes()[0..32],
            &key_md5.as_bytes()[16..32],
        )?;
        let rsa_payload = json!({ "clienttime_ms": date_now, "key": encrypt_key }).to_string();
        let pk = rsa_raw_encrypt_hex(rsa_payload.as_bytes(), RSA_PUBLIC_KEY)?.to_uppercase();
        let data = json!({
            "plat": 1,
            "support_multi": 1,
            "t1": LOGIN_T1,
            "t2": LOGIN_T2,
            "t3": "MCwwLDAsMCwwLDAsMCwwLDA=",
            "clienttime_ms": date_now,
            "username": account,
            "params": params,
            "pk": pk,
        });
        let body = self
            .kugou_request(
                Some(&device),
                "POST",
                "https://gateway.kugou.com",
                "/v9/login_by_pwd",
                Vec::new(),
                Some(data),
                KugouEncrypt::Android,
                Vec::new(),
                vec![("x-router".to_owned(), "login.user.kugou.com".to_owned())],
                false,
                false,
            )
            .await?;
        let secu_params = json_str(&body, &["data", "secu_params"]).ok_or_else(|| {
            let message = json_str(&body, &["data", "error_msg"])
                .or_else(|| json_str(&body, &["error_msg"]))
                .or_else(|| json_str(&body, &["msg"]))
                .unwrap_or_else(|| "酷狗账号密码登录失败".to_owned());
            ExternalPlatformError::new("external_platform.kugou_login_failed", message)
        })?;
        let decrypted = aes_cbc_decrypt_hex(
            &secu_params,
            &key_md5.as_bytes()[0..32],
            &key_md5.as_bytes()[16..32],
        )?;
        let info: Value = serde_json::from_slice(&decrypted)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&decrypted).to_string()));
        let token = json_str(&info, &["token"])
            .or_else(|| info.as_str().map(str::to_owned))
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.kugou_login_failed",
                    "登录响应中没有 token",
                )
            })?;
        let credential = KugouCredential {
            token,
            userid: json_str(&info, &["userid"]).unwrap_or_default(),
            vip_type: json_str(&info, &["vip_type"]).unwrap_or_default(),
            vip_token: json_str(&info, &["vip_token"]).unwrap_or_default(),
            t1: json_str(&info, &["t1"]).unwrap_or_default(),
            account_name: Some(account.to_owned()),
            device: Some(device),
        };
        let session_id = self.insert_login_session(LoginSession {
            owner_id: owner_id.to_owned(),
            module_id: NETMUSIC_MODULE_ID.to_owned(),
            provider: Some(NETMUSIC_KUGOU_CHANNEL.to_owned()),
            kind: LoginSessionKind::KugouPasswordDone { credential },
            expires_at_unix_ms: now_unix_ms() + 60_000,
        })?;
        Ok(ExternalIndexV2LoginStartResult {
            login_session_id: session_id,
            qr_content: None,
            qr_matrix: Vec::new(),
            qr_image_png_base64: None,
            qr_image_mime_type: None,
            expires_at_unix_ms: now_unix_ms() + 60_000,
        })
    }

    pub(crate) async fn kugou_search(
        &self,
        query: &str,
    ) -> ExternalPlatformResult<yichen_contracts::ExternalIndexV2SearchResult> {
        self.kugou_register_device().await;
        let device = self.kugou_device();
        let body = self
            .kugou_request(
                Some(&device),
                "GET",
                "https://gateway.kugou.com",
                "/v3/search/song",
                vec![
                    ("albumhide".to_owned(), json!(0)),
                    ("iscorrection".to_owned(), json!(1)),
                    ("keyword".to_owned(), json!(query)),
                    ("nocollect".to_owned(), json!(0)),
                    ("page".to_owned(), json!(1)),
                    ("pagesize".to_owned(), json!(30)),
                    ("platform".to_owned(), json!("AndroidFilter")),
                ],
                None,
                KugouEncrypt::Android,
                device.cookie_pairs(),
                vec![("x-router".to_owned(), "complexsearch.kugou.com".to_owned())],
                false,
                false,
            )
            .await?;
        let lists = json_array(&body, &["data", "lists"])
            .cloned()
            .unwrap_or_default();
        let mut candidates = Vec::new();
        let mut skipped_items = Vec::new();
        for item in lists {
            match kugou_song_candidate(&item) {
                Some(candidate) => candidates.push(candidate),
                None => {
                    if let Some(hash) = json_str(&item, &["FileHash"]) {
                        skipped_items.push(skipped(&hash, "歌曲信息不完整"));
                    }
                }
            }
        }
        Ok(yichen_contracts::ExternalIndexV2SearchResult {
            candidates,
            skipped: skipped_items,
        })
    }

    async fn kugou_user_playlists(
        &self,
        credential: &KugouCredential,
        cookie: &[(String, String)],
    ) -> ExternalPlatformResult<Vec<Value>> {
        const PAGE_SIZE: usize = 30;
        const MAX_PAGES: usize = 10_000;

        let mut playlists = Vec::new();
        let mut seen = HashSet::new();
        let mut consumed = 0_usize;
        for page_number in 1..=MAX_PAGES {
            let body = self
                .kugou_request(
                    credential.device.as_ref(),
                    "POST",
                    "https://gateway.kugou.com",
                    "/v7/get_all_list",
                    vec![
                        ("plat".to_owned(), json!(1)),
                        ("userid".to_owned(), json!(credential.userid)),
                        ("token".to_owned(), json!(credential.token)),
                    ],
                    Some(json!({
                        "userid": credential.userid,
                        "token": credential.token,
                        "total_ver": 979,
                        "type": 2,
                        "page": page_number,
                        "pagesize": PAGE_SIZE,
                    })),
                    KugouEncrypt::Android,
                    cookie.to_vec(),
                    vec![(
                        "x-router".to_owned(),
                        "cloudlist.service.kugou.com".to_owned(),
                    )],
                    false,
                    false,
                )
                .await?;
            let total = kugou_page_total(&body);
            let page = json_array(&body, &["data", "info"])
                .or_else(|| json_array(&body, &["data", "list"]));
            let Some(page) = page else {
                if total == Some(0) {
                    return Ok(playlists);
                }
                return Err(ExternalPlatformError::new(
                    "external_platform.kugou_response_invalid",
                    "酷狗歌单响应缺少列表",
                ));
            };
            let received = page.len();
            if received == 0 {
                if total.is_some_and(|total| consumed < total) {
                    return Err(ExternalPlatformError::new(
                        "external_platform.kugou_response_invalid",
                        "酷狗歌单分页提前结束，未执行不完整引入",
                    ));
                }
                return Ok(playlists);
            }
            consumed = consumed.saturating_add(received);
            let mut added = 0_usize;
            for playlist in page {
                let identity = kugou_playlist_id(playlist).unwrap_or_else(|| playlist.to_string());
                if seen.insert(identity) {
                    playlists.push(playlist.clone());
                    added += 1;
                }
            }
            if received == PAGE_SIZE && added == 0 {
                return Err(ExternalPlatformError::new(
                    "external_platform.kugou_response_invalid",
                    "酷狗歌单分页重复，未执行不完整引入",
                ));
            }
            if total.is_some_and(|total| consumed >= total) {
                return Ok(playlists);
            }
            if received < PAGE_SIZE {
                if total.is_some_and(|total| consumed < total) {
                    return Err(ExternalPlatformError::new(
                        "external_platform.kugou_response_invalid",
                        "酷狗歌单分页数量与总数不一致，未执行不完整引入",
                    ));
                }
                return Ok(playlists);
            }
        }
        Err(ExternalPlatformError::new(
            "external_platform.kugou_response_invalid",
            "酷狗歌单分页超过安全上限，未执行不完整引入",
        ))
    }

    async fn kugou_playlist_tracks(
        &self,
        credential: &KugouCredential,
        cookie: &[(String, String)],
        playlist_id: &str,
        expected_total: Option<usize>,
    ) -> ExternalPlatformResult<Vec<Value>> {
        const PAGE_SIZE: usize = 100;
        const MAX_PAGES: usize = 10_000;

        let mut tracks = Vec::new();
        let mut seen = HashSet::new();
        let mut consumed = 0_usize;
        for page_number in 1..=MAX_PAGES {
            let body = self
                .kugou_request(
                    credential.device.as_ref(),
                    "POST",
                    "https://gateway.kugou.com",
                    "/v4/get_list_all_file",
                    Vec::new(),
                    Some(json!({
                        "listid": playlist_id,
                        "userid": credential.userid,
                        "area_code": 1,
                        "show_relate_goods": 0,
                        "pagesize": PAGE_SIZE,
                        "allplatform": 1,
                        "show_cover": 1,
                        "type": 0,
                        "token": credential.token,
                        "page": page_number,
                    })),
                    KugouEncrypt::Android,
                    cookie.to_vec(),
                    vec![(
                        "x-router".to_owned(),
                        "cloudlist.service.kugou.com".to_owned(),
                    )],
                    false,
                    false,
                )
                .await?;
            let response_total = kugou_page_total(&body);
            if response_total
                .zip(expected_total)
                .is_some_and(|(response, expected)| response != expected)
            {
                return Err(ExternalPlatformError::new(
                    "external_platform.kugou_response_invalid",
                    format!(
                        "酷狗歌单 {playlist_id} 的歌曲总数在读取期间发生变化，未执行不完整引入"
                    ),
                ));
            }
            let total = response_total.or(expected_total);
            let page = json_array(&body, &["data", "info"])
                .or_else(|| json_array(&body, &["data", "list"]));
            let Some(page) = page else {
                if total == Some(0) {
                    return Ok(tracks);
                }
                return Err(ExternalPlatformError::new(
                    "external_platform.kugou_response_invalid",
                    "酷狗歌单歌曲响应缺少列表",
                ));
            };
            let received = page.len();
            if received == 0 {
                if total.is_some_and(|total| consumed < total) {
                    return Err(ExternalPlatformError::new(
                        "external_platform.kugou_response_invalid",
                        format!("酷狗歌单 {playlist_id} 的歌曲分页提前结束，未执行不完整引入"),
                    ));
                }
                return Ok(tracks);
            }
            consumed = consumed.saturating_add(received);
            let mut added = 0_usize;
            for track in page {
                let identity = kugou_track_identity(track).unwrap_or_else(|| track.to_string());
                if seen.insert(identity) {
                    tracks.push(track.clone());
                    added += 1;
                }
            }
            if received == PAGE_SIZE && added == 0 {
                return Err(ExternalPlatformError::new(
                    "external_platform.kugou_response_invalid",
                    format!("酷狗歌单 {playlist_id} 的歌曲分页重复，未执行不完整引入"),
                ));
            }
            if total.is_some_and(|total| consumed >= total) {
                return Ok(tracks);
            }
            if received < PAGE_SIZE {
                if total.is_some_and(|total| consumed < total) {
                    return Err(ExternalPlatformError::new(
                        "external_platform.kugou_response_invalid",
                        format!(
                            "酷狗歌单 {playlist_id} 的歌曲分页数量与总数不一致，未执行不完整引入"
                        ),
                    ));
                }
                return Ok(tracks);
            }
        }
        Err(ExternalPlatformError::new(
            "external_platform.kugou_response_invalid",
            format!("酷狗歌单 {playlist_id} 的歌曲分页超过安全上限，未执行不完整引入"),
        ))
    }

    pub(crate) async fn kugou_import_sources(
        &self,
        store: Arc<PostgresExternalCollectionStore>,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2ImportSourcesResult> {
        let credential = self.kugou_load_credential(owner_id)?;
        self.kugou_register_device().await;
        if credential.token.is_empty() {
            return Err(ExternalPlatformError::new(
                "external_platform.auth_required",
                "请先登录酷狗账号",
            ));
        }
        let cookie = credential.cookie_pairs();
        let playlists = self.kugou_user_playlists(&credential, &cookie).await?;
        let mut candidates = Vec::new();
        let mut summaries = Vec::new();
        let mut skipped_items = Vec::new();
        let mut importable_playlists = 0_usize;
        let mut completely_read_playlists = 0_usize;
        let mut completely_read_tracks = 0_usize;
        for playlist in playlists {
            if json_i64(&playlist, &["is_del"]).is_some_and(|value| value != 0) {
                continue;
            }
            let expected_track_count = kugou_playlist_track_count(&playlist);
            if expected_track_count == Some(0) {
                continue;
            }
            importable_playlists = importable_playlists.saturating_add(1);
            let playlist_id = kugou_playlist_id(&playlist).unwrap_or_default();
            if playlist_id.is_empty() {
                skipped_items.push(skipped("unknown-playlist", "歌单缺少稳定标识"));
                continue;
            }
            let title = json_str(&playlist, &["specialname"])
                .or_else(|| json_str(&playlist, &["special_name"]))
                .or_else(|| json_str(&playlist, &["name"]))
                .unwrap_or_else(|| format!("酷狗歌单 {playlist_id}"));
            let tracks = match self
                .kugou_playlist_tracks(&credential, &cookie, &playlist_id, expected_track_count)
                .await
            {
                Ok(tracks) => tracks,
                Err(error) => {
                    // One playlist failing must not abort the whole refresh.
                    skipped_items.push(skipped(
                        &playlist_id,
                        &format!("歌单读取失败: {}", error.message),
                    ));
                    continue;
                }
            };
            completely_read_playlists = completely_read_playlists.saturating_add(1);
            let complete_track_count = tracks.len();
            completely_read_tracks = completely_read_tracks.saturating_add(complete_track_count);
            for track in tracks {
                match kugou_song_candidate(&track) {
                    Some(item) => candidates.push(item),
                    None => {
                        if let Some(hash) = json_str(&track, &["hash"]) {
                            skipped_items.push(skipped(&hash, "歌曲信息不完整"));
                        }
                    }
                }
            }
            let count = expected_track_count
                .unwrap_or(complete_track_count)
                .try_into()
                .unwrap_or(u64::MAX);
            summaries.push(source_summary("playlist", &playlist_id, &title, count));
        }
        ensure_kugou_playlist_read_progress(importable_playlists, completely_read_playlists)?;
        ensure_kugou_candidate_progress(completely_read_tracks, candidates.len())?;
        // The synchronous PostgreSQL import must run on a blocking thread;
        // calling it directly from this async context panics the runtime.
        let (imported, skipped_items, _storage_failures, _any_success) =
            super::run_storage_imports(
                self.cover_cache(),
                store,
                owner_id,
                NETMUSIC_MODULE_ID,
                candidates,
                summaries.clone(),
                skipped_items,
            )
            .await?;
        Ok(ExternalIndexV2ImportSourcesResult {
            sources: summaries,
            imported,
            skipped: skipped_items,
        })
    }

    pub(crate) async fn kugou_prepare_audio(
        &self,
        owner_id: &str,
        entry: &ExternalIndexV2Entry,
    ) -> ExternalPlatformResult<ExternalIndexV2LaunchPreparation> {
        let credential = self.kugou_load_credential(owner_id)?;
        self.kugou_register_device().await;
        let hash = entry
            .source_fields
            .get("hash")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                entry
                    .source_fields
                    .get("kugou_hash")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| entry.remote_id.clone());
        // Older cloud-playlist imports mislabeled `audio_id` as a MixSong id.
        // Only source rows carrying the new provenance marker may send IDs.
        let resource_ids = kugou_trusted_resource_ids(&entry.source_fields);
        let device = credential
            .device
            .clone()
            .unwrap_or_else(|| self.kugou_device());
        let mut cookie = device.cookie_pairs();
        cookie.extend(credential.cookie_pairs());
        let v5_auth = kugou_v5_request_auth();
        let primary_resolution = kugou_resolve_primary_stream(
            self.kugou_request(
                Some(&device),
                "GET",
                "https://trackercdn.kugou.com",
                "/v5/url",
                vec![
                    ("album_id".to_owned(), json!(resource_ids.album_id)),
                    ("area_code".to_owned(), json!(1)),
                    ("hash".to_owned(), json!(hash.to_lowercase())),
                    ("ssa_flag".to_owned(), json!("is_fromtrack")),
                    ("version".to_owned(), json!(11430)),
                    ("page_id".to_owned(), json!(151369488)),
                    ("quality".to_owned(), json!(128)),
                    (
                        "album_audio_id".to_owned(),
                        json!(resource_ids.album_audio_id),
                    ),
                    ("behavior".to_owned(), json!("play")),
                    ("pid".to_owned(), json!(2)),
                    ("cmd".to_owned(), json!(26)),
                    ("pidversion".to_owned(), json!(3001)),
                    ("IsFreePart".to_owned(), json!(0)),
                    (
                        "ppage_id".to_owned(),
                        json!("463467626,350369493,788954147"),
                    ),
                    ("cdnBackup".to_owned(), json!(1)),
                    ("module".to_owned(), json!("")),
                    ("clientver".to_owned(), json!(11430)),
                ],
                None,
                KugouEncrypt::Android,
                cookie.clone(),
                vec![("x-router".to_owned(), "trackercdn.kugou.com".to_owned())],
                v5_auth.add_sign_key,
                v5_auth.skip_signature,
            )
            .await,
        )?;
        let (mut stream_url, primary_failure, allow_vip_fallback) = match primary_resolution {
            KugouPrimaryStreamResolution::Ready(stream_url) => (Some(stream_url), None, false),
            KugouPrimaryStreamResolution::NeedsVip(cause) => (
                None,
                Some(cause),
                kugou_allows_vip_fallback(cause, &credential.vip_token, &credential.vip_type),
            ),
        };
        let mut vip_attempted = false;
        if stream_url.is_none() && allow_vip_fallback && !credential.token.is_empty() {
            vip_attempted = true;
            let vip_body = self
                .kugou_request(
                    Some(&device),
                    "POST",
                    "http://tracker.kugou.com",
                    "/v6/priv_url",
                    Vec::new(),
                    Some(json!({
                        "area_code": "1",
                        "behavior": "play",
                        "qualities": ["128", "320", "flac", "high"],
                        "resource": {
                            "album_audio_id": resource_ids.album_audio_id,
                            "collect_list_id": "3",
                            "collect_time": now_unix_ms(),
                            "hash": hash,
                            "id": 0,
                            "page_id": 1,
                            "type": "audio",
                        },
                        "token": credential.token,
                        "tracker_param": {
                            "all_m": 1,
                            "auth": "",
                            "is_free_part": 0,
                            "key": md5_hex_str(&format!(
                                "{hash}{PRIV_KEY_SALT}{APPID}{}{}",
                                device.mid, credential.userid
                            )),
                            "module_id": 0,
                            "need_climax": 1,
                            "need_xcdn": 1,
                            "open_time": "",
                            "pid": "411",
                            "pidversion": "3001",
                            "priv_vip_type": "6",
                            "viptoken": credential.vip_token,
                        },
                        "userid": credential.userid,
                        "vip": credential.vip_type,
                    })),
                    KugouEncrypt::Android,
                    cookie,
                    Vec::new(),
                    false,
                    false,
                )
                .await
                .map_err(|error| kugou_playback_request_failure(KugouPlaybackStage::Vip, error))?;
            stream_url = kugou_extract_url(&vip_body);
        }
        let Some(stream_url) = stream_url else {
            let cause = if vip_attempted {
                KugouPlaybackFailureCause::VipUrlMissing
            } else {
                primary_failure.unwrap_or(KugouPlaybackFailureCause::PrimaryUrlMissing)
            };
            return Err(kugou_terminal_playback_error(cause));
        };
        let (lyrics_lrc, lyrics_tlrc) =
            self.kugou_fetch_lyrics(entry).await.unwrap_or((None, None));
        Ok(ExternalIndexV2LaunchPreparation::AudioReady {
            entry: Box::new(entry.clone()),
            mime_type: audio_mime_type_from_url(&stream_url).to_owned(),
            stream_url,
            lyrics_lrc,
            lyrics_tlrc,
        })
    }

    async fn kugou_fetch_lyrics(
        &self,
        entry: &ExternalIndexV2Entry,
    ) -> ExternalPlatformResult<(Option<String>, Option<String>)> {
        let hash = entry
            .source_fields
            .get("hash")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| entry.remote_id.clone());
        let album_audio_id = kugou_trusted_resource_ids(&entry.source_fields).album_audio_id;
        // The external index stores seconds, while Kugou's lyrics search
        // contract uses milliseconds. Sending the stored value verbatim makes
        // an otherwise exact hash lookup return an empty candidate list.
        let duration = kugou_lyrics_duration_ms(&entry.source_fields);
        let keyword = kugou_lyrics_keyword(&entry.source_fields, &entry.mechanical_name);
        // The provider's current /v1/search endpoint can return HTTP 200 with
        // an empty body. The legacy hash search remains live and returns the
        // candidate array at the response root, so prefer it and retain v1 as
        // a compatibility fallback for resources only known to that index.
        let legacy_body = self
            .kugou_request(
                None,
                "GET",
                "https://lyrics.kugou.com",
                "/search",
                vec![
                    ("ver".to_owned(), json!(1)),
                    ("man".to_owned(), json!("yes")),
                    ("client".to_owned(), json!("pc")),
                    ("keyword".to_owned(), json!(keyword)),
                    ("duration".to_owned(), json!(duration)),
                    ("hash".to_owned(), json!(hash.clone())),
                ],
                None,
                KugouEncrypt::Android,
                Vec::new(),
                Vec::new(),
                false,
                true,
            )
            .await?;
        let mut list = kugou_lyric_candidates(&legacy_body)
            .cloned()
            .unwrap_or_default();
        if list.is_empty() {
            let v1_body = self
                .kugou_request(
                    None,
                    "GET",
                    "https://lyrics.kugou.com",
                    "/v1/search",
                    vec![
                        ("album_audio_id".to_owned(), json!(album_audio_id)),
                        ("appid".to_owned(), json!(APPID)),
                        ("clientver".to_owned(), json!(CLIENTVER)),
                        ("duration".to_owned(), json!(duration)),
                        ("hash".to_owned(), json!(hash)),
                        ("keyword".to_owned(), json!("")),
                        ("lrctxt".to_owned(), json!(1)),
                        ("man".to_owned(), json!("no")),
                    ],
                    None,
                    KugouEncrypt::Android,
                    Vec::new(),
                    Vec::new(),
                    false,
                    true,
                )
                .await?;
            list = kugou_lyric_candidates(&v1_body)
                .cloned()
                .unwrap_or_default();
        }
        let Some(first) = list.first() else {
            return Ok((None, None));
        };
        let id = json_i64(first, &["id"]).unwrap_or(0);
        let accesskey = json_str(first, &["accesskey"]).unwrap_or_default();
        if id == 0 || accesskey.is_empty() {
            return Ok((None, None));
        }
        let lyric_body = self
            .kugou_request(
                None,
                "GET",
                "https://lyrics.kugou.com",
                "/download",
                vec![
                    ("ver".to_owned(), json!(1)),
                    ("client".to_owned(), json!("android")),
                    ("id".to_owned(), json!(id)),
                    ("accesskey".to_owned(), json!(accesskey)),
                    ("fmt".to_owned(), json!("lrc")),
                    ("charset".to_owned(), json!("utf8")),
                ],
                None,
                KugouEncrypt::Android,
                Vec::new(),
                Vec::new(),
                false,
                false,
            )
            .await?;
        let content = json_str(&lyric_body, &["data", "content"])
            .or_else(|| json_str(&lyric_body, &["content"]))
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.kugou_lyric_missing",
                    "酷狗歌词获取失败",
                )
            })?;
        let decoded = base64_decode(&content)?;
        let text = String::from_utf8_lossy(&decoded).into_owned();
        Ok((Some(text), None))
    }
}

fn kugou_page_total(body: &Value) -> Option<usize> {
    json_i64(body, &["data", "total"])
        .or_else(|| json_i64(body, &["data", "list_count"]))
        .or_else(|| json_i64(body, &["data", "total_count"]))
        .or_else(|| json_i64(body, &["data", "totalCount"]))
        .or_else(|| json_i64(body, &["data", "total_num"]))
        .or_else(|| json_i64(body, &["data", "total_size"]))
        .or_else(|| json_i64(body, &["data", "recordcount"]))
        .or_else(|| json_i64(body, &["total"]))
        .filter(|value| *value >= 0)
        .map(|value| value as usize)
}

fn kugou_playlist_id(playlist: &Value) -> Option<String> {
    json_str(playlist, &["listid"])
        .or_else(|| json_str(playlist, &["global_collection_id"]))
        .or_else(|| json_str(playlist, &["specialid"]))
        .or_else(|| json_str(playlist, &["special_id"]))
        .or_else(|| json_str(playlist, &["id"]))
}

fn kugou_playlist_track_count(playlist: &Value) -> Option<usize> {
    json_i64(playlist, &["count"])
        .or_else(|| json_i64(playlist, &["m_count"]))
        .or_else(|| json_i64(playlist, &["songcount"]))
        .or_else(|| json_i64(playlist, &["song_count"]))
        .filter(|value| *value >= 0)
        .map(|value| value as usize)
}

fn ensure_kugou_playlist_read_progress(
    importable_playlists: usize,
    completely_read_playlists: usize,
) -> ExternalPlatformResult<()> {
    if importable_playlists > 0 && completely_read_playlists == 0 {
        return Err(ExternalPlatformError::new(
            "external_platform.kugou_response_invalid",
            "酷狗返回了非空歌单，但没有任何歌单被完整读取，未执行空结果引入",
        ));
    }
    Ok(())
}

fn ensure_kugou_candidate_progress(
    completely_read_tracks: usize,
    parsed_candidates: usize,
) -> ExternalPlatformResult<()> {
    if completely_read_tracks > 0 && parsed_candidates == 0 {
        return Err(ExternalPlatformError::new(
            "external_platform.kugou_response_invalid",
            "酷狗返回了歌曲，但所有歌曲都无法转换为索引候选，未执行空结果引入",
        ));
    }
    Ok(())
}

fn kugou_track_identity(track: &Value) -> Option<String> {
    json_str(track, &["FileHash"])
        .or_else(|| json_str(track, &["hash"]))
        .or_else(|| json_str(track, &["Hash"]))
}

fn json_scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(boolean) => boolean.to_string(),
        other => other.to_string(),
    }
}

fn kugou_song_candidate(item: &Value) -> Option<ExternalIndexV2ImportCandidate> {
    let hash = json_str(item, &["FileHash"])
        .or_else(|| json_str(item, &["hash"]))
        .or_else(|| json_str(item, &["Hash"]))?;
    let raw_name = json_str(item, &["FileName"])
        .or_else(|| json_str(item, &["filename"]))
        .unwrap_or_default();
    let song_name = json_str(item, &["SongName"])
        .or_else(|| json_str(item, &["songname"]))
        .or_else(|| json_str(item, &["name"]))
        .unwrap_or(raw_name);
    let artist = json_str(item, &["SingerName"])
        .or_else(|| json_str(item, &["singer_name"]))
        .or_else(|| json_str(item, &["singer"]))
        .or_else(|| json_str(item, &["singerinfo", "name"]));
    let album = json_str(item, &["AlbumName"])
        .or_else(|| json_str(item, &["album_name"]))
        .or_else(|| json_str(item, &["album"]))
        .or_else(|| json_str(item, &["albuminfo", "name"]));
    let mut duration = json_i64(item, &["Duration"])
        .or_else(|| json_i64(item, &["duration"]))
        .or_else(|| json_i64(item, &["timelen"]))
        .unwrap_or(0)
        .max(0);
    if duration > 10_000 {
        duration /= 1000;
    }
    let album_id = json_i64(item, &["AlbumID"])
        .or_else(|| json_i64(item, &["album_id"]))
        .unwrap_or(0);
    let album_audio_id = json_i64(item, &["EMixSongID"])
        .or_else(|| json_i64(item, &["MixSongID"]))
        .or_else(|| json_i64(item, &["mixsongid"]))
        .or_else(|| json_i64(item, &["AlbumAudioID"]))
        .or_else(|| json_i64(item, &["AlbumAudioId"]))
        .or_else(|| json_i64(item, &["album_audio_id"]))
        .or_else(|| json_i64(item, &["ID"]))
        .filter(|id| *id > 0);
    let audio_id = json_i64(item, &["audio_id"]).filter(|id| *id > 0);
    if song_name.trim().is_empty() {
        return None;
    }
    let mut source_fields = serde_json::Map::new();
    source_fields.insert("name".to_owned(), json!(song_name));
    source_fields.insert("hash".to_owned(), json!(hash));
    let artist_display = artist.clone().unwrap_or_default();
    source_fields.insert("artist".to_owned(), json!(artist_display));
    source_fields.insert("album".to_owned(), json!(album.unwrap_or_default()));
    if let Some(cover_url) = json_str(item, &["Img"])
        .or_else(|| json_str(item, &["Image"]))
        .or_else(|| json_str(item, &["img"]))
        .or_else(|| json_str(item, &["image"]))
        .or_else(|| json_str(item, &["cover"]))
        .and_then(|url| normalize_kugou_cover_url(&url))
    {
        source_fields.insert("cover_url".to_owned(), json!(cover_url));
    }
    source_fields.insert("duration_seconds".to_owned(), json!(duration));
    source_fields.insert("album_id".to_owned(), json!(album_id));
    if let Some(audio_id) = audio_id {
        source_fields.insert("audio_id".to_owned(), json!(audio_id));
    }
    if let Some(album_audio_id) = album_audio_id {
        source_fields.insert("album_audio_id".to_owned(), json!(album_audio_id));
        source_fields.insert(KUGOU_TRUSTED_ALBUM_AUDIO_ID_FIELD.to_owned(), json!(true));
    }
    let mechanical_name = if let Some(artist) = artist {
        format!("{artist} - {song_name}")
    } else {
        song_name.clone()
    };
    Some(candidate(
        "music_song",
        Some(NETMUSIC_KUGOU_CHANNEL),
        &hash,
        Some(format!("https://www.kugou.com/song/{hash}.html")),
        &mechanical_name,
        Value::Object(source_fields),
        ExternalIndexV2UsagePipeline::Audio,
    ))
}

fn normalize_kugou_cover_url(value: &str) -> Option<String> {
    let value = value.trim().replace("{size}", "400");
    if value.starts_with("//") {
        Some(format!("https:{value}"))
    } else if value.starts_with("https://") {
        Some(value)
    } else {
        value
            .strip_prefix("http://")
            .map(|suffix| format!("https://{suffix}"))
    }
}

fn kugou_extract_url(body: &Value) -> Option<String> {
    const URL_KEYS: &[&str] = &[
        "url",
        "play_url",
        "playUrl",
        "backupUrl",
        "backup_url",
        "urlBackup",
    ];
    for key in URL_KEYS {
        for container in [Some(body), body.get("data")] {
            if let Some(url) = container
                .and_then(|value| value.get(*key))
                .and_then(kugou_extract_media_url_value)
            {
                return Some(url);
            }
        }
    }
    None
}

fn kugou_extract_media_url_value(value: &Value) -> Option<String> {
    match value {
        Value::String(url) => kugou_is_media_url(url).then(|| url.trim().to_owned()),
        Value::Array(urls) => urls.iter().find_map(kugou_extract_media_url_value),
        _ => None,
    }
}

fn kugou_is_media_url(url: &str) -> bool {
    let url = url.trim().to_ascii_lowercase();
    (url.starts_with("http://") || url.starts_with("https://"))
        && (url.contains(".mp3")
            || url.contains(".m4a")
            || url.contains(".flac")
            || url.contains(".aac")
            || url.contains(".ogg")
            || url.contains(".wav")
            || url.contains("trackercdn")
            || url.contains("fs.kg")
            || url.contains("fs.youth")
            || url.contains("bssdl")
            || url.contains("/v2/"))
}

fn kugou_resolve_primary_stream(
    outcome: ExternalPlatformResult<Value>,
) -> ExternalPlatformResult<KugouPrimaryStreamResolution> {
    match outcome {
        Ok(body) => {
            if let Some(url) = kugou_extract_url(&body) {
                return Ok(KugouPrimaryStreamResolution::Ready(url));
            }
            let cause = match json_i64(&body, &["data", "status"])
                .or_else(|| json_i64(&body, &["status"]))
            {
                Some(2..=4) => KugouPlaybackFailureCause::PrimaryAccessDenied,
                Some(0) => KugouPlaybackFailureCause::PrimaryApiRejected,
                _ => KugouPlaybackFailureCause::PrimaryUrlMissing,
            };
            Ok(KugouPrimaryStreamResolution::NeedsVip(cause))
        }
        // Preserve provider rejection as a typed playback cause. The caller
        // deliberately does not send these malformed/denied requests to v6.
        Err(error) if error.code == "external_platform.kugou_api_error" => Ok(
            KugouPrimaryStreamResolution::NeedsVip(KugouPlaybackFailureCause::PrimaryApiRejected),
        ),
        Err(error) => Err(kugou_playback_request_failure(
            KugouPlaybackStage::Primary,
            error,
        )),
    }
}

fn kugou_lyrics_duration_ms(source_fields: &Value) -> i64 {
    json_i64(source_fields, &["duration_seconds"])
        .unwrap_or(0)
        .max(0)
        .saturating_mul(1_000)
}

fn kugou_lyrics_keyword(source_fields: &Value, mechanical_name: &str) -> String {
    let artist = json_str(source_fields, &["artist"]).unwrap_or_default();
    let name = json_str(source_fields, &["name"]).unwrap_or_default();
    match (artist.trim(), name.trim()) {
        ("", "") => mechanical_name.to_owned(),
        ("", name) => name.to_owned(),
        (artist, "") => artist.to_owned(),
        (artist, name) => format!("{artist} - {name}"),
    }
}

fn kugou_lyric_candidates(body: &Value) -> Option<&Vec<Value>> {
    json_array(body, &["candidates"])
        .or_else(|| json_array(body, &["data", "candidates"]))
        .or_else(|| json_array(body, &["data", "lists"]))
        .or_else(|| json_array(body, &["data", "list"]))
        .or_else(|| json_array(body, &["lists"]))
        .or_else(|| json_array(body, &["list"]))
}

#[cfg(test)]
mod tests {
    use super::{
        KugouCredential, KugouDevice, KugouPlaybackFailureCause, KugouPrimaryStreamResolution,
        ensure_kugou_candidate_progress, ensure_kugou_playlist_read_progress,
        kugou_allows_vip_fallback, kugou_extract_url, kugou_lyric_candidates,
        kugou_lyrics_duration_ms, kugou_lyrics_keyword, kugou_page_total, kugou_playlist_id,
        kugou_playlist_track_count, kugou_resolve_primary_stream, kugou_song_candidate,
        kugou_terminal_playback_error, kugou_trusted_resource_ids, kugou_v5_request_auth,
    };
    use crate::external_platform::ExternalPlatformError;
    use serde_json::json;

    #[test]
    fn pagination_metadata_accepts_provider_field_variants() {
        assert_eq!(kugou_page_total(&json!({"data": {"total": 31}})), Some(31));
        assert_eq!(
            kugou_page_total(&json!({"data": {"total_count": 201}})),
            Some(201)
        );
        assert_eq!(
            kugou_page_total(&json!({"data": {"list_count": 3}})),
            Some(3)
        );
        assert_eq!(
            kugou_playlist_id(&json!({"special_id": 42})).as_deref(),
            Some("42")
        );
        assert_eq!(
            kugou_playlist_id(&json!({"listid": 42})).as_deref(),
            Some("42")
        );
        assert_eq!(
            kugou_playlist_id(&json!({"global_collection_id": "global-42"})).as_deref(),
            Some("global-42")
        );
        assert_eq!(kugou_playlist_track_count(&json!({"count": 2})), Some(2));
        assert_eq!(
            kugou_playlist_track_count(&json!({"m_count": "2"})),
            Some(2)
        );
    }

    #[test]
    fn primary_business_rejection_remains_typed_without_blind_vip_fallback() {
        let resolution = kugou_resolve_primary_stream(Err(ExternalPlatformError::new(
            "external_platform.kugou_api_error",
            "provider detail must not escape",
        )))
        .expect("a business rejection is a typed playback decision");

        assert_eq!(
            resolution,
            KugouPrimaryStreamResolution::NeedsVip(KugouPlaybackFailureCause::PrimaryApiRejected)
        );
        assert!(!kugou_allows_vip_fallback(
            KugouPlaybackFailureCause::PrimaryApiRejected,
            "vip-token",
            "1"
        ));
        let error = kugou_terminal_playback_error(KugouPlaybackFailureCause::PrimaryApiRejected);
        assert_eq!(error.code, "external_platform.kugou_playback_failed");
        assert_eq!(
            error.cause_code,
            Some("external_platform.kugou_playback.primary_api_rejected")
        );
    }

    #[test]
    fn playback_contract_status_two_is_an_access_denial() {
        let resolution = kugou_resolve_primary_stream(Ok(json!({"status": 2})))
            .expect("a provider denial is a typed playback result");
        let KugouPrimaryStreamResolution::NeedsVip(cause) = resolution else {
            panic!("status 2 must be a typed denial");
        };
        assert_eq!(cause, KugouPlaybackFailureCause::PrimaryAccessDenied);
        assert!(!kugou_allows_vip_fallback(cause, "", ""));
        assert!(!kugou_allows_vip_fallback(cause, "vip-token", "0"));
        assert!(kugou_allows_vip_fallback(cause, "vip-token", "1"));
        assert!(!kugou_allows_vip_fallback(
            KugouPlaybackFailureCause::PrimaryUrlMissing,
            "",
            ""
        ));
        assert!(kugou_allows_vip_fallback(
            KugouPlaybackFailureCause::PrimaryUrlMissing,
            "vip-token",
            "1"
        ));
        let error = kugou_terminal_playback_error(cause);
        assert_eq!(error.code, "external_platform.auth_required");
        assert_eq!(
            error.cause_code,
            Some("external_platform.kugou_playback.primary_access_denied")
        );
    }

    #[test]
    fn playback_contract_extracts_root_and_data_media_urls_only() {
        assert_eq!(
            kugou_extract_url(&json!({
                "status": 1,
                "url": ["", "https://fs.youthandroid.kugou.com/audio.mp3"]
            }))
            .as_deref(),
            Some("https://fs.youthandroid.kugou.com/audio.mp3")
        );
        assert_eq!(
            kugou_extract_url(&json!({
                "data": {"url": "https://media.example.test/track.flac"}
            }))
            .as_deref(),
            Some("https://media.example.test/track.flac")
        );
        assert_eq!(
            kugou_extract_url(&json!({
                "status": 1,
                "backupUrl": ["https://bssdl.kugou.com/backup-stream"]
            }))
            .as_deref(),
            Some("https://bssdl.kugou.com/backup-stream")
        );
        assert_eq!(
            kugou_extract_url(&json!({
                "url": "https://imgessl.kugou.com/stdmusic/400/cover.jpg"
            })),
            None
        );
    }

    #[test]
    fn lyrics_search_converts_index_seconds_back_to_provider_milliseconds() {
        assert_eq!(
            kugou_lyrics_duration_ms(&json!({"duration_seconds": 180})),
            180_000
        );
    }

    #[test]
    fn lyrics_search_accepts_the_live_legacy_root_candidate_shape() {
        let body = json!({
            "status": 200,
            "candidates": [{"id": 42, "accesskey": "provider-issued"}]
        });
        let candidates = kugou_lyric_candidates(&body).expect("legacy candidates must be visible");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0]["id"], 42);
    }

    #[test]
    fn lyrics_search_uses_stable_provider_metadata_for_the_legacy_keyword() {
        assert_eq!(
            kugou_lyrics_keyword(
                &json!({
                    "artist": "放課後ティータイム",
                    "name": "Don't say\"lazy\""
                }),
                "renamed resource"
            ),
            "放課後ティータイム - Don't say\"lazy\""
        );
        assert_eq!(
            kugou_lyrics_keyword(&json!({}), "stable mechanical name"),
            "stable mechanical name"
        );
    }

    #[test]
    fn nonempty_playlist_discovery_cannot_report_a_silent_empty_success() {
        let error = ensure_kugou_playlist_read_progress(2, 0)
            .expect_err("all failed playlist reads must fail the refresh");
        assert_eq!(error.code, "external_platform.kugou_response_invalid");
        ensure_kugou_playlist_read_progress(2, 1).expect("partial provider failure is isolated");
        ensure_kugou_playlist_read_progress(0, 0).expect("an actually empty account is valid");

        let error = ensure_kugou_candidate_progress(4, 0)
            .expect_err("all malformed tracks must fail the refresh");
        assert_eq!(error.code, "external_platform.kugou_response_invalid");
        ensure_kugou_candidate_progress(4, 1).expect("a valid subset remains importable");
        ensure_kugou_candidate_progress(0, 0).expect("empty playlists have no candidates");
    }

    #[test]
    fn credential_round_trip_keeps_the_device_that_issued_the_token() {
        let credential = KugouCredential {
            token: "token".to_owned(),
            userid: "42".to_owned(),
            device: Some(KugouDevice {
                guid: "guid".to_owned(),
                mid: "mid".to_owned(),
                dev: "device".to_owned(),
                mac: "02:00:00:00:00:00".to_owned(),
                webgl: "webgl".to_owned(),
                dfid: "dfid".to_owned(),
            }),
            ..KugouCredential::default()
        };

        let restored = KugouCredential::from_json(&credential.to_json());
        let restored_device = restored.device.expect("persisted device");
        assert_eq!(restored.token, "token");
        assert_eq!(restored.userid, "42");
        assert_eq!(restored_device.guid, "guid");
        assert_eq!(restored_device.dfid, "dfid");
    }

    #[test]
    fn song_candidate_keeps_remote_cover_as_source_metadata() {
        let candidate = kugou_song_candidate(&json!({
            "FileHash": "song-hash",
            "SongName": "No remote artwork",
            "SingerName": "Artist",
            "AlbumName": "Album",
            "Img": "https://imgessl.kugou.com/cover.jpg",
            "Duration": 180,
            "AlbumID": 7,
            "AlbumAudioID": 9
        }))
        .expect("song candidate");

        assert_eq!(
            candidate.source_fields["cover_url"],
            json!("https://imgessl.kugou.com/cover.jpg")
        );
        assert_eq!(candidate.source_fields["album_audio_id"], json!(9));
        assert_eq!(
            candidate.source_fields["album_audio_id_trusted"],
            json!(true)
        );
    }

    #[test]
    fn playback_contract_cloud_audio_id_is_not_a_mix_id() {
        let candidate = kugou_song_candidate(&json!({
            "hash": "song-hash",
            "name": "Cloud song",
            "timelen": 180000,
            "album_id": 7,
            "audio_id": 9,
            "cover": "https://imgessl.kugou.com/cover.jpg",
            "albuminfo": {"name": "Cloud album"},
            "singerinfo": {"name": "Cloud artist"}
        }))
        .expect("cloud playlist item");

        assert_eq!(candidate.source_fields["name"], json!("Cloud song"));
        assert_eq!(candidate.source_fields["artist"], json!("Cloud artist"));
        assert_eq!(candidate.source_fields["album"], json!("Cloud album"));
        assert_eq!(candidate.source_fields["duration_seconds"], json!(180));
        assert_eq!(candidate.source_fields["audio_id"], json!(9));
        assert!(candidate.source_fields.get("album_audio_id").is_none());
    }

    #[test]
    fn playback_contract_uses_only_provenanced_mix_ids_and_signed_v5() {
        let legacy = kugou_trusted_resource_ids(&json!({
            "album_id": 982051,
            "album_audio_id": 582129
        }));
        assert_eq!(legacy.album_id, 0);
        assert_eq!(legacy.album_audio_id, 0);

        let trusted = kugou_song_candidate(&json!({
            "hash": "song-hash",
            "name": "Cloud song",
            "album_id": 7,
            "audio_id": 9,
            "MixSongID": 10
        }))
        .expect("a song row with a hash and name is in candidate scope");
        assert_eq!(trusted.source_fields["audio_id"], json!(9));
        assert_eq!(trusted.source_fields["album_audio_id"], json!(10));
        let ids = kugou_trusted_resource_ids(&trusted.source_fields);
        assert_eq!(ids.album_id, 7);
        assert_eq!(ids.album_audio_id, 10);

        let id_alias = kugou_song_candidate(&json!({
            "hash": "second-song-hash",
            "name": "Second cloud song",
            "ID": 11
        }))
        .expect("ID is a documented MixSongID alias on a song candidate row");
        assert_eq!(id_alias.source_fields["album_audio_id"], json!(11));
        assert_eq!(
            id_alias.source_fields["album_audio_id_trusted"],
            json!(true)
        );
        let auth = kugou_v5_request_auth();
        assert!(auth.add_sign_key);
        assert!(!auth.skip_signature);
    }
}
