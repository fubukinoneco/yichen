//! QQ Music adapter (channel `qq`).
//!
//! Protocol reference: Yincmewy/NetMusicCanNeedQQ (main).
//! Login: ptlogin2 QR -> OAuth authorize -> musicu LoginServer.

use base64::Engine as _;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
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
    LoginSessionKind, NETMUSIC_MODULE_ID, NETMUSIC_QQ_CHANNEL, candidate, now_unix_ms, skipped,
    source_summary,
};

pub const CREDENTIAL_REFERENCE: &str = "external.qq.v1";

struct QqPollGuard<'a> {
    services: &'a ExternalPlatformServices,
    session_id: &'a str,
}

impl Drop for QqPollGuard<'_> {
    fn drop(&mut self) {
        self.services.finish_login_poll(self.session_id);
    }
}

const APPID: &str = "716027609";
const THIRD_APPID: &str = "100497308";
const REDIRECT_URI: &str =
    "https://y.qq.com/portal/wx_redirect.html?login_type=1&surl=https://y.qq.com/";
const QR_SHOW_URL: &str = "https://ssl.ptlogin2.qq.com/ptqrshow";
const QR_LOGIN_URL: &str = "https://ssl.ptlogin2.qq.com/ptqrlogin";
const CHECK_SIG_URL: &str = "https://ssl.ptlogin2.graph.qq.com/check_sig";
const AUTHORIZE_URL: &str = "https://graph.qq.com/oauth2.0/authorize";
const MUSICU_URL: &str = "https://u6.y.qq.com/cgi-bin/musicu.fcg";
const WECHAT_APPID: &str = "wx48db31d50e334801";
const WECHAT_QR_CONNECT_URL: &str = "https://open.weixin.qq.com/connect/qrconnect";
const WECHAT_QR_IMAGE_URL: &str = "https://open.weixin.qq.com/connect/qrcode";
const WECHAT_QR_POLL_URL: &str = "https://lp.open.weixin.qq.com/connect/l/qrconnect";
const WECHAT_REDIRECT_URI: &str =
    "https://y.qq.com/portal/wx_redirect.html?login_type=2&surl=https://y.qq.com/";
const PTLOGIN_REFERER: &str = "https://xui.ptlogin2.qq.com/";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:109.0) \
                          Gecko/20100101 Firefox/115.0";
const QQ_CONNECT_USER_AGENT: &str = "QQMusic 14090008(android 10)";

#[derive(Clone, Copy)]
struct QqConnectEndpoints<'a> {
    check_sig: &'a str,
    authorize: &'a str,
    musicu: &'a str,
}

const QQ_CONNECT_ENDPOINTS: QqConnectEndpoints<'static> = QqConnectEndpoints {
    check_sig: CHECK_SIG_URL,
    authorize: AUTHORIZE_URL,
    musicu: MUSICU_URL,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QqLoginFailureCause {
    CallbackParse,
    CheckSigTransport,
    CheckSigStatus,
    CheckSigCookie,
    AuthorizeTransport,
    AuthorizeStatus,
    AuthorizeLocation,
    LoginServerTransport,
    LoginServerCode,
    CredentialShape,
}

impl QqLoginFailureCause {
    const fn cause_code(self) -> &'static str {
        match self {
            Self::CallbackParse => "external_platform.qq_login.callback_parse",
            Self::CheckSigTransport => "external_platform.qq_login.check_sig_transport",
            Self::CheckSigStatus => "external_platform.qq_login.check_sig_status",
            Self::CheckSigCookie => "external_platform.qq_login.check_sig_cookie",
            Self::AuthorizeTransport => "external_platform.qq_login.authorize_transport",
            Self::AuthorizeStatus => "external_platform.qq_login.authorize_status",
            Self::AuthorizeLocation => "external_platform.qq_login.authorize_location",
            Self::LoginServerTransport => "external_platform.qq_login.login_server_transport",
            Self::LoginServerCode => "external_platform.qq_login.login_server_code",
            Self::CredentialShape => "external_platform.qq_login.credential_shape",
        }
    }
}

fn qq_login_failure(cause: QqLoginFailureCause, message: &'static str) -> ExternalPlatformError {
    ExternalPlatformError::new("external_platform.qq_login_failed", message)
        .with_cause_code(cause.cause_code())
}

pub(super) fn qq_stream_request_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".to_owned(), USER_AGENT.to_owned()),
        ("Referer".to_owned(), "https://y.qq.com/".to_owned()),
        ("Origin".to_owned(), "https://y.qq.com".to_owned()),
        ("Accept".to_owned(), "*/*".to_owned()),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QqAudioQuality {
    code: &'static str,
    extension: &'static str,
    mime_type: &'static str,
}

const QUALITY_CANDIDATES: &[QqAudioQuality] = &[
    QqAudioQuality {
        code: "F000",
        extension: "flac",
        mime_type: "audio/flac",
    },
    QqAudioQuality {
        code: "M800",
        extension: "mp3",
        mime_type: "audio/mpeg",
    },
    QqAudioQuality {
        code: "M500",
        extension: "mp3",
        mime_type: "audio/mpeg",
    },
    QqAudioQuality {
        code: "C600",
        extension: "m4a",
        mime_type: "audio/mp4",
    },
    QqAudioQuality {
        code: "C400",
        extension: "m4a",
        mime_type: "audio/mp4",
    },
    QqAudioQuality {
        code: "C200",
        extension: "m4a",
        mime_type: "audio/mp4",
    },
    // QQ's preview stream must remain the final fallback so it cannot mask a
    // full AAC stream that the current account is allowed to play.
    QqAudioQuality {
        code: "RS02",
        extension: "mp3",
        mime_type: "audio/mpeg",
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct QqPreparedAudioStream {
    stream_url: String,
    mime_type: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct QqCredential {
    pub login_type: i64,
    pub openid: String,
    pub access_token: String,
    pub musicid: String,
    pub str_musicid: String,
    pub musickey: String,
    pub expired_at: i64,
    pub key_expires_in: i64,
    pub music_key_create_time: i64,
    pub refresh_key: String,
    pub refresh_token: String,
    pub unionid: String,
    pub encrypt_uin: String,
    pub account_name: Option<String>,
}

impl QqCredential {
    fn from_json(value: &Value) -> Self {
        let musickey = json_str(value, &["musickey"]).unwrap_or_default();
        let login_type = json_i64(value, &["login_type"])
            .or_else(|| json_i64(value, &["loginType"]))
            .unwrap_or_else(|| if musickey.starts_with("W_X") { 1 } else { 2 });
        Self {
            login_type,
            openid: json_str(value, &["openid"]).unwrap_or_default(),
            access_token: json_str(value, &["access_token"]).unwrap_or_default(),
            musicid: json_str(value, &["musicid"]).unwrap_or_default(),
            str_musicid: json_str(value, &["str_musicid"]).unwrap_or_default(),
            musickey,
            expired_at: json_i64(value, &["expired_at"]).unwrap_or(0),
            key_expires_in: json_i64(value, &["key_expires_in"]).unwrap_or(0),
            music_key_create_time: json_i64(value, &["music_key_create_time"]).unwrap_or(0),
            refresh_key: json_str(value, &["refresh_key"]).unwrap_or_default(),
            refresh_token: json_str(value, &["refresh_token"]).unwrap_or_default(),
            unionid: json_str(value, &["unionid"]).unwrap_or_default(),
            encrypt_uin: json_str(value, &["encrypt_uin"]).unwrap_or_default(),
            account_name: json_str(value, &["account_name"]),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "login_type": self.login_type,
            "openid": self.openid,
            "access_token": self.access_token,
            "musicid": self.musicid,
            "str_musicid": self.str_musicid,
            "musickey": self.musickey,
            "expired_at": self.expired_at,
            "key_expires_in": self.key_expires_in,
            "music_key_create_time": self.music_key_create_time,
            "refresh_key": self.refresh_key,
            "refresh_token": self.refresh_token,
            "unionid": self.unionid,
            "encrypt_uin": self.encrypt_uin,
            "account_name": self.account_name,
        })
    }

    fn cookie_string(&self) -> String {
        if self.musicid.is_empty() || self.musickey.is_empty() {
            String::new()
        } else {
            let uin = if self.str_musicid.is_empty() {
                &self.musicid
            } else {
                &self.str_musicid
            };
            format!(
                "uin={uin}; qqmusic_uin={uin}; qm_keyst={}; qqmusic_key={}",
                self.musickey, self.musickey
            )
        }
    }

    fn is_expired(&self) -> bool {
        self.key_expires_in > 0
            && self.music_key_create_time > 0
            && now_unix_secs() as i64 >= self.music_key_create_time + self.key_expires_in - 300
    }

    fn has_identity(&self) -> bool {
        !self.musicid.is_empty() && !self.musickey.is_empty()
    }

    fn has_refresh_material(&self) -> bool {
        !self.refresh_key.is_empty() && !self.refresh_token.is_empty()
    }
}

fn qq_playback_uin(credential: &QqCredential) -> &str {
    if credential.str_musicid.trim().is_empty() {
        credential.musicid.trim()
    } else {
        credential.str_musicid.trim()
    }
}

fn qq_audio_filename(quality: QqAudioQuality, song_mid: &str, media_mid: Option<&str>) -> String {
    match media_mid.filter(|value| !value.trim().is_empty()) {
        Some(media_mid) => format!("{}{media_mid}.{}", quality.code, quality.extension),
        None => format!("{}{song_mid}{song_mid}.{}", quality.code, quality.extension),
    }
}

fn qq_audio_vkey_request(
    credential: &QqCredential,
    song_mid: &str,
    media_mid: Option<&str>,
    guid: &str,
) -> Value {
    let playback_uin = qq_playback_uin(credential);
    let playback_uin = if playback_uin.is_empty() {
        "0"
    } else {
        playback_uin
    };
    let comm_uin = if credential.musicid.trim().is_empty() {
        playback_uin
    } else {
        credential.musicid.trim()
    };
    let filenames = QUALITY_CANDIDATES
        .iter()
        .copied()
        .map(|quality| json!(qq_audio_filename(quality, song_mid, media_mid)))
        .collect::<Vec<_>>();
    let songmids = QUALITY_CANDIDATES
        .iter()
        .map(|_| json!(song_mid))
        .collect::<Vec<_>>();
    let songtypes = QUALITY_CANDIDATES
        .iter()
        .map(|_| json!(0))
        .collect::<Vec<_>>();
    json!({
        "comm": {
            "uin": comm_uin,
            "format": "json",
            "ct": 24,
            "cv": 0,
        },
        "req_1": {
            "module": "music.vkey.GetVkey",
            "method": "UrlGetVkey",
            "param": {
                "uin": playback_uin,
                "filename": filenames,
                "guid": guid,
                "songmid": songmids,
                "songtype": songtypes,
                "ctx": 0,
            },
        },
    })
}

fn qq_audio_mime_type(value: &str) -> Option<&'static str> {
    let path = value.split(['?', '#']).next().unwrap_or(value);
    let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
    match extension.as_str() {
        "flac" => Some("audio/flac"),
        "m4a" | "mp4" => Some("audio/mp4"),
        "mp3" => Some("audio/mpeg"),
        "oga" | "ogg" | "opus" => Some("audio/ogg"),
        _ => None,
    }
}

fn qq_audio_quality_for_info(info: &Value, index: usize) -> Option<QqAudioQuality> {
    json_str(info, &["filename"])
        .and_then(|filename| {
            QUALITY_CANDIDATES
                .iter()
                .copied()
                .find(|quality| filename.starts_with(quality.code))
        })
        .or_else(|| QUALITY_CANDIDATES.get(index).copied())
}

fn qq_prepare_stream_from_vkey_data(data: &Value) -> Option<QqPreparedAudioStream> {
    let sip = json_array(data, &["sip"])
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find_map(|value| {
            let url = reqwest::Url::parse(value).ok()?;
            matches!(url.scheme(), "http" | "https").then_some(url)
        })
        .or_else(|| reqwest::Url::parse("https://isure.stream.qqmusic.qq.com/").ok())?;
    for (index, info) in json_array(data, &["midurlinfo"])
        .into_iter()
        .flatten()
        .enumerate()
    {
        let Some(purl) = json_str(info, &["purl"]).filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        let Some(url) = reqwest::Url::parse(&purl)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .or_else(|| sip.join(&purl).ok())
        else {
            continue;
        };
        let Some(quality) = qq_audio_quality_for_info(info, index) else {
            continue;
        };
        return Some(QqPreparedAudioStream {
            mime_type: qq_audio_mime_type(url.path()).unwrap_or(quality.mime_type),
            stream_url: url.to_string(),
        });
    }
    None
}

fn qq_vkey_result_codes(data: &Value) -> Vec<i64> {
    json_array(data, &["midurlinfo"])
        .into_iter()
        .flatten()
        .filter_map(|info| json_i64(info, &["result"]))
        .collect()
}

impl ExternalPlatformServices {
    fn qq_load_credential(&self, owner_id: &str) -> ExternalPlatformResult<QqCredential> {
        let reference = super::owner_scoped_credential_reference(CREDENTIAL_REFERENCE, owner_id);
        match self.load_credential(&reference)? {
            Some(payload) => serde_json::from_str::<Value>(&payload)
                .map(|value| QqCredential::from_json(&value))
                .map_err(|_| {
                    ExternalPlatformError::new(
                        "external_platform.credential_invalid",
                        "QQ 音乐凭据格式无效",
                    )
                }),
            None => Ok(QqCredential::default()),
        }
    }

    fn qq_save_credential(
        &self,
        owner_id: &str,
        credential: &QqCredential,
    ) -> ExternalPlatformResult<()> {
        let reference = super::owner_scoped_credential_reference(CREDENTIAL_REFERENCE, owner_id);
        self.save_credential(&reference, &credential.to_json().to_string())
    }

    fn qq_commit_login_credential(
        &self,
        owner_id: &str,
        session_id: &str,
        credential: &QqCredential,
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
            Some(NETMUSIC_QQ_CHANNEL),
            session_id,
        )? {
            return Err(ExternalPlatformError::new(
                "external_platform.login_session_authority_lost",
                "QQ 音乐登录会话已取消或被新会话替代",
            ));
        }
        let reference = super::owner_scoped_credential_reference(CREDENTIAL_REFERENCE, owner_id);
        self.save_credential_unlocked(&reference, &credential.to_json().to_string())
    }

    async fn qq_musicu(&self, body: Value, cookie: Option<&str>) -> ExternalPlatformResult<Value> {
        let url = format!("{MUSICU_URL}?pcachetime={}", now_unix_secs());
        let mut request = self
            .http
            .post(&url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/json, text/plain, */*")
            .header("Content-Type", "application/json;charset=utf-8")
            .header("Referer", "https://y.qq.com/")
            .json(&body);
        if let Some(cookie) = cookie {
            if !cookie.is_empty() {
                request = request.header("Cookie", cookie);
            }
        }
        let response = request.send().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.qq_network", error.to_string())
        })?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.qq_network", error.to_string())
        })?;
        if !status.is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_http_error",
                format!("QQ 音乐接口返回 HTTP {status}"),
            ));
        }
        serde_json::from_slice(&bytes).map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.qq_response_invalid",
                "QQ 音乐接口响应无法解析",
            )
        })
    }

    pub(crate) async fn qq_login_status(
        &self,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStatusResult> {
        let mut credential = self.qq_load_credential(owner_id)?;
        if credential.has_identity() && credential.is_expired() && credential.has_refresh_material()
        {
            // Status must describe the credential that will actually be used,
            // not a stale key that merely exists in the secret store. A failed
            // refresh remains a logged-out/expired state rather than claiming
            // that the channel is usable.
            let _ = self.qq_refresh_credential(owner_id).await;
            credential = self.qq_load_credential(owner_id)?;
        }
        let logged_in = credential.has_identity() && !credential.is_expired();
        Ok(ExternalIndexV2LoginStatusResult {
            logged_in,
            account_name: credential.account_name.or_else(|| {
                if credential.musicid.is_empty() {
                    None
                } else {
                    Some(format!("QQ 音乐用户 {}", credential.musicid))
                }
            }),
            expires_at_unix_ms: if credential.key_expires_in > 0
                && credential.music_key_create_time > 0
            {
                Some(
                    ((credential.music_key_create_time + credential.key_expires_in) as u64)
                        .saturating_mul(1000),
                )
            } else {
                None
            },
        })
    }

    pub(crate) async fn qq_login_start(
        &self,
        owner_id: &str,
        login_method: Option<&str>,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStartResult> {
        match login_method.unwrap_or("qr") {
            "qr" | "qr_qq" => self.qq_connect_login_start(owner_id).await,
            "qr_wechat" => self.qq_wechat_login_start(owner_id).await,
            _ => Err(ExternalPlatformError::new(
                "external_platform.login_method_unsupported",
                "QQ 音乐仅支持手机 QQ 或微信扫码登录",
            )),
        }
    }

    async fn qq_connect_login_start(
        &self,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStartResult> {
        let cache_buster = rand::random::<f64>().to_string();
        let response = self
            .http
            .get(QR_SHOW_URL)
            .query(&[
                ("appid", APPID),
                ("e", "2"),
                ("l", "M"),
                ("s", "3"),
                ("d", "72"),
                ("v", "4"),
                ("t", cache_buster.as_str()),
                ("daid", "383"),
                ("pt_3rd_aid", THIRD_APPID),
            ])
            .header("User-Agent", USER_AGENT)
            .header("Referer", PTLOGIN_REFERER)
            .header(
                "Accept",
                "image/avif,image/webp,image/png,image/*,*/*;q=0.8",
            )
            .send()
            .await
            .map_err(|error| {
                ExternalPlatformError::new("external_platform.qq_network", error.to_string())
            })?;
        if !response.status().is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_http_error",
                format!("QQ 二维码接口返回 HTTP {}", response.status()),
            ));
        }
        let set_cookies = extract_set_cookie_headers(&response);
        let qrsig = cookie_value(&set_cookies, "qrsig").ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.qq_qr_failed",
                "QQ 二维码获取失败（未返回 qrsig）",
            )
        })?;
        let cookie_header = cookie_header(&cookie_pairs(&set_cookies));
        let bytes = response.bytes().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.qq_network", error.to_string())
        })?;
        let expires_at_unix_ms = now_unix_ms() + 300_000;
        let session_id = self.insert_login_session(LoginSession {
            owner_id: owner_id.to_owned(),
            module_id: NETMUSIC_MODULE_ID.to_owned(),
            provider: Some(NETMUSIC_QQ_CHANNEL.to_owned()),
            kind: LoginSessionKind::Qq {
                qrsig,
                cookie_header,
                poll_url: QR_LOGIN_URL.to_owned(),
            },
            expires_at_unix_ms,
        })?;
        Ok(ExternalIndexV2LoginStartResult {
            login_session_id: session_id,
            qr_content: None,
            qr_matrix: Vec::new(),
            qr_image_png_base64: Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
            qr_image_mime_type: Some("image/png".to_owned()),
            expires_at_unix_ms,
        })
    }

    async fn qq_wechat_login_start(
        &self,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStartResult> {
        let response = self
            .http
            .get(WECHAT_QR_CONNECT_URL)
            .query(&[
                ("appid", WECHAT_APPID),
                ("redirect_uri", WECHAT_REDIRECT_URI),
                ("response_type", "code"),
                ("scope", "snsapi_login"),
                ("state", "STATE"),
                (
                    "href",
                    "https://y.qq.com/mediastyle/music_v17/src/css/popup_wechat.css#wechat_redirect",
                ),
            ])
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|error| {
                ExternalPlatformError::new("external_platform.qq_network", error.to_string())
            })?;
        let status = response.status();
        let html = response.text().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.qq_network", error.to_string())
        })?;
        if !status.is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_http_error",
                format!("微信二维码入口返回 HTTP {status}"),
            ));
        }
        let uuid = parse_wechat_qr_uuid(&html).ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.qq_qr_failed",
                "微信登录入口没有返回二维码标识",
            )
        })?;
        let response = self
            .http
            .get(format!("{WECHAT_QR_IMAGE_URL}/{uuid}"))
            .header("User-Agent", USER_AGENT)
            .header("Referer", WECHAT_QR_CONNECT_URL)
            .send()
            .await
            .map_err(|error| {
                ExternalPlatformError::new("external_platform.qq_network", error.to_string())
            })?;
        let status = response.status();
        let declared_mime_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(normalize_qr_image_mime_type);
        let bytes = response.bytes().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.qq_network", error.to_string())
        })?;
        if !status.is_success() || bytes.is_empty() {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_qr_failed",
                format!("微信二维码图片返回 HTTP {status}"),
            ));
        }
        let detected_mime_type = qr_image_mime_type_from_bytes(&bytes).ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.qq_qr_failed",
                "微信登录入口没有返回有效的二维码图片",
            )
        })?;
        if declared_mime_type.is_some_and(|declared| declared != detected_mime_type) {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_qr_failed",
                "微信二维码图片类型与响应内容不一致",
            ));
        }
        let mime_type = detected_mime_type.to_owned();
        let expires_at_unix_ms = now_unix_ms() + 180_000;
        let session_id = self.insert_login_session(LoginSession {
            owner_id: owner_id.to_owned(),
            module_id: NETMUSIC_MODULE_ID.to_owned(),
            provider: Some(NETMUSIC_QQ_CHANNEL.to_owned()),
            kind: LoginSessionKind::QqWechat { uuid },
            expires_at_unix_ms,
        })?;
        Ok(ExternalIndexV2LoginStartResult {
            login_session_id: session_id,
            qr_content: None,
            qr_matrix: Vec::new(),
            qr_image_png_base64: Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
            qr_image_mime_type: Some(mime_type),
            expires_at_unix_ms,
        })
    }

    pub(crate) async fn qq_login_poll(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginPollResult> {
        let session = self
            .peek_login_session(
                owner_id,
                NETMUSIC_MODULE_ID,
                Some(NETMUSIC_QQ_CHANNEL),
                session_id,
            )
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.login_session_expired",
                    "登录会话不存在或已过期",
                )
            })?;
        if let LoginSessionKind::QqWechat { uuid } = session.kind.clone() {
            self.begin_login_poll(session_id)?;
            let _poll_guard = QqPollGuard {
                services: self,
                session_id,
            };
            return self.qq_wechat_login_poll(owner_id, session_id, &uuid).await;
        }
        let LoginSessionKind::Qq {
            qrsig,
            cookie_header,
            poll_url,
        } = session.kind
        else {
            self.remove_login_session(session_id);
            return Err(ExternalPlatformError::new(
                "external_platform.login_session_invalid",
                "登录会话类型不匹配",
            ));
        };
        self.begin_login_poll(session_id)?;
        let _poll_guard = QqPollGuard {
            services: self,
            session_id,
        };
        let ptqrtoken = qq_hash33(&qrsig);
        let ptqrtoken = ptqrtoken.to_string();
        let action = format!("0-0-{}", now_unix_ms());
        let response = self
            .http
            .get(&poll_url)
            .query(&[
                ("u1", "https://graph.qq.com/oauth2.0/login_jump"),
                ("ptqrtoken", ptqrtoken.as_str()),
                ("ptredirect", "0"),
                ("h", "1"),
                ("t", "1"),
                ("g", "1"),
                ("from_ui", "1"),
                ("ptlang", "2052"),
                ("action", action.as_str()),
                ("js_ver", "20102616"),
                ("js_type", "1"),
                ("pt_uistyle", "40"),
                ("aid", APPID),
                ("daid", "383"),
                ("pt_3rd_aid", THIRD_APPID),
                ("has_onekey", "1"),
            ])
            .header("User-Agent", USER_AGENT)
            .header("Referer", PTLOGIN_REFERER)
            .header("Cookie", &cookie_header)
            .send()
            .await
            .map_err(|error| {
                ExternalPlatformError::new("external_platform.qq_network", error.to_string())
            })?;
        let status = response.status();
        let poll_set_cookies = extract_set_cookie_headers(&response);
        let cookie_header = merge_cookie_header(&cookie_header, &poll_set_cookies);
        self.update_qq_login_session_cookies(owner_id, session_id, cookie_header.clone())?;
        let text = response.text().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.qq_network", error.to_string())
        })?;
        if !status.is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_http_error",
                format!("QQ 登录轮询返回 HTTP {status}"),
            ));
        }
        let (code, check_url) = parse_ptui_cb(&text);
        if code.is_empty() {
            return Err(qq_login_failure(
                QqLoginFailureCause::CallbackParse,
                "QQ 登录轮询响应无法解析",
            ));
        }
        match code.as_str() {
            "0" => {
                let ticket = parse_qq_connect_ticket(&check_url).map_err(|_| {
                    qq_login_failure(
                        QqLoginFailureCause::CallbackParse,
                        "QQ 登录回调缺少有效票据",
                    )
                })?;
                let credential = self.qq_complete_login(&ticket.uin, &ticket.ptsigx).await?;
                self.qq_commit_login_credential(owner_id, session_id, &credential)?;
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "success".to_owned(),
                    account_name: credential.account_name,
                    message: Some("登录成功".to_owned()),
                })
            }
            "65" => {
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "expired".to_owned(),
                    account_name: None,
                    message: Some("二维码已过期".to_owned()),
                })
            }
            "67" => Ok(ExternalIndexV2LoginPollResult {
                status: "scanned".to_owned(),
                account_name: None,
                message: Some("已扫码，请确认登录".to_owned()),
            }),
            "68" => {
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "failed".to_owned(),
                    account_name: None,
                    message: Some("本次登录已在 QQ 端终止，请重新获取二维码".to_owned()),
                })
            }
            "66" => Ok(ExternalIndexV2LoginPollResult {
                status: "pending".to_owned(),
                account_name: None,
                message: Some("等待扫码…".to_owned()),
            }),
            _ => {
                self.remove_login_session(session_id);
                Err(ExternalPlatformError::new(
                    "external_platform.qq_login_status_unknown",
                    "QQ 登录返回未识别状态",
                ))
            }
        }
    }

    async fn qq_wechat_login_poll(
        &self,
        owner_id: &str,
        session_id: &str,
        uuid: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginPollResult> {
        let timestamp = now_unix_ms().to_string();
        let response = self
            .http
            .get(WECHAT_QR_POLL_URL)
            .query(&[("uuid", uuid), ("_", timestamp.as_str())])
            .header("User-Agent", USER_AGENT)
            .header("Referer", "https://open.weixin.qq.com/")
            .timeout(std::time::Duration::from_secs(40))
            .send()
            .await
            .map_err(|error| {
                ExternalPlatformError::new("external_platform.qq_network", error.to_string())
            })?;
        let status = response.status();
        let text = response.text().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.qq_network", error.to_string())
        })?;
        if !status.is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_http_error",
                format!("微信登录轮询返回 HTTP {status}"),
            ));
        }
        let (code, auth_code) = parse_wechat_qr_status(&text).ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.qq_login_status_unknown",
                "微信登录状态无法解析",
            )
        })?;
        match code {
            405 => {
                let auth_code = auth_code.filter(|value| !value.is_empty()).ok_or_else(|| {
                    ExternalPlatformError::new(
                        "external_platform.qq_login_failed",
                        "微信确认登录后没有返回授权码",
                    )
                })?;
                let credential = self.qq_wechat_login_server(&auth_code).await?;
                self.qq_commit_login_credential(owner_id, session_id, &credential)?;
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "success".to_owned(),
                    account_name: credential.account_name,
                    message: Some("登录成功".to_owned()),
                })
            }
            408 => Ok(ExternalIndexV2LoginPollResult {
                status: "pending".to_owned(),
                account_name: None,
                message: Some("等待微信扫码…".to_owned()),
            }),
            404 => Ok(ExternalIndexV2LoginPollResult {
                status: "scanned".to_owned(),
                account_name: None,
                message: Some("已扫码，请在微信中确认登录".to_owned()),
            }),
            402 => {
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "expired".to_owned(),
                    account_name: None,
                    message: Some("微信二维码已过期".to_owned()),
                })
            }
            403 => {
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "failed".to_owned(),
                    account_name: None,
                    message: Some("已在微信中拒绝登录".to_owned()),
                })
            }
            _ => {
                self.remove_login_session(session_id);
                Err(ExternalPlatformError::new(
                    "external_platform.qq_login_status_unknown",
                    format!("微信登录返回未识别状态 {code}"),
                ))
            }
        }
    }

    async fn qq_complete_login(
        &self,
        uin: &str,
        ptsigx: &str,
    ) -> ExternalPlatformResult<QqCredential> {
        let client = self.qq_no_redirect_client().map_err(|_| {
            qq_login_failure(
                QqLoginFailureCause::CheckSigTransport,
                "QQ 登录网络客户端初始化失败",
            )
        })?;
        qq_complete_login_request(&client, QQ_CONNECT_ENDPOINTS, uin, ptsigx).await
    }

    fn qq_no_redirect_client(&self) -> ExternalPlatformResult<reqwest::Client> {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(USER_AGENT)
            .build()
            .map_err(|error| {
                ExternalPlatformError::new("external_platform.qq_network", error.to_string())
            })
    }

    async fn qq_wechat_login_server(&self, code: &str) -> ExternalPlatformResult<QqCredential> {
        let body = json!({
            "comm": {
                "ct": "19",
                "cv": "2121",
                "tmeAppID": "qqmusic",
                "tmeLoginType": 1,
                "uin": "0",
            },
            "music.login.LoginServer.Login": {
                "method": "Login",
                "module": "music.login.LoginServer",
                "param": {
                    "code": code,
                    "strAppid": WECHAT_APPID,
                },
            },
        });
        let response = self.qq_musicu(body, None).await?;
        let login = response
            .get("music.login.LoginServer.Login")
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.qq_login_failed",
                    "QQ 音乐微信登录服务未返回登录结果",
                )
            })?;
        let result_code = json_i64(login, &["code"]).unwrap_or(-1);
        if result_code != 0 {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_login_failed",
                format!("QQ 音乐微信登录服务返回错误 {result_code}"),
            ));
        }
        let data = login.get("data").cloned().unwrap_or(Value::Null);
        qq_credential_from_login_data(&data, "", 1)
    }

    async fn qq_refresh_credential(&self, owner_id: &str) -> ExternalPlatformResult<()> {
        let credential = self.qq_load_credential(owner_id)?;
        if !credential.is_expired() {
            return Ok(());
        }
        if !credential.has_refresh_material() {
            return Err(ExternalPlatformError::new(
                "external_platform.auth_required",
                "QQ 音乐登录凭据已过期，请重新登录",
            ));
        }
        let body = json!({
            "comm": {
                "ct": "19",
                "cv": "2121",
                "tmeAppID": "qqmusic",
                "tmeLoginType": credential.login_type,
                "uin": credential.musicid,
            },
            "music.login.LoginServer.Login": {
                "method": "Login",
                "module": "music.login.LoginServer",
                "param": {
                    "refresh_key": credential.refresh_key,
                    "refresh_token": credential.refresh_token,
                    "musickey": credential.musickey,
                    "musicid": credential.musicid,
                },
            },
        });
        let response = self
            .qq_musicu(body, Some(&credential.cookie_string()))
            .await?;
        let login = response
            .get("music.login.LoginServer.Login")
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.qq_refresh_failed",
                    "QQ 音乐凭据刷新服务未返回结果",
                )
            })?;
        let result_code = json_i64(login, &["code"]).unwrap_or(-1);
        if result_code != 0 {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_refresh_failed",
                format!("QQ 音乐凭据刷新返回错误 {result_code}"),
            ));
        }
        let data = login.get("data").cloned().unwrap_or(Value::Null);
        let mut updated =
            qq_credential_from_login_data(&data, &credential.musicid, credential.login_type)
                .map_err(|error| {
                    ExternalPlatformError::new("external_platform.qq_refresh_failed", error.message)
                })?;
        if updated.refresh_key.is_empty() {
            updated.refresh_key = credential.refresh_key;
        }
        if updated.refresh_token.is_empty() {
            updated.refresh_token = credential.refresh_token;
        }
        if updated.openid.is_empty() {
            updated.openid = credential.openid;
        }
        if updated.access_token.is_empty() {
            updated.access_token = credential.access_token;
        }
        if updated.unionid.is_empty() {
            updated.unionid = credential.unionid;
        }
        if updated.account_name.is_none() {
            updated.account_name = credential.account_name;
        }
        self.qq_save_credential(owner_id, &updated)
    }

    pub(crate) async fn qq_search(
        &self,
        query: &str,
    ) -> ExternalPlatformResult<yichen_contracts::ExternalIndexV2SearchResult> {
        let body = json!({
            "comm": {"ct": "19", "cv": "1859", "uin": "0"},
            "req": {
                "method": "DoSearchForQQMusicDesktop",
                "module": "music.search.SearchCgiService",
                "param": {
                    "grp": 1,
                    "num_per_page": 50,
                    "page_num": 1,
                    "query": query,
                    "search_type": 0,
                },
            },
        });
        let response = self.qq_musicu(body, None).await?;
        let list = json_array(&response, &["req", "data", "body", "song", "list"])
            .cloned()
            .unwrap_or_default();
        let mut candidates = Vec::new();
        let mut skipped_items = Vec::new();
        for song in list {
            match qq_song_candidate(&song) {
                Some(candidate) => candidates.push(candidate),
                None => {
                    if let Some(mid) = json_str(&song, &["mid"]) {
                        skipped_items.push(skipped(&mid, "歌曲信息不完整"));
                    }
                }
            }
        }
        Ok(yichen_contracts::ExternalIndexV2SearchResult {
            candidates,
            skipped: skipped_items,
        })
    }

    pub(crate) async fn qq_import_sources(
        &self,
        store: Arc<PostgresExternalCollectionStore>,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2ImportSourcesResult> {
        let credential = self.qq_load_credential(owner_id)?;
        if credential.musickey.is_empty() || credential.musicid.is_empty() {
            return Err(ExternalPlatformError::new(
                "external_platform.auth_required",
                "请先登录 QQ 音乐账号",
            ));
        }
        self.qq_refresh_credential(owner_id).await?;
        let credential = self.qq_load_credential(owner_id)?;
        let cookie = credential.cookie_string();
        let playlists = self.qq_user_playlists(&credential, &cookie).await?;
        let mut candidates = Vec::new();
        let mut summaries = Vec::new();
        let mut skipped_items = Vec::new();
        for playlist in playlists {
            let id = qq_playlist_identity(&playlist).unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            let title = qq_playlist_title(&playlist, &id);
            let expected_track_count = qq_playlist_expected_track_count(&playlist);
            let count = expected_track_count
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or(0);
            let tracks = match self
                .qq_playlist_tracks(&id, &cookie, expected_track_count)
                .await
            {
                Ok(tracks) => tracks,
                Err(error) => {
                    // One playlist failing must not abort the whole refresh.
                    skipped_items.push(skipped(&id, &format!("歌单读取失败: {}", error.message)));
                    continue;
                }
            };
            for track in tracks {
                match qq_song_candidate(&track) {
                    Some(item) => candidates.push(item),
                    None => {
                        if let Some(mid) = json_str(&track, &["mid"]) {
                            skipped_items.push(skipped(&mid, "歌曲信息不完整"));
                        }
                    }
                }
            }
            summaries.push(source_summary("playlist", &id, &title, count));
        }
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

    async fn qq_user_playlists(
        &self,
        credential: &QqCredential,
        cookie: &str,
    ) -> ExternalPlatformResult<Vec<Value>> {
        let body = json!({
            "comm": {"ct": "19", "cv": "2121", "uin": credential.musicid},
            "req_1": {
                "module": "music.musicasset.PlaylistBaseRead",
                "method": "GetPlaylistByUin",
                "param": {"uin": credential.musicid},
            },
        });
        let response = self.qq_musicu(body, Some(cookie)).await?;
        qq_created_playlists_from_response(&response)
    }

    async fn qq_playlist_tracks(
        &self,
        playlist_id: &str,
        cookie: &str,
        fallback_expected_total: Option<usize>,
    ) -> ExternalPlatformResult<Vec<Value>> {
        const PAGE_SIZE: usize = 100;
        const MAX_PAGES: usize = 10_000;

        let mut tracks = Vec::new();
        let mut seen_pages = HashSet::new();
        let mut response_total = None;
        let mut consumed = 0_usize;
        let mut song_begin = 0_usize;

        for _ in 0..MAX_PAGES {
            let body = json!({
                "comm": {"ct": "19", "cv": "2121"},
                "music": {
                    "method": "uniform_get_Dissinfo",
                    "module": "music.srfDissInfo.aiDissInfo",
                    "param": {
                        "disstid": qq_playlist_id_value(playlist_id),
                        "userinfo": 1,
                        "tag": 1,
                        "is_pc": 1,
                        "song_begin": song_begin,
                        "song_num": PAGE_SIZE,
                        "orderlist": 1,
                    },
                },
            });
            let response = self.qq_musicu(body, Some(cookie)).await?;
            let data = response
                .get("music")
                .and_then(|value| value.get("data"))
                .ok_or_else(|| {
                    ExternalPlatformError::new(
                        "external_platform.qq_response_invalid",
                        format!("QQ 音乐歌单 {playlist_id} 歌曲响应缺少 data"),
                    )
                })?;
            let page = json_array(data, &["songlist"])
                .or_else(|| json_array(data, &["songInfoList"]))
                .or_else(|| json_array(data, &["songList"]))
                .ok_or_else(|| {
                    ExternalPlatformError::new(
                        "external_platform.qq_response_invalid",
                        format!("QQ 音乐歌单 {playlist_id} 歌曲响应缺少 songlist"),
                    )
                })?;
            let received = page.len();
            if received > PAGE_SIZE {
                return Err(ExternalPlatformError::new(
                    "external_platform.qq_response_invalid",
                    format!("QQ 音乐歌单 {playlist_id} 单页歌曲数超过请求上限，未执行不完整引入"),
                ));
            }

            if let Some(total) = qq_playlist_track_total(data) {
                if response_total.is_some_and(|previous| previous != total) {
                    return Err(ExternalPlatformError::new(
                        "external_platform.qq_response_invalid",
                        format!("QQ 音乐歌单 {playlist_id} 分页总数发生变化，未执行不完整引入"),
                    ));
                }
                response_total = Some(total);
            }
            if response_total
                .zip(fallback_expected_total)
                .is_some_and(|(response, directory)| response != directory)
            {
                return Err(ExternalPlatformError::new(
                    "external_platform.qq_response_invalid",
                    format!(
                        "QQ 音乐歌单 {playlist_id} 的目录歌曲数与分页总数矛盾，未执行不完整引入"
                    ),
                ));
            }
            let expected_total = response_total.or(fallback_expected_total);

            if !page.is_empty() {
                let page_identity = page.iter().map(qq_track_identity).collect::<Vec<_>>();
                if !seen_pages.insert(page_identity) {
                    return Err(ExternalPlatformError::new(
                        "external_platform.qq_response_invalid",
                        format!("QQ 音乐歌单 {playlist_id} 返回了重复分页，未执行不完整引入"),
                    ));
                }
            }

            consumed = consumed.checked_add(received).ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.qq_response_invalid",
                    format!("QQ 音乐歌单 {playlist_id} 歌曲数量溢出，未执行不完整引入"),
                )
            })?;
            tracks.extend(page.iter().cloned());

            match qq_playlist_page_state(consumed, received, PAGE_SIZE, expected_total) {
                QqPlaylistPageState::Complete => return Ok(tracks),
                QqPlaylistPageState::Continue => {
                    song_begin = song_begin.checked_add(received).ok_or_else(|| {
                        ExternalPlatformError::new(
                            "external_platform.qq_response_invalid",
                            format!("QQ 音乐歌单 {playlist_id} 分页游标溢出，未执行不完整引入"),
                        )
                    })?;
                }
                QqPlaylistPageState::EarlyEnd => {
                    return Err(ExternalPlatformError::new(
                        "external_platform.qq_response_invalid",
                        format!("QQ 音乐歌单 {playlist_id} 分页提前结束，未执行不完整引入"),
                    ));
                }
                QqPlaylistPageState::CountMismatch => {
                    return Err(ExternalPlatformError::new(
                        "external_platform.qq_response_invalid",
                        format!("QQ 音乐歌单 {playlist_id} 分页数量与总数矛盾，未执行不完整引入"),
                    ));
                }
            }
        }

        Err(ExternalPlatformError::new(
            "external_platform.qq_response_invalid",
            format!("QQ 音乐歌单 {playlist_id} 分页超过安全上限，未执行不完整引入"),
        ))
    }

    pub(crate) async fn qq_prepare_audio(
        &self,
        owner_id: &str,
        entry: &ExternalIndexV2Entry,
    ) -> ExternalPlatformResult<ExternalIndexV2LaunchPreparation> {
        self.qq_refresh_credential(owner_id).await?;
        let credential = self.qq_load_credential(owner_id)?;
        let song_mid = entry
            .source_fields
            .get("mid")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| entry.remote_id.clone());
        let cookie = credential.cookie_string();
        let media_mid = entry
            .source_fields
            .get("media_mid")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty());
        let guid = crate::ipc::random_hex(16).map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.random_unavailable",
                "QQ 音乐播放请求无法生成安全设备标识",
            )
        })?;
        let body = qq_audio_vkey_request(&credential, &song_mid, media_mid, &guid);
        let response = self.qq_musicu(body, Some(&cookie)).await?;
        if json_i64(&response, &["req_1", "code"]).unwrap_or(-1) != 0 {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_vkey_unavailable",
                "QQ 音乐播放授权服务未接受当前请求",
            ));
        }
        let data = response
            .get("req_1")
            .and_then(|value| value.get("data"))
            .cloned()
            .unwrap_or(Value::Null);
        let Some(prepared_stream) = qq_prepare_stream_from_vkey_data(&data) else {
            let result_codes = qq_vkey_result_codes(&data);
            let pay_play = json_i64(&entry.source_fields, &["pay_play"]).unwrap_or(0);
            let device_restricted = result_codes.contains(&104_013);
            let permission_denied = result_codes.contains(&104_003);
            return Err(ExternalPlatformError::new(
                if device_restricted {
                    "external_platform.auth_required.qq_vkey_device_restricted"
                } else if permission_denied || pay_play > 0 {
                    "external_platform.auth_required.qq_vkey_permission_denied"
                } else {
                    "external_platform.qq_vkey_unavailable"
                },
                if device_restricted {
                    "当前 QQ 音乐账号或设备暂不允许播放该资源"
                } else if permission_denied || pay_play > 0 {
                    "账号权限不足"
                } else {
                    "QQ 音乐播放授权暂不可用"
                },
            ));
        };
        let lyrics_lrc = self
            .qq_fetch_lyrics(&song_mid, &cookie)
            .await
            .unwrap_or(None);
        Ok(ExternalIndexV2LaunchPreparation::AudioReady {
            entry: Box::new(entry.clone()),
            stream_url: prepared_stream.stream_url,
            mime_type: prepared_stream.mime_type.to_owned(),
            lyrics_lrc,
            lyrics_tlrc: None,
        })
    }

    async fn qq_fetch_lyrics(
        &self,
        song_mid: &str,
        cookie: &str,
    ) -> ExternalPlatformResult<Option<String>> {
        let url = format!(
            "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={song_mid}&format=json"
        );
        let mut request = self
            .http
            .get(&url)
            .header("User-Agent", USER_AGENT)
            .header("Referer", "https://y.qq.com/");
        if !cookie.is_empty() {
            request = request.header("Cookie", cookie);
        }
        let response = request.send().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.qq_network", error.to_string())
        })?;
        let bytes = response.bytes().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.qq_network", error.to_string())
        })?;
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let Some(encoded) = json_str(&body, &["lyric"]) else {
            return Ok(None);
        };
        let decoded = base64_decode(&encoded)?;
        let text = String::from_utf8_lossy(&decoded).into_owned();
        if text.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(text))
    }
}

async fn qq_complete_login_request(
    client: &reqwest::Client,
    endpoints: QqConnectEndpoints<'_>,
    uin: &str,
    ptsigx: &str,
) -> ExternalPlatformResult<QqCredential> {
    let mut check_sig_url = reqwest::Url::parse(endpoints.check_sig).map_err(|_| {
        qq_login_failure(
            QqLoginFailureCause::CheckSigTransport,
            "QQ check_sig 地址无效",
        )
    })?;
    check_sig_url.query_pairs_mut().extend_pairs([
        ("uin", uin),
        ("pttype", "1"),
        ("service", "ptqrlogin"),
        ("nodirect", "0"),
        ("ptsigx", ptsigx),
        ("s_url", "https://graph.qq.com/oauth2.0/login_jump"),
        ("ptlang", "2052"),
        ("ptredirect", "100"),
        ("aid", APPID),
        ("daid", "383"),
        ("j_later", "0"),
        ("low_login_hour", "0"),
        ("regmaster", "0"),
        ("pt_login_type", "3"),
        ("pt_aid", "0"),
        ("pt_aaid", "16"),
        ("pt_light", "0"),
        ("pt_3rd_aid", THIRD_APPID),
    ]);
    let mut authorization_cookies = String::new();
    let mut p_skey = None;
    let mut saw_redirect = false;
    for redirect_count in 0..=5 {
        let mut request = client
            .get(check_sig_url.clone())
            .header("User-Agent", QQ_CONNECT_USER_AGENT)
            .header("Referer", PTLOGIN_REFERER);
        if !authorization_cookies.is_empty() {
            request = request.header("Cookie", &authorization_cookies);
        }
        let response = request.send().await.map_err(|_| {
            qq_login_failure(
                QqLoginFailureCause::CheckSigTransport,
                "QQ check_sig 请求失败",
            )
        })?;
        let status = response.status();
        let set_cookies = extract_set_cookie_headers(&response);
        authorization_cookies = merge_cookie_header(&authorization_cookies, &set_cookies);
        if status.is_success() || status.is_redirection() {
            p_skey = cookie_header_value(&authorization_cookies, "p_skey");
            if p_skey.is_some() {
                break;
            }
        }
        if status.is_redirection() {
            saw_redirect = true;
            if redirect_count == 5 {
                return Err(qq_login_failure(
                    QqLoginFailureCause::CheckSigStatus,
                    "QQ check_sig 跳转次数超出限制",
                ));
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| check_sig_url.join(value).ok())
                .filter(|next| qq_check_sig_redirect_allowed(&check_sig_url, next))
                .ok_or_else(|| {
                    qq_login_failure(
                        QqLoginFailureCause::CheckSigStatus,
                        "QQ check_sig 返回了不受信任的跳转",
                    )
                })?;
            check_sig_url = location;
            continue;
        }
        if !saw_redirect || !status.is_success() {
            return Err(qq_login_failure(
                QqLoginFailureCause::CheckSigStatus,
                "QQ check_sig 返回了不可用响应",
            ));
        }
        break;
    }
    let p_skey = p_skey.ok_or_else(|| {
        qq_login_failure(
            QqLoginFailureCause::CheckSigCookie,
            "QQ check_sig 未建立完整登录会话",
        )
    })?;
    let auth_code =
        qq_authorize_request(client, endpoints.authorize, &authorization_cookies, &p_skey).await?;
    qq_login_server_request(client, endpoints.musicu, uin, &auth_code).await
}

fn qq_check_sig_redirect_allowed(current: &reqwest::Url, next: &reqwest::Url) -> bool {
    if current.scheme() == "http"
        && current
            .host_str()
            .is_some_and(|host| host == "127.0.0.1" || host == "localhost")
    {
        return next.scheme() == "http"
            && next.host_str() == current.host_str()
            && next.port_or_known_default() == current.port_or_known_default();
    }
    next.scheme() == "https"
        && next
            .host_str()
            .is_some_and(|host| host == "qq.com" || host.ends_with(".qq.com"))
}

async fn qq_authorize_request(
    client: &reqwest::Client,
    endpoint: &str,
    cookies: &str,
    p_skey: &str,
) -> ExternalPlatformResult<String> {
    let g_tk = qq_hash33(p_skey);
    let form = qq_authorize_form(g_tk, now_unix_ms(), &super::random_session_id());
    let response = client
        .post(endpoint)
        .header("User-Agent", QQ_CONNECT_USER_AGENT)
        .header("Cookie", cookies)
        .form(&form)
        .send()
        .await
        .map_err(|_| {
            qq_login_failure(
                QqLoginFailureCause::AuthorizeTransport,
                "QQ OAuth authorize 请求失败",
            )
        })?;
    if !response.status().is_redirection() {
        return Err(qq_login_failure(
            QqLoginFailureCause::AuthorizeStatus,
            "QQ OAuth authorize 返回了非跳转响应",
        ));
    }
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            qq_login_failure(
                QqLoginFailureCause::AuthorizeLocation,
                "QQ OAuth authorize 未返回有效跳转",
            )
        })?;
    parse_code_from_url(location).ok_or_else(|| {
        qq_login_failure(
            QqLoginFailureCause::AuthorizeLocation,
            "QQ OAuth authorize 跳转缺少授权结果",
        )
    })
}

async fn qq_login_server_request(
    client: &reqwest::Client,
    endpoint: &str,
    uin: &str,
    code: &str,
) -> ExternalPlatformResult<QqCredential> {
    let body = json!({
        "comm": {
            "ct": "19",
            "cv": "2121",
            "tmeAppID": "qqmusic",
            "tmeLoginType": 2,
            "uin": uin,
        },
        "QQConnectLogin.LoginServer.QQLogin": {
            "method": "QQLogin",
            "module": "QQConnectLogin.LoginServer",
            "param": {
                "code": code,
            },
        },
    });
    let response = client
        .post(endpoint)
        .query(&[("pcachetime", now_unix_secs().to_string())])
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json, text/plain, */*")
        .header("Content-Type", "application/json;charset=utf-8")
        .header("Referer", "https://y.qq.com/")
        .json(&body)
        .send()
        .await
        .map_err(|_| {
            qq_login_failure(
                QqLoginFailureCause::LoginServerTransport,
                "QQ LoginServer 请求失败",
            )
        })?;
    if !response.status().is_success() {
        return Err(qq_login_failure(
            QqLoginFailureCause::LoginServerTransport,
            "QQ LoginServer 返回了不可用响应",
        ));
    }
    let response: Value = response.json().await.map_err(|_| {
        qq_login_failure(
            QqLoginFailureCause::LoginServerTransport,
            "QQ LoginServer 响应无法解析",
        )
    })?;
    let login = response
        .get("QQConnectLogin.LoginServer.QQLogin")
        .ok_or_else(|| {
            qq_login_failure(
                QqLoginFailureCause::LoginServerCode,
                "QQ LoginServer 未返回登录结果",
            )
        })?;
    if json_i64(login, &["code"]).unwrap_or(-1) != 0 {
        return Err(qq_login_failure(
            QqLoginFailureCause::LoginServerCode,
            "QQ LoginServer 拒绝登录",
        ));
    }
    let data = login.get("data").cloned().unwrap_or(Value::Null);
    qq_credential_from_login_data(&data, uin, 2).map_err(|_| {
        qq_login_failure(
            QqLoginFailureCause::CredentialShape,
            "QQ LoginServer 凭据结构不完整",
        )
    })
}

fn cookie_header_value(cookie_header: &str, name: &str) -> Option<String> {
    cookie_header.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        if key.trim().eq_ignore_ascii_case(name) && !value.trim().is_empty() {
            Some(value.trim().to_owned())
        } else {
            None
        }
    })
}

fn qq_playlist_id_value(playlist_id: &str) -> Value {
    playlist_id
        .parse::<i64>()
        .map(Value::from)
        .unwrap_or_else(|_| Value::String(playlist_id.to_owned()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QqPlaylistPageState {
    Continue,
    Complete,
    EarlyEnd,
    CountMismatch,
}

fn qq_playlist_page_state(
    consumed: usize,
    received: usize,
    page_size: usize,
    expected_total: Option<usize>,
) -> QqPlaylistPageState {
    match expected_total {
        Some(total) if consumed > total => QqPlaylistPageState::CountMismatch,
        Some(total) if consumed == total => QqPlaylistPageState::Complete,
        Some(_) if received < page_size => QqPlaylistPageState::EarlyEnd,
        Some(_) => QqPlaylistPageState::Continue,
        None if received < page_size => QqPlaylistPageState::Complete,
        None => QqPlaylistPageState::Continue,
    }
}

fn qq_playlist_track_total(data: &Value) -> Option<usize> {
    json_i64(data, &["dirinfo", "songnum"])
        .or_else(|| json_i64(data, &["dirinfo", "song_count"]))
        .or_else(|| json_i64(data, &["dirinfo", "songcnt"]))
        .or_else(|| json_i64(data, &["total_song_num"]))
        .or_else(|| json_i64(data, &["totalNum"]))
        .or_else(|| json_i64(data, &["total_num"]))
        .or_else(|| json_i64(data, &["totalCount"]))
        .or_else(|| json_i64(data, &["total"]))
        .or_else(|| json_i64(data, &["songnum"]))
        .or_else(|| json_i64(data, &["song_count"]))
        .or_else(|| json_i64(data, &["songcnt"]))
        .filter(|value| *value >= 0)
        .and_then(|value| usize::try_from(value).ok())
}

fn qq_track_identity(track: &Value) -> String {
    json_str(track, &["mid"])
        .or_else(|| json_str(track, &["songmid"]))
        .or_else(|| json_str(track, &["id"]))
        .unwrap_or_else(|| track.to_string())
}

fn qq_hash33(value: &str) -> i64 {
    let mut hash: i64 = 0;
    for ch in value.chars() {
        hash += (hash << 5) + i64::from(ch as u32);
        hash &= 0x7FFF_FFFF;
    }
    hash
}

fn normalize_qr_image_mime_type(value: &str) -> Option<&'static str> {
    match value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        _ => None,
    }
}

fn qr_image_mime_type_from_bytes(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else {
        None
    }
}

fn parse_wechat_qr_uuid(html: &str) -> Option<String> {
    const MARKER: &str = "uuid=";
    let value = html.split_once(MARKER)?.1;
    let uuid = value
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        .take(256)
        .collect::<String>();
    (!uuid.is_empty()).then_some(uuid)
}

fn parse_wechat_qr_status(text: &str) -> Option<(i64, Option<String>)> {
    const ERROR_MARKER: &str = "window.wx_errcode=";
    const CODE_MARKER: &str = "window.wx_code='";
    let error_value = text.split_once(ERROR_MARKER)?.1;
    let error_digits = error_value
        .chars()
        .take_while(char::is_ascii_digit)
        .take(8)
        .collect::<String>();
    let status = error_digits.parse::<i64>().ok()?;
    let auth_code = text.split_once(CODE_MARKER).and_then(|(_, value)| {
        let code = value
            .chars()
            .take_while(|ch| *ch != '\'')
            .take(4096)
            .collect::<String>();
        (code.is_ascii() && value.as_bytes().get(code.len()) == Some(&b'\'')).then_some(code)
    });
    Some((status, auth_code))
}

fn qq_created_playlists_from_response(response: &Value) -> ExternalPlatformResult<Vec<Value>> {
    let result = response.get("req_1").ok_or_else(|| {
        ExternalPlatformError::new(
            "external_platform.qq_response_invalid",
            "QQ 音乐歌单响应缺少 req_1",
        )
    })?;
    let code = json_i64(result, &["code"]).unwrap_or(-1);
    if code != 0 {
        return Err(ExternalPlatformError::new(
            "external_platform.qq_response_invalid",
            format!("QQ 音乐歌单服务返回错误 {code}"),
        ));
    }
    let data = result.get("data").ok_or_else(|| {
        ExternalPlatformError::new(
            "external_platform.qq_response_invalid",
            "QQ 音乐歌单响应缺少 data",
        )
    })?;
    let finished = json_bool(data, &["bFinish"]).ok_or_else(|| {
        ExternalPlatformError::new(
            "external_platform.qq_response_invalid",
            "QQ 音乐歌单响应缺少 bFinish",
        )
    })?;
    if !finished {
        return Err(ExternalPlatformError::new(
            "external_platform.qq_response_invalid",
            "QQ 音乐歌单服务尚未返回完整结果，未执行不完整引入",
        ));
    }
    let playlists = json_array(data, &["v_playlist"]).ok_or_else(|| {
        ExternalPlatformError::new(
            "external_platform.qq_response_invalid",
            "QQ 音乐歌单响应缺少 v_playlist",
        )
    })?;
    let total = json_i64(data, &["total"])
        .filter(|value| *value >= 0)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.qq_response_invalid",
                "QQ 音乐歌单响应缺少有效 total",
            )
        })?;
    if playlists.len() != total {
        return Err(ExternalPlatformError::new(
            "external_platform.qq_response_invalid",
            format!(
                "QQ 音乐歌单数量与总数不一致（收到 {}，应为 {total}），未执行不完整引入",
                playlists.len()
            ),
        ));
    }
    let mut seen = HashSet::new();
    for playlist in playlists {
        let identity = qq_playlist_identity(playlist).ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.qq_response_invalid",
                "QQ 音乐歌单条目缺少有效 ID，未执行不完整引入",
            )
        })?;
        if !seen.insert(identity) {
            return Err(ExternalPlatformError::new(
                "external_platform.qq_response_invalid",
                "QQ 音乐歌单响应包含重复 ID，未执行不完整引入",
            ));
        }
    }
    Ok(playlists.clone())
}

fn qq_playlist_identity(playlist: &Value) -> Option<String> {
    json_str(playlist, &["dissid"])
        .or_else(|| json_str(playlist, &["tid"]))
        .or_else(|| json_str(playlist, &["id"]))
        .or_else(|| json_str(playlist, &["dirid"]))
}

fn qq_playlist_title(playlist: &Value, id: &str) -> String {
    json_str(playlist, &["dissname"])
        .or_else(|| json_str(playlist, &["name"]))
        .or_else(|| json_str(playlist, &["title"]))
        .unwrap_or_else(|| format!("QQ 歌单 {id}"))
}

fn qq_playlist_expected_track_count(playlist: &Value) -> Option<usize> {
    json_i64(playlist, &["songcnt"])
        .or_else(|| json_i64(playlist, &["song_count"]))
        .or_else(|| json_i64(playlist, &["song_cnt"]))
        .or_else(|| json_i64(playlist, &["songnum"]))
        .or_else(|| json_i64(playlist, &["songNum"]))
        .filter(|value| *value >= 0)
        .and_then(|value| usize::try_from(value).ok())
}

fn qq_credential_from_login_data(
    data: &Value,
    fallback_musicid: &str,
    fallback_login_type: i64,
) -> ExternalPlatformResult<QqCredential> {
    let musickey = json_str(data, &["musickey"]).ok_or_else(|| {
        ExternalPlatformError::new(
            "external_platform.qq_login_failed",
            "QQ 音乐登录服务未返回登录密钥",
        )
    })?;
    let mut musicid = json_str(data, &["musicid"])
        .or_else(|| json_str(data, &["str_musicid"]))
        .unwrap_or_else(|| fallback_musicid.to_owned());
    if musicid == "0" {
        musicid.clear();
    }
    if musicid.is_empty() {
        return Err(ExternalPlatformError::new(
            "external_platform.qq_login_failed",
            "QQ 音乐登录服务未返回账号标识",
        ));
    }
    let str_musicid = json_str(data, &["str_musicid"]).unwrap_or_else(|| musicid.clone());
    let login_type = json_i64(data, &["loginType"])
        .or_else(|| json_i64(data, &["login_type"]))
        .unwrap_or_else(|| {
            if fallback_login_type > 0 {
                fallback_login_type
            } else if musickey.starts_with("W_X") {
                1
            } else {
                2
            }
        });
    Ok(QqCredential {
        login_type,
        openid: json_str(data, &["openid"]).unwrap_or_default(),
        access_token: json_str(data, &["access_token"]).unwrap_or_default(),
        musicid,
        str_musicid,
        musickey,
        expired_at: json_i64(data, &["expired_at"]).unwrap_or(0),
        key_expires_in: json_i64(data, &["keyExpiresIn"])
            .or_else(|| json_i64(data, &["key_expires_in"]))
            .unwrap_or(0),
        music_key_create_time: json_i64(data, &["musickeyCreateTime"])
            .or_else(|| json_i64(data, &["music_key_create_time"]))
            .unwrap_or_else(|| now_unix_secs() as i64),
        refresh_key: json_str(data, &["refresh_key"]).unwrap_or_default(),
        refresh_token: json_str(data, &["refresh_token"]).unwrap_or_default(),
        unionid: json_str(data, &["unionid"]).unwrap_or_default(),
        encrypt_uin: json_str(data, &["encryptUin"])
            .or_else(|| json_str(data, &["encrypt_uin"]))
            .unwrap_or_default(),
        account_name: json_str(data, &["nickname"])
            .or_else(|| json_str(data, &["nick"]))
            .or_else(|| json_str(data, &["account_name"])),
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct QqConnectTicket {
    uin: String,
    ptsigx: String,
}

fn parse_qq_connect_ticket(check_url: &str) -> Result<QqConnectTicket, &'static str> {
    let url = reqwest::Url::parse(check_url).map_err(|_| "QQ 登录回调地址无效")?;
    if url.scheme() != "https" {
        return Err("QQ 登录回调地址不是 HTTPS");
    }
    let mut uin = None;
    let mut ptsigx = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "uin" if !value.is_empty() => uin = Some(value.into_owned()),
            "ptsigx" if !value.is_empty() => ptsigx = Some(value.into_owned()),
            _ => {}
        }
    }
    let uin = uin.ok_or("QQ 登录回调缺少 uin")?;
    if uin.len() > 32 || !uin.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("QQ 登录回调中的 uin 无效");
    }
    let ptsigx = ptsigx.ok_or("QQ 登录回调缺少 ptsigx")?;
    if ptsigx.len() > 2048 || !ptsigx.is_ascii() {
        return Err("QQ 登录回调中的 ptsigx 无效");
    }
    Ok(QqConnectTicket { uin, ptsigx })
}

fn qq_authorize_form(
    g_tk: i64,
    auth_time_unix_ms: u64,
    ui_seed: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("response_type", "code".to_owned()),
        ("client_id", THIRD_APPID.to_owned()),
        ("redirect_uri", REDIRECT_URI.to_owned()),
        ("scope", "get_user_info,get_app_friends".to_owned()),
        ("state", "state".to_owned()),
        ("switch", String::new()),
        ("from_ptlogin", "1".to_owned()),
        ("src", "1".to_owned()),
        ("update_auth", "1".to_owned()),
        ("openapi", "1010_1030".to_owned()),
        ("g_tk", g_tk.to_string()),
        ("auth_time", auth_time_unix_ms.to_string()),
        ("ui", qq_authorize_ui(ui_seed)),
    ]
}

fn qq_authorize_ui(seed: &str) -> String {
    let hex = seed
        .bytes()
        .filter(|byte| byte.is_ascii_hexdigit())
        .take(32)
        .map(char::from)
        .collect::<String>()
        .to_ascii_uppercase();
    if hex.len() != 32 {
        return seed.to_ascii_uppercase();
    }
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn parse_ptui_cb(text: &str) -> (String, String) {
    let Some(start) = text.find("ptuiCB('") else {
        return (String::new(), String::new());
    };
    let rest = &text[start + "ptuiCB('".len()..];
    // Response shape: ptuiCB('code','arg1','check_url','arg3','message','nick')
    // Splitting on quotes yields: [code, sep, arg1, sep, check_url, ...]
    let parts = rest.split('\'').collect::<Vec<_>>();
    let code = parts
        .first()
        .map(|part| part.trim().to_owned())
        .unwrap_or_default();
    let check_url = parts
        .get(4)
        .map(|part| part.trim().to_owned())
        .unwrap_or_default();
    (code, check_url)
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::{
        QUALITY_CANDIDATES, QqConnectEndpoints, QqCredential, QqLoginFailureCause,
        QqPlaylistPageState, normalize_qr_image_mime_type, now_unix_secs, parse_ptui_cb,
        parse_qq_connect_ticket, parse_wechat_qr_status, parse_wechat_qr_uuid, qq_audio_filename,
        qq_audio_vkey_request, qq_authorize_form, qq_check_sig_redirect_allowed,
        qq_complete_login_request, qq_created_playlists_from_response,
        qq_credential_from_login_data, qq_login_failure, qq_playlist_expected_track_count,
        qq_playlist_id_value, qq_playlist_identity, qq_playlist_page_state, qq_playlist_title,
        qq_playlist_track_total, qq_prepare_stream_from_vkey_data, qq_song_candidate,
        qq_vkey_result_codes, qr_image_mime_type_from_bytes,
    };
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    #[derive(Clone)]
    struct MockHttpResponse {
        status: &'static str,
        headers: Vec<(&'static str, &'static str)>,
        body: &'static str,
    }

    fn read_mock_request(stream: &mut TcpStream) -> String {
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("set request timeout");
        let mut bytes = Vec::new();
        loop {
            let mut chunk = [0_u8; 4096];
            let read = stream.read(&mut chunk).expect("read mock request");
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
            let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let header_text = String::from_utf8_lossy(&bytes[..header_end]);
            let content_length = header_text
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if bytes.len() >= header_end + 4 + content_length {
                break;
            }
        }
        String::from_utf8(bytes).expect("UTF-8 mock request")
    }

    fn spawn_mock_server(
        responses: Vec<MockHttpResponse>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind QQ login mock server");
        let address = listener.local_addr().expect("QQ login mock address");
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().expect("accept QQ login request");
                requests.push(read_mock_request(&mut stream));
                let mut head = format!(
                    "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    response.status,
                    response.body.len()
                );
                for (name, value) in response.headers {
                    head.push_str(name);
                    head.push_str(": ");
                    head.push_str(value);
                    head.push_str("\r\n");
                }
                head.push_str("\r\n");
                stream.write_all(head.as_bytes()).expect("write mock head");
                stream
                    .write_all(response.body.as_bytes())
                    .expect("write mock body");
            }
            requests
        });
        (format!("http://{address}"), server)
    }

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("QQ login test client")
    }

    fn closed_local_endpoint(path: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind closed endpoint");
        let address = listener.local_addr().expect("closed endpoint address");
        drop(listener);
        format!("http://{address}/{path}")
    }

    fn qq_chain_error(
        check_sig: &str,
        authorize: &str,
        musicu: &str,
    ) -> super::ExternalPlatformError {
        tauri::async_runtime::block_on(qq_complete_login_request(
            &test_client(),
            QqConnectEndpoints {
                check_sig,
                authorize,
                musicu,
            },
            "123456",
            "callback-ticket",
        ))
        .expect_err("mocked QQ login failure")
    }

    fn check_sig_success() -> MockHttpResponse {
        MockHttpResponse {
            status: "302 Found",
            headers: vec![
                ("Location", "/login_jump"),
                ("Set-Cookie", "p_skey=pskey-value; Path=/; HttpOnly"),
                ("Set-Cookie", "pt4_token=oauth-cookie; Path=/; HttpOnly"),
            ],
            body: "",
        }
    }

    fn check_sig_redirect_without_p_skey() -> MockHttpResponse {
        MockHttpResponse {
            status: "302 Found",
            headers: vec![
                ("Location", "/login_jump"),
                (
                    "Set-Cookie",
                    "pt_login_uin=redirect-cookie; Path=/; HttpOnly",
                ),
            ],
            body: "",
        }
    }

    fn check_sig_landing_success() -> MockHttpResponse {
        MockHttpResponse {
            status: "200 OK",
            headers: vec![
                ("Set-Cookie", "p_skey=pskey-value; Path=/; HttpOnly"),
                ("Set-Cookie", "pt4_token=oauth-cookie; Path=/; HttpOnly"),
            ],
            body: "login jump complete",
        }
    }

    fn authorize_success() -> MockHttpResponse {
        MockHttpResponse {
            status: "302 Found",
            headers: vec![(
                "Location",
                "https://callback.invalid/complete?code=authorization-code&state=test",
            )],
            body: "",
        }
    }

    fn login_server_success() -> MockHttpResponse {
        MockHttpResponse {
            status: "200 OK",
            headers: vec![("Content-Type", "application/json")],
            body: r#"{"QQConnectLogin.LoginServer.QQLogin":{"code":0,"data":{"musickey":"music-key","musicid":"123456","str_musicid":"123456","nickname":"QQ test"}}}"#,
        }
    }

    #[test]
    fn qq_audio_vkey_request_matches_current_identity_and_filename_contract() {
        let credential = QqCredential {
            musicid: "123456".to_owned(),
            str_musicid: "00123456".to_owned(),
            ..QqCredential::default()
        };
        let request = qq_audio_vkey_request(
            &credential,
            "song-mid",
            None,
            "00112233445566778899aabbccddeeff",
        );

        assert_eq!(
            request
                .pointer("/req_1/module")
                .and_then(|value| value.as_str()),
            Some("music.vkey.GetVkey")
        );
        assert_eq!(
            request
                .pointer("/req_1/method")
                .and_then(|value| value.as_str()),
            Some("UrlGetVkey")
        );
        assert_eq!(
            request
                .pointer("/req_1/param/uin")
                .and_then(|value| value.as_str()),
            Some("00123456")
        );
        assert_eq!(
            request
                .pointer("/comm/uin")
                .and_then(|value| value.as_str()),
            Some("123456")
        );
        assert_eq!(
            request
                .pointer("/req_1/param/ctx")
                .and_then(|value| value.as_i64()),
            Some(0)
        );
        assert_eq!(
            request
                .pointer("/req_1/param/filename/0")
                .and_then(|value| value.as_str()),
            Some("F000song-midsong-mid.flac")
        );
        assert_eq!(
            qq_audio_filename(QUALITY_CANDIDATES[0], "song-mid", Some("media-mid")),
            "F000media-mid.flac"
        );
        assert_eq!(
            QUALITY_CANDIDATES.last().map(|quality| quality.code),
            Some("RS02")
        );
    }

    #[test]
    fn qq_vkey_mock_selects_matching_quality_and_mime_without_exposing_authority() {
        let data = json!({
            "sip": ["https://media.example.invalid/base/"],
            "midurlinfo": [
                {"filename": "F000media.flac", "purl": "", "result": 104003},
                {"filename": "M800media.mp3", "purl": "", "result": 104003},
                {"filename": "M500media.mp3", "purl": "", "result": 104003},
                {
                    "filename": "C600media.m4a",
                    "purl": "C600media.m4a?authority=redacted",
                    "result": 0
                }
            ]
        });

        let prepared = qq_prepare_stream_from_vkey_data(&data).expect("mock stream");
        assert_eq!(prepared.mime_type, "audio/mp4");
        assert!(
            prepared
                .stream_url
                .starts_with("https://media.example.invalid/base/")
        );
        assert_eq!(qq_vkey_result_codes(&data), vec![104003, 104003, 104003, 0]);
    }

    #[test]
    fn parse_ptui_cb_extracts_code_and_check_url_from_third_argument() {
        let (code, url) = parse_ptui_cb(
            "ptuiCB('0','0','https://ssl.ptlogin2.qq.com/check_sig?pttype=1','0','登录成功','nick')",
        );
        assert_eq!(code, "0");
        assert_eq!(url, "https://ssl.ptlogin2.qq.com/check_sig?pttype=1");
    }

    #[test]
    fn parse_ptui_cb_keeps_pending_code_when_no_check_url() {
        let (code, url) = parse_ptui_cb("ptuiCB('66','0','','0','二维码未失效。', '')");
        assert_eq!(code, "66");
        assert_eq!(url, "");
    }

    #[test]
    fn qq_connect_ticket_is_extracted_without_following_remote_callback() {
        let ticket = parse_qq_connect_ticket(
            "https://ssl.ptlogin2.qq.com/check_sig?uin=123456&service=ptqrlogin&ptsigx=sig%2Bvalue&s_url=https%3A%2F%2Fgraph.qq.com%2Foauth2.0%2Flogin_jump",
        )
        .expect("connect ticket");
        assert_eq!(ticket.uin, "123456");
        assert_eq!(ticket.ptsigx, "sig+value");

        assert!(
            parse_qq_connect_ticket("http://example.invalid/check_sig?uin=123456&ptsigx=sig")
                .is_err()
        );
        assert!(
            parse_qq_connect_ticket(
                "https://example.invalid/check_sig?uin=not-a-number&ptsigx=sig"
            )
            .is_err()
        );
    }

    #[test]
    fn qq_authorize_form_uses_current_connect_contract() {
        let form = qq_authorize_form(5381, 1_786_194_000_000, "00112233445566778899aabbccddeeff")
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>();

        assert_eq!(
            form.get("redirect_uri").map(String::as_str),
            Some("https://y.qq.com/portal/wx_redirect.html?login_type=1&surl=https://y.qq.com/")
        );
        assert_eq!(
            form.get("scope").map(String::as_str),
            Some("get_user_info,get_app_friends")
        );
        assert_eq!(form.get("openapi").map(String::as_str), Some("1010_1030"));
        assert_eq!(
            form.get("ui").map(String::as_str),
            Some("00112233-4455-6677-8899-AABBCCDDEEFF")
        );
    }

    #[test]
    fn qq_connect_login_uses_the_qqmusic_http_profile_and_first_check_sig_cookies() {
        let (base, server) = spawn_mock_server(vec![
            check_sig_success(),
            authorize_success(),
            login_server_success(),
        ]);
        let check_sig = format!("{base}/check_sig");
        let authorize = format!("{base}/authorize");
        let musicu = format!("{base}/musicu");
        let credential = tauri::async_runtime::block_on(qq_complete_login_request(
            &test_client(),
            QqConnectEndpoints {
                check_sig: &check_sig,
                authorize: &authorize,
                musicu: &musicu,
            },
            "123456",
            "callback-ticket",
        ))
        .expect("complete QQ login chain");
        let requests = server.join().expect("QQ login mock server");

        assert_eq!(credential.musicid, "123456");
        assert_eq!(requests.len(), 3);
        let check_sig_request = requests[0].to_ascii_lowercase();
        assert!(check_sig_request.starts_with("get /check_sig?"));
        assert!(!check_sig_request.contains("\r\ncookie:"));
        assert!(check_sig_request.contains("\r\nuser-agent: qqmusic 14090008(android 10)\r\n"));
        let authorize_request = requests[1].to_ascii_lowercase();
        assert!(authorize_request.starts_with("post /authorize http/1.1\r\n"));
        assert!(authorize_request.contains("\r\nuser-agent: qqmusic 14090008(android 10)\r\n"));
        assert!(!authorize_request.contains("\r\nreferer:"));
        assert!(!authorize_request.contains("qrsig="));
        assert!(!authorize_request.contains("pt_login_sig="));
        assert!(authorize_request.contains("p_skey=pskey-value"));
        assert!(authorize_request.contains("pt4_token=oauth-cookie"));
        assert!(requests[2].contains("QQConnectLogin.LoginServer.QQLogin"));
    }

    #[test]
    fn qq_connect_login_uses_a_restricted_redirect_only_when_p_skey_is_delayed() {
        let (base, server) = spawn_mock_server(vec![
            check_sig_redirect_without_p_skey(),
            check_sig_landing_success(),
            authorize_success(),
            login_server_success(),
        ]);
        let check_sig = format!("{base}/check_sig");
        let authorize = format!("{base}/authorize");
        let musicu = format!("{base}/musicu");
        tauri::async_runtime::block_on(qq_complete_login_request(
            &test_client(),
            QqConnectEndpoints {
                check_sig: &check_sig,
                authorize: &authorize,
                musicu: &musicu,
            },
            "123456",
            "callback-ticket",
        ))
        .expect("complete delayed-cookie QQ login chain");
        let requests = server.join().expect("QQ login redirect mock server");

        assert_eq!(requests.len(), 4);
        let check_sig_request = requests[0].to_ascii_lowercase();
        assert!(!check_sig_request.contains("\r\ncookie:"));
        let login_jump_request = requests[1].to_ascii_lowercase();
        assert!(login_jump_request.starts_with("get /login_jump http/1.1\r\n"));
        assert!(login_jump_request.contains("pt_login_uin=redirect-cookie"));
        assert!(!login_jump_request.contains("qrsig="));
        let authorize_request = requests[2].to_ascii_lowercase();
        assert!(authorize_request.contains("pt_login_uin=redirect-cookie"));
        assert!(authorize_request.contains("p_skey=pskey-value"));
        assert!(authorize_request.contains("pt4_token=oauth-cookie"));
        assert!(!authorize_request.contains("qrsig="));
        assert!(!authorize_request.contains("pt_login_sig="));
    }

    #[test]
    fn qq_connect_login_failure_cause_codes_are_bounded_and_complete() {
        let causes = [
            QqLoginFailureCause::CallbackParse,
            QqLoginFailureCause::CheckSigTransport,
            QqLoginFailureCause::CheckSigStatus,
            QqLoginFailureCause::CheckSigCookie,
            QqLoginFailureCause::AuthorizeTransport,
            QqLoginFailureCause::AuthorizeStatus,
            QqLoginFailureCause::AuthorizeLocation,
            QqLoginFailureCause::LoginServerTransport,
            QqLoginFailureCause::LoginServerCode,
            QqLoginFailureCause::CredentialShape,
        ];
        let actual = causes
            .into_iter()
            .map(QqLoginFailureCause::cause_code)
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            vec![
                "external_platform.qq_login.callback_parse",
                "external_platform.qq_login.check_sig_transport",
                "external_platform.qq_login.check_sig_status",
                "external_platform.qq_login.check_sig_cookie",
                "external_platform.qq_login.authorize_transport",
                "external_platform.qq_login.authorize_status",
                "external_platform.qq_login.authorize_location",
                "external_platform.qq_login.login_server_transport",
                "external_platform.qq_login.login_server_code",
                "external_platform.qq_login.credential_shape",
            ]
        );
        for cause in causes {
            let error = qq_login_failure(cause, "safe diagnostic");
            assert_eq!(error.code, "external_platform.qq_login_failed");
            assert_eq!(error.cause_code, Some(cause.cause_code()));
        }
    }

    #[test]
    fn qq_connect_login_check_sig_redirects_stay_inside_qq_https() {
        let current = reqwest::Url::parse("https://ssl.ptlogin2.graph.qq.com/check_sig")
            .expect("current QQ URL");
        let graph =
            reqwest::Url::parse("https://graph.qq.com/oauth2.0/login_jump").expect("QQ graph URL");
        let attacker =
            reqwest::Url::parse("https://qq.com.attacker.invalid/collect").expect("attacker URL");
        let insecure = reqwest::Url::parse("http://graph.qq.com/oauth2.0/login_jump")
            .expect("insecure QQ URL");
        assert!(qq_check_sig_redirect_allowed(&current, &graph));
        assert!(!qq_check_sig_redirect_allowed(&current, &attacker));
        assert!(!qq_check_sig_redirect_allowed(&current, &insecure));
    }

    #[test]
    fn qq_connect_login_http_failures_keep_the_precise_stage() {
        let cases = vec![
            (
                vec![MockHttpResponse {
                    status: "200 OK",
                    headers: Vec::new(),
                    body: "not a redirect",
                }],
                QqLoginFailureCause::CheckSigStatus,
            ),
            (
                vec![
                    check_sig_redirect_without_p_skey(),
                    MockHttpResponse {
                        status: "200 OK",
                        headers: Vec::new(),
                        body: "login jump without p_skey",
                    },
                ],
                QqLoginFailureCause::CheckSigCookie,
            ),
            (
                vec![
                    check_sig_success(),
                    MockHttpResponse {
                        status: "200 OK",
                        headers: Vec::new(),
                        body: "not a redirect",
                    },
                ],
                QqLoginFailureCause::AuthorizeStatus,
            ),
            (
                vec![
                    check_sig_success(),
                    MockHttpResponse {
                        status: "302 Found",
                        headers: Vec::new(),
                        body: "",
                    },
                ],
                QqLoginFailureCause::AuthorizeLocation,
            ),
            (
                vec![
                    check_sig_success(),
                    authorize_success(),
                    MockHttpResponse {
                        status: "200 OK",
                        headers: vec![("Content-Type", "application/json")],
                        body: r#"{"QQConnectLogin.LoginServer.QQLogin":{"code":1000}}"#,
                    },
                ],
                QqLoginFailureCause::LoginServerCode,
            ),
            (
                vec![
                    check_sig_success(),
                    authorize_success(),
                    MockHttpResponse {
                        status: "200 OK",
                        headers: vec![("Content-Type", "application/json")],
                        body: r#"{"QQConnectLogin.LoginServer.QQLogin":{"code":0,"data":{}}}"#,
                    },
                ],
                QqLoginFailureCause::CredentialShape,
            ),
        ];

        for (responses, expected) in cases {
            let (base, server) = spawn_mock_server(responses);
            let check_sig = format!("{base}/check_sig");
            let authorize = format!("{base}/authorize");
            let musicu = format!("{base}/musicu");
            let error = tauri::async_runtime::block_on(qq_complete_login_request(
                &test_client(),
                QqConnectEndpoints {
                    check_sig: &check_sig,
                    authorize: &authorize,
                    musicu: &musicu,
                },
                "123456",
                "callback-ticket",
            ))
            .expect_err("mocked QQ login failure");
            server.join().expect("QQ login mock server");
            assert_eq!(error.code, "external_platform.qq_login_failed");
            assert_eq!(error.cause_code, Some(expected.cause_code()));
        }
    }

    #[test]
    fn qq_connect_login_transport_failures_keep_the_precise_stage() {
        let unavailable_check_sig = closed_local_endpoint("check_sig");
        let error = qq_chain_error(
            &unavailable_check_sig,
            &closed_local_endpoint("authorize"),
            &closed_local_endpoint("musicu"),
        );
        assert_eq!(
            error.cause_code,
            Some(QqLoginFailureCause::CheckSigTransport.cause_code())
        );

        let (base, server) = spawn_mock_server(vec![check_sig_success()]);
        let check_sig = format!("{base}/check_sig");
        let error = qq_chain_error(
            &check_sig,
            &closed_local_endpoint("authorize"),
            &closed_local_endpoint("musicu"),
        );
        server.join().expect("QQ check_sig mock server");
        assert_eq!(
            error.cause_code,
            Some(QqLoginFailureCause::AuthorizeTransport.cause_code())
        );

        let (base, server) = spawn_mock_server(vec![check_sig_success(), authorize_success()]);
        let check_sig = format!("{base}/check_sig");
        let authorize = format!("{base}/authorize");
        let error = qq_chain_error(&check_sig, &authorize, &closed_local_endpoint("musicu"));
        server.join().expect("QQ authorize mock server");
        assert_eq!(
            error.cause_code,
            Some(QqLoginFailureCause::LoginServerTransport.cause_code())
        );
    }

    #[test]
    fn wechat_qr_contract_parses_uuid_status_and_real_image_types() {
        assert_eq!(
            parse_wechat_qr_uuid(r#"<img src="/connect/qrcode/uuid=AbC_123-xyz" />"#).as_deref(),
            Some("AbC_123-xyz")
        );
        assert_eq!(
            parse_wechat_qr_status("window.wx_errcode=408;window.wx_code='';"),
            Some((408, Some(String::new())))
        );
        assert_eq!(
            parse_wechat_qr_status("window.wx_errcode=405;window.wx_code='auth-code';"),
            Some((405, Some("auth-code".to_owned())))
        );
        assert_eq!(
            normalize_qr_image_mime_type("image/jpeg; charset=binary"),
            Some("image/jpeg")
        );
        assert_eq!(normalize_qr_image_mime_type("text/html"), None);
        assert_eq!(
            qr_image_mime_type_from_bytes(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some("image/jpeg")
        );
        assert_eq!(qr_image_mime_type_from_bytes(b"<html>"), None);
    }

    #[test]
    fn qq_login_credential_preserves_refresh_and_login_type_fields() {
        let credential = qq_credential_from_login_data(
            &json!({
                "loginType": 1,
                "openid": "wx-open-id",
                "musicid": 123456,
                "str_musicid": "123456",
                "musickey": "W_X_key",
                "refresh_key": "refresh-key",
                "refresh_token": "refresh-token",
                "keyExpiresIn": 7200,
                "musickeyCreateTime": 1_700_000_000,
                "encryptUin": "encrypted",
                "nickname": "listener"
            }),
            "",
            1,
        )
        .expect("credential");

        assert_eq!(credential.login_type, 1);
        assert_eq!(credential.musicid, "123456");
        assert_eq!(credential.str_musicid, "123456");
        assert_eq!(credential.refresh_key, "refresh-key");
        assert_eq!(credential.refresh_token, "refresh-token");
        assert_eq!(credential.encrypt_uin, "encrypted");
        assert_eq!(credential.account_name.as_deref(), Some("listener"));
    }

    #[test]
    fn qq_credential_cookie_uses_current_aliases_and_string_uin() {
        let credential = QqCredential {
            musicid: "123456".to_owned(),
            str_musicid: "00123456".to_owned(),
            musickey: "test-key".to_owned(),
            ..QqCredential::default()
        };

        assert_eq!(
            credential.cookie_string(),
            "uin=00123456; qqmusic_uin=00123456; qm_keyst=test-key; qqmusic_key=test-key"
        );
    }

    #[test]
    fn current_created_playlist_response_is_complete_and_uses_modern_fields() {
        let response = json!({
            "req_1": {
                "code": 0,
                "data": {
                    "total": 1,
                    "v_playlist": [{
                        "id": 987654,
                        "dirid": 42,
                        "title": "Current playlist",
                        "songnum": 12
                    }],
                    "v_delTid": [],
                    "bFinish": true
                }
            }
        });

        let playlists = qq_created_playlists_from_response(&response).expect("complete playlists");
        assert_eq!(playlists.len(), 1);
        assert_eq!(
            qq_playlist_identity(&playlists[0]).as_deref(),
            Some("987654")
        );
        assert_eq!(
            qq_playlist_title(&playlists[0], "987654"),
            "Current playlist"
        );
        assert_eq!(qq_playlist_expected_track_count(&playlists[0]), Some(12));
    }

    #[test]
    fn current_created_playlist_response_fails_closed_when_incomplete() {
        let unfinished = json!({
            "req_1": {
                "code": 0,
                "data": {"total": 1, "v_playlist": [], "v_delTid": [], "bFinish": false}
            }
        });
        let mismatched = json!({
            "req_1": {
                "code": 0,
                "data": {"total": 2, "v_playlist": [{"id": 1}], "v_delTid": [], "bFinish": true}
            }
        });
        let missing_id = json!({
            "req_1": {
                "code": 0,
                "data": {
                    "total": 1,
                    "v_playlist": [{"title": "No identity"}],
                    "v_delTid": [],
                    "bFinish": true
                }
            }
        });

        assert!(qq_created_playlists_from_response(&unfinished).is_err());
        assert!(qq_created_playlists_from_response(&mismatched).is_err());
        assert!(qq_created_playlists_from_response(&missing_id).is_err());
    }

    #[test]
    fn playlist_id_keeps_non_numeric_remote_identity() {
        assert_eq!(qq_playlist_id_value("123"), json!(123));
        assert_eq!(
            qq_playlist_id_value("playlist-alpha"),
            json!("playlist-alpha")
        );
    }

    #[test]
    fn playlist_track_total_accepts_provider_field_variants() {
        assert_eq!(
            qq_playlist_track_total(&json!({"dirinfo": {"songnum": "251"}})),
            Some(251)
        );
        assert_eq!(
            qq_playlist_track_total(&json!({"total_song_num": 252})),
            Some(252)
        );
        assert_eq!(qq_playlist_track_total(&json!({"songcnt": -1})), None);
    }

    #[test]
    fn playlist_track_pagination_fails_closed_on_incomplete_pages() {
        assert_eq!(
            qq_playlist_page_state(100, 100, 100, Some(250)),
            QqPlaylistPageState::Continue
        );
        assert_eq!(
            qq_playlist_page_state(250, 50, 100, Some(250)),
            QqPlaylistPageState::Complete
        );
        assert_eq!(
            qq_playlist_page_state(150, 50, 100, Some(250)),
            QqPlaylistPageState::EarlyEnd
        );
        assert_eq!(
            qq_playlist_page_state(101, 1, 100, Some(100)),
            QqPlaylistPageState::CountMismatch
        );
        assert_eq!(
            qq_playlist_page_state(50, 50, 100, None),
            QqPlaylistPageState::Complete
        );
    }

    #[test]
    fn expired_credential_is_not_a_usable_login_without_refresh_material() {
        let credential = QqCredential {
            musicid: "10001".to_owned(),
            musickey: "expired-key".to_owned(),
            key_expires_in: 60,
            music_key_create_time: now_unix_secs() as i64 - 120,
            ..QqCredential::default()
        };

        assert!(credential.has_identity());
        assert!(credential.is_expired());
        assert!(!credential.has_refresh_material());
    }

    #[test]
    fn song_candidate_keeps_remote_cover_as_source_metadata() {
        let candidate = qq_song_candidate(&json!({
            "mid": "song-mid",
            "name": "No remote artwork",
            "singer": [{"name": "Artist"}],
            "album": {"name": "Album", "pmid": "album-mid"},
            "interval": 180,
            "pay": {"pay_play": 0}
        }))
        .expect("song candidate");

        assert_eq!(
            candidate.source_fields["cover_url"],
            json!("https://y.gtimg.cn/music/photo_new/T002R300x300M000album-mid.jpg")
        );
    }
}

fn parse_code_from_url(url: &str) -> Option<String> {
    let query = url.split('?').nth(1)?;
    for pair in query.split('&') {
        if let Some((key, value)) = pair.split_once('=') {
            if key == "code" && !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn qq_song_candidate(song: &Value) -> Option<ExternalIndexV2ImportCandidate> {
    let mid = json_str(song, &["mid"])?;
    let name = json_str(song, &["name"])?;
    let artist = json_array(song, &["singer"])
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|item| json_str(item, &["name"]))
        .collect::<Vec<_>>()
        .join("/");
    let album = json_str(song, &["album", "name"])
        .or_else(|| json_str(song, &["albumname"]))
        .unwrap_or_default();
    let duration = json_i64(song, &["interval"]).unwrap_or(0).max(0);
    let pay_play = json_i64(song, &["pay", "pay_play"]).unwrap_or(0);
    let media_mid = json_str(song, &["file", "media_mid"]).unwrap_or_default();
    let mut source_fields = serde_json::Map::new();
    source_fields.insert("name".to_owned(), json!(name));
    source_fields.insert("mid".to_owned(), json!(mid));
    source_fields.insert("artist".to_owned(), json!(artist));
    source_fields.insert("album".to_owned(), json!(album));
    if let Some(album_mid) = json_str(song, &["album", "pmid"])
        .or_else(|| json_str(song, &["albummid"]))
        .filter(|value| !value.trim().is_empty())
    {
        source_fields.insert(
            "cover_url".to_owned(),
            json!(format!(
                "https://y.gtimg.cn/music/photo_new/T002R300x300M000{album_mid}.jpg"
            )),
        );
    }
    source_fields.insert("duration_seconds".to_owned(), json!(duration));
    source_fields.insert("pay_play".to_owned(), json!(pay_play));
    if !media_mid.is_empty() {
        source_fields.insert("media_mid".to_owned(), json!(media_mid));
    }
    let mechanical_name = if artist.is_empty() {
        name.clone()
    } else {
        format!("{artist} - {name}")
    };
    Some(candidate(
        "music_song",
        Some(NETMUSIC_QQ_CHANNEL),
        &mid,
        Some(format!("https://y.qq.com/n/ryqq/songDetail/{mid}")),
        &mechanical_name,
        Value::Object(source_fields),
        ExternalIndexV2UsagePipeline::Audio,
    ))
}
