//! Real platform adapters for external index modules.
//!
//! This module owns all network-facing work for the external resource
//! modules: Netease Cloud Music, QQ Music, KuGou Music, Bilibili and generic
//! web pages. Credentials never enter the database or logs; they live in the
//! Windows credential manager through `WindowsProtectedSecretStore`.
//!
//! Login sessions are kept in memory only, keyed by a random session id.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use yichen_contracts::{
    ExternalIndexV2BrowserKind, ExternalIndexV2CatalogResult, ExternalIndexV2ChannelDescriptor,
    ExternalIndexV2Entry, ExternalIndexV2ImportCandidate, ExternalIndexV2ImportRequest,
    ExternalIndexV2ImportSourceSummary, ExternalIndexV2ImportSourcesRequest,
    ExternalIndexV2ImportSourcesResult, ExternalIndexV2LaunchPreparation,
    ExternalIndexV2LoginCancelRequest, ExternalIndexV2LoginPollRequest,
    ExternalIndexV2LoginPollResult, ExternalIndexV2LoginStartRequest,
    ExternalIndexV2LoginStartResult, ExternalIndexV2LoginStatusRequest,
    ExternalIndexV2LoginStatusResult, ExternalIndexV2ModuleDescriptor,
    ExternalIndexV2ResourceKindDescriptor, ExternalIndexV2SearchRequest,
    ExternalIndexV2SearchResult, ExternalIndexV2Skipped, ExternalIndexV2SourceFieldDescriptor,
    ExternalIndexV2UsagePipeline,
};
use yichen_platform_windows::WindowsProtectedSecretStore;
use yichen_resource::external_collection::{
    ExternalCollectionErrorKind, PostgresExternalCollectionStore,
};

use crate::external_cover_cache::DesktopExternalCoverCacheState;

pub mod bilibili;
pub mod browser_bridge;
pub mod browser_sync;
pub mod common;
pub mod kugou;
pub mod netease;
pub mod qq;

pub const NETMUSIC_MODULE_ID: &str = "netmusic_music";
pub const BILIBILI_MODULE_ID: &str = "bilibili";
pub const WEB_PAGE_MODULE_ID: &str = "web_page";

fn owner_scoped_credential_reference(base: &str, owner_id: &str) -> String {
    let owner_digest = Sha256::digest(owner_id.as_bytes());
    format!("{base}.{owner_digest:x}")
}

pub const NETMUSIC_NETEASE_CHANNEL: &str = "netease";
pub const NETMUSIC_QQ_CHANNEL: &str = "qq";
pub const NETMUSIC_KUGOU_CHANNEL: &str = "kugou";

pub(crate) fn stream_request_headers(entry: &ExternalIndexV2Entry) -> Vec<(String, String)> {
    stream_request_headers_for(
        &entry.module_id,
        entry.remote_provider.as_deref(),
        entry.usage_pipeline,
    )
}

fn stream_request_headers_for(
    module_id: &str,
    remote_provider: Option<&str>,
    usage_pipeline: Option<ExternalIndexV2UsagePipeline>,
) -> Vec<(String, String)> {
    match (module_id, remote_provider, usage_pipeline) {
        (BILIBILI_MODULE_ID, _, Some(ExternalIndexV2UsagePipeline::Video)) => {
            bilibili::bilibili_stream_request_headers()
        }
        (
            NETMUSIC_MODULE_ID,
            Some(NETMUSIC_NETEASE_CHANNEL),
            Some(ExternalIndexV2UsagePipeline::Audio),
        ) => netease::netease_stream_request_headers(),
        (
            NETMUSIC_MODULE_ID,
            Some(NETMUSIC_QQ_CHANNEL),
            Some(ExternalIndexV2UsagePipeline::Audio),
        ) => qq::qq_stream_request_headers(),
        (
            NETMUSIC_MODULE_ID,
            Some(NETMUSIC_KUGOU_CHANNEL),
            Some(ExternalIndexV2UsagePipeline::Audio),
        ) => kugou::kugou_stream_request_headers(),
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone)]
pub struct ExternalPlatformError {
    pub code: &'static str,
    pub message: String,
    pub cause_code: Option<&'static str>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct ExternalDanmakuCue {
    pub time_ms: u64,
    pub mode: &'static str,
    pub color: Option<String>,
    pub text: String,
}

fn parse_bilibili_danmaku_cues(body: &[u8]) -> Vec<ExternalDanmakuCue> {
    let text = String::from_utf8_lossy(body);
    let mut cues = Vec::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find("<d p=\"") {
        let after = &rest[start + 6..];
        let Some(attribute_end) = after.find('"') else {
            break;
        };
        let attributes = &after[..attribute_end];
        let Some(content_start) = after[attribute_end..].find('>') else {
            break;
        };
        let content_after = &after[attribute_end + content_start + 1..];
        let Some(end) = content_after.find("</d>") else {
            break;
        };
        let content = content_after[..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&");
        let content = content.trim();
        if !content.is_empty() {
            let fields = attributes.split(',').collect::<Vec<_>>();
            let time_ms = fields
                .first()
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|value| *value >= 0.0)
                .map(|value| (value * 1_000.0).round() as u64)
                .unwrap_or(0);
            let mode = match fields.get(1).and_then(|value| value.parse::<u8>().ok()) {
                Some(4) => "bottom",
                Some(5) => "top",
                _ => "scroll",
            };
            let color = fields
                .get(3)
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|value| *value > 0)
                .map(|value| format!("#{:06X}", value as u32));
            cues.push(ExternalDanmakuCue {
                time_ms,
                mode,
                color,
                text: content.chars().take(512).collect(),
            });
            if cues.len() >= 2_048 {
                break;
            }
        }
        rest = &content_after[end + 4..];
    }
    cues
}

impl ExternalPlatformError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            cause_code: None,
        }
    }

    #[must_use]
    pub fn with_cause_code(mut self, cause_code: &'static str) -> Self {
        self.cause_code = Some(cause_code);
        self
    }
}

pub type ExternalPlatformResult<T> = Result<T, ExternalPlatformError>;

#[derive(Clone)]
enum LoginSessionKind {
    Netease {
        unikey: String,
    },
    Qq {
        qrsig: String,
        cookie_header: String,
        poll_url: String,
    },
    QqWechat {
        uuid: String,
    },
    Bilibili {
        qrcode_key: String,
        cookie: String,
    },
    Kugou {
        key: String,
        device: kugou::KugouDevice,
    },
    KugouPasswordDone {
        credential: kugou::KugouCredential,
    },
}

#[derive(Clone)]
struct LoginSession {
    owner_id: String,
    module_id: String,
    provider: Option<String>,
    kind: LoginSessionKind,
    expires_at_unix_ms: u64,
}

pub struct ExternalPlatformServices {
    http: reqwest::Client,
    bilibili_danmaku_http: reqwest::Client,
    cover_cache: DesktopExternalCoverCacheState,
    login_sessions: Mutex<HashMap<String, LoginSession>>,
    login_polls_in_flight: Mutex<HashSet<String>>,
    netease_login_clients: Mutex<HashMap<String, NeteaseLoginClientState>>,
    credential_mutations: Mutex<()>,
    secret_store: WindowsProtectedSecretStore,
    kugou_device: Mutex<Option<kugou::KugouDevice>>,
    kugou_registration_gate: tokio::sync::Mutex<()>,
    kugou_register_attempted: AtomicBool,
    browser_bridge: browser_bridge::BrowserBridgeState,
}

struct NeteaseLoginClientState {
    client: netease_music::NeteaseMusicClient,
    poll_in_flight: bool,
}

impl ExternalPlatformServices {
    pub fn new(identities_root: impl Into<std::path::PathBuf>) -> Result<Self, &'static str> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .user_agent(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
            )
            .build()
            .map_err(|_| "external_platform.client_build_failed")?;
        // Bilibili's legacy XML endpoint labels its raw DEFLATE stream as
        // `deflate`. Reqwest treats that label as zlib-wrapped DEFLATE, so the
        // danmaku adapter must retain the wire bytes and decode both forms.
        let bilibili_danmaku_http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .no_gzip()
            .no_brotli()
            .no_zstd()
            .no_deflate()
            .build()
            .map_err(|_| "external_platform.client_build_failed")?;
        Ok(Self {
            http,
            bilibili_danmaku_http,
            cover_cache: DesktopExternalCoverCacheState::new(identities_root)?,
            login_sessions: Mutex::new(HashMap::new()),
            login_polls_in_flight: Mutex::new(HashSet::new()),
            netease_login_clients: Mutex::new(HashMap::new()),
            credential_mutations: Mutex::new(()),
            secret_store: WindowsProtectedSecretStore::new(),
            kugou_device: Mutex::new(Some(kugou::KugouDevice::new())),
            kugou_registration_gate: tokio::sync::Mutex::new(()),
            kugou_register_attempted: AtomicBool::new(false),
            browser_bridge: browser_bridge::BrowserBridgeState::new(),
        })
    }

    pub(crate) fn cover_cache(&self) -> DesktopExternalCoverCacheState {
        self.cover_cache.clone()
    }

    pub(crate) async fn finalize_imported_covers(
        &self,
        store: Arc<PostgresExternalCollectionStore>,
        owner_id: &str,
        module_id: &str,
        entries: Vec<ExternalIndexV2Entry>,
    ) -> Vec<ExternalIndexV2Entry> {
        finalize_imported_covers_with_cache(&self.cover_cache, store, owner_id, module_id, entries)
            .await
    }

    #[must_use]
    pub fn catalog() -> ExternalIndexV2CatalogResult {
        ExternalIndexV2CatalogResult {
            modules: vec![
                netmusic_module_descriptor(),
                bilibili_module_descriptor(),
                web_page_module_descriptor(),
            ],
        }
    }

    pub async fn search(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2SearchRequest,
    ) -> ExternalPlatformResult<ExternalIndexV2SearchResult> {
        match (request.module_id.as_str(), request.provider.as_deref()) {
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_NETEASE_CHANNEL)) => {
                self.netease_search(&request.query).await
            }
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_QQ_CHANNEL)) => self.qq_search(&request.query).await,
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_KUGOU_CHANNEL)) => {
                self.kugou_search(&request.query).await
            }
            (NETMUSIC_MODULE_ID, _) => Err(ExternalPlatformError::new(
                "external_platform.channel_required",
                "网络音乐搜索必须指定渠道（netease / qq / kugou）",
            )),
            (BILIBILI_MODULE_ID, _) => self.bilibili_search(owner_id, &request.query).await,
            _ => Err(ExternalPlatformError::new(
                "external_platform.module_unsupported",
                "该模块不支持搜索",
            )),
        }
    }

    pub async fn login_start(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2LoginStartRequest,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStartResult> {
        match (request.module_id.as_str(), request.provider.as_deref()) {
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_NETEASE_CHANNEL)) => {
                self.netease_login_start(owner_id).await
            }
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_QQ_CHANNEL)) => {
                self.qq_login_start(owner_id, request.login_method.as_deref())
                    .await
            }
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_KUGOU_CHANNEL)) => {
                if request.login_method.as_deref() == Some("password") {
                    let account = request.account.as_deref().unwrap_or_default();
                    let password = request.password.as_deref().unwrap_or_default();
                    self.kugou_password_login(owner_id, account, password).await
                } else {
                    self.kugou_login_start(owner_id).await
                }
            }
            (NETMUSIC_MODULE_ID, _) => Err(ExternalPlatformError::new(
                "external_platform.channel_required",
                "网络音乐登录必须指定渠道（netease / qq / kugou）",
            )),
            (BILIBILI_MODULE_ID, _) => self.bilibili_login_start(owner_id).await,
            _ => Err(ExternalPlatformError::new(
                "external_platform.login_unsupported",
                "该模块不支持扫码登录",
            )),
        }
    }

    pub async fn login_poll(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2LoginPollRequest,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginPollResult> {
        match (request.module_id.as_str(), request.provider.as_deref()) {
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_NETEASE_CHANNEL)) => {
                self.netease_login_poll(owner_id, &request.login_session_id)
                    .await
            }
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_QQ_CHANNEL)) => {
                self.qq_login_poll(owner_id, &request.login_session_id)
                    .await
            }
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_KUGOU_CHANNEL)) => {
                self.kugou_login_poll(owner_id, &request.login_session_id)
                    .await
            }
            (NETMUSIC_MODULE_ID, _) => Err(ExternalPlatformError::new(
                "external_platform.channel_required",
                "网络音乐登录必须指定渠道（netease / qq / kugou）",
            )),
            (BILIBILI_MODULE_ID, _) => {
                self.bilibili_login_poll(owner_id, &request.login_session_id)
                    .await
            }
            _ => Err(ExternalPlatformError::new(
                "external_platform.login_unsupported",
                "该模块不支持扫码登录",
            )),
        }
    }

    pub fn login_cancel(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2LoginCancelRequest,
    ) -> ExternalPlatformResult<()> {
        let provider = match (request.module_id.as_str(), request.provider.as_deref()) {
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_NETEASE_CHANNEL)) => Some(NETMUSIC_NETEASE_CHANNEL),
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_QQ_CHANNEL)) => Some(NETMUSIC_QQ_CHANNEL),
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_KUGOU_CHANNEL)) => Some(NETMUSIC_KUGOU_CHANNEL),
            (BILIBILI_MODULE_ID, None | Some("bilibili")) => Some("bilibili"),
            _ => {
                return Err(ExternalPlatformError::new(
                    "external_platform.login_unsupported",
                    "该模块或渠道不支持取消登录",
                ));
            }
        };

        // Serialize cancellation with a successful QR credential commit. Once this
        // call returns, a still-running poll can no longer pass the session gate.
        let _credential_guard = self.credential_mutations.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.credential_store_unavailable",
                "凭据更新服务暂时不可用",
            )
        })?;
        self.invalidate_login_session(
            owner_id,
            &request.module_id,
            provider,
            &request.login_session_id,
        )
    }

    pub async fn login_status(
        &self,
        owner_id: &str,
        request: &ExternalIndexV2LoginStatusRequest,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStatusResult> {
        match (request.module_id.as_str(), request.provider.as_deref()) {
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_NETEASE_CHANNEL)) => {
                self.netease_login_status(owner_id)
            }
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_QQ_CHANNEL)) => self.qq_login_status(owner_id).await,
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_KUGOU_CHANNEL)) => self.kugou_login_status(owner_id),
            (NETMUSIC_MODULE_ID, _) => Err(ExternalPlatformError::new(
                "external_platform.channel_required",
                "网络音乐必须指定渠道（netease / qq / kugou）",
            )),
            (BILIBILI_MODULE_ID, _) => self.bilibili_login_status(owner_id).await,
            (WEB_PAGE_MODULE_ID, _) => Ok(ExternalIndexV2LoginStatusResult {
                logged_in: true,
                account_name: None,
                expires_at_unix_ms: None,
            }),
            _ => Err(ExternalPlatformError::new(
                "external_platform.login_unsupported",
                "该模块不支持登录状态查询",
            )),
        }
    }

    pub async fn login_logout(
        &self,
        owner_id: &str,
        request: &yichen_contracts::ExternalIndexV2LoginLogoutRequest,
    ) -> ExternalPlatformResult<()> {
        let (reference, session_provider) =
            match (request.module_id.as_str(), request.provider.as_deref()) {
                (NETMUSIC_MODULE_ID, Some(NETMUSIC_NETEASE_CHANNEL)) => (
                    netease::CREDENTIAL_REFERENCE,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                ),
                (NETMUSIC_MODULE_ID, Some(NETMUSIC_QQ_CHANNEL)) => {
                    (qq::CREDENTIAL_REFERENCE, Some(NETMUSIC_QQ_CHANNEL))
                }
                (NETMUSIC_MODULE_ID, Some(NETMUSIC_KUGOU_CHANNEL)) => {
                    (kugou::CREDENTIAL_REFERENCE, Some(NETMUSIC_KUGOU_CHANNEL))
                }
                (BILIBILI_MODULE_ID, _) => (bilibili::CREDENTIAL_REFERENCE, Some("bilibili")),
                (WEB_PAGE_MODULE_ID, _) => return Ok(()),
                _ => {
                    return Err(ExternalPlatformError::new(
                        "external_platform.login_unsupported",
                        "该模块不支持退出登录",
                    ));
                }
            };
        let _credential_guard = self.credential_mutations.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.credential_store_unavailable",
                "凭据更新服务暂时不可用",
            )
        })?;
        self.invalidate_login_scope(owner_id, &request.module_id, session_provider)?;
        self.delete_credential(&owner_scoped_credential_reference(reference, owner_id))?;
        Ok(())
    }

    pub async fn import_sources(
        &self,
        store: Arc<PostgresExternalCollectionStore>,
        owner_id: &str,
        request: &ExternalIndexV2ImportSourcesRequest,
    ) -> ExternalPlatformResult<ExternalIndexV2ImportSourcesResult> {
        match (request.module_id.as_str(), request.provider.as_deref()) {
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_NETEASE_CHANNEL)) => {
                self.netease_import_sources(store, owner_id).await
            }
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_QQ_CHANNEL)) => {
                self.qq_import_sources(store, owner_id).await
            }
            (NETMUSIC_MODULE_ID, Some(NETMUSIC_KUGOU_CHANNEL)) => {
                self.kugou_import_sources(store, owner_id).await
            }
            (NETMUSIC_MODULE_ID, _) => Err(ExternalPlatformError::new(
                "external_platform.channel_required",
                "引入网络音乐歌单必须指定渠道（netease / qq / kugou）",
            )),
            (BILIBILI_MODULE_ID, _) => self.bilibili_import_sources(store, owner_id).await,
            (WEB_PAGE_MODULE_ID, _) => Ok(ExternalIndexV2ImportSourcesResult {
                sources: Vec::new(),
                imported: Vec::new(),
                skipped: Vec::new(),
            }),
            _ => Err(ExternalPlatformError::new(
                "external_platform.module_unsupported",
                "该模块不支持批量来源引入",
            )),
        }
    }

    pub async fn prepare_launch(
        &self,
        owner_id: &str,
        entry: &ExternalIndexV2Entry,
    ) -> ExternalPlatformResult<ExternalIndexV2LaunchPreparation> {
        match entry.usage_pipeline {
            Some(ExternalIndexV2UsagePipeline::Audio) => match entry.module_id.as_str() {
                NETMUSIC_MODULE_ID => self.prepare_audio(owner_id, entry).await,
                _ => Err(ExternalPlatformError::new(
                    "external_platform.pipeline_unsupported",
                    "该模块没有音频管道",
                )),
            },
            Some(ExternalIndexV2UsagePipeline::Video) => match entry.module_id.as_str() {
                BILIBILI_MODULE_ID => self.bilibili_prepare_video(owner_id, entry).await,
                _ => Err(ExternalPlatformError::new(
                    "external_platform.pipeline_unsupported",
                    "该模块没有视频管道",
                )),
            },
            Some(ExternalIndexV2UsagePipeline::Web) => {
                Ok(ExternalIndexV2LaunchPreparation::WebReady {
                    url: entry
                        .canonical_url
                        .clone()
                        .unwrap_or_else(|| entry.remote_id.clone()),
                    entry: Box::new(entry.clone()),
                })
            }
            None => Err(ExternalPlatformError::new(
                "external_platform.pipeline_pending_integration",
                "该资源尚未接入使用管道",
            )),
        }
    }

    async fn prepare_audio(
        &self,
        owner_id: &str,
        entry: &ExternalIndexV2Entry,
    ) -> ExternalPlatformResult<ExternalIndexV2LaunchPreparation> {
        match entry.remote_provider.as_deref() {
            Some(NETMUSIC_NETEASE_CHANNEL) => self.netease_prepare_audio(owner_id, entry).await,
            Some(NETMUSIC_QQ_CHANNEL) => self.qq_prepare_audio(owner_id, entry).await,
            Some(NETMUSIC_KUGOU_CHANNEL) => self.kugou_prepare_audio(owner_id, entry).await,
            _ => Err(ExternalPlatformError::new(
                "external_platform.pipeline_unsupported",
                "该音乐渠道暂不支持播放",
            )),
        }
    }

    pub async fn fetch_danmaku(
        &self,
        owner_id: &str,
        cid: u64,
    ) -> ExternalPlatformResult<Vec<String>> {
        let body = self.bilibili_danmaku_xml(owner_id, cid).await?;
        let text = String::from_utf8_lossy(&body);
        let mut comments = Vec::new();
        let mut rest = text.as_ref();
        while let Some(start) = rest.find("<d p=\"") {
            let after = &rest[start + 6..];
            let Some(content_start) = after.find('>') else {
                break;
            };
            let content_after = &after[content_start + 1..];
            let Some(end) = content_after.find("</d>") else {
                break;
            };
            let content = content_after[..end]
                .replace("&lt;", "<")
                .replace("&gt;", ">");
            if !content.trim().is_empty() {
                comments.push(content);
                if comments.len() >= 2_048 {
                    break;
                }
            }
            rest = &content_after[end + 4..];
        }
        Ok(comments)
    }

    pub async fn fetch_danmaku_cues(
        &self,
        owner_id: &str,
        cid: u64,
    ) -> ExternalPlatformResult<Vec<ExternalDanmakuCue>> {
        let body = self.bilibili_danmaku_xml(owner_id, cid).await?;
        Ok(parse_bilibili_danmaku_cues(&body))
    }

    pub async fn fetch_web_page_title(&self, url: &str) -> ExternalPlatformResult<Option<String>> {
        let parsed = url
            .parse::<reqwest::Url>()
            .map_err(|_| ExternalPlatformError::new("external_platform.invalid_url", "URL 无效"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(ExternalPlatformError::new(
                "external_platform.invalid_url",
                "只支持 http/https 网址",
            ));
        }
        let mut response = self
            .http
            .get(parsed)
            .header("Accept", "text/html,application/xhtml+xml")
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    ExternalPlatformError::new(
                        "web_page.title.timeout",
                        "连接超时，无法抓取网页标题",
                    )
                } else if error.is_connect() {
                    ExternalPlatformError::new(
                        "web_page.title.connection_failed",
                        "无法连接页面，无法抓取网页标题",
                    )
                } else {
                    ExternalPlatformError::new(
                        "web_page.title.fetch_failed",
                        "页面抓取失败，无法抓取网页标题",
                    )
                }
            })?;
        let status = response.status();
        if !status.is_success() {
            let code = match status.as_u16() {
                403 => "web_page.title.http_403",
                404 => "web_page.title.http_404",
                _ => "web_page.title.http_error",
            };
            let message = match status.as_u16() {
                403 => "页面拒绝访问（可能触发反爬），无法抓取网页标题".to_owned(),
                404 => "页面不存在（404），无法抓取网页标题".to_owned(),
                _ => format!("HTTP {}，无法抓取网页标题", status.as_u16()),
            };
            return Err(ExternalPlatformError::new(code, message));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !(content_type.is_empty()
            || content_type.contains("text/html")
            || content_type.contains("application/xhtml")
            || content_type.contains("text/plain"))
        {
            return Err(ExternalPlatformError::new(
                "web_page.title.not_html",
                "页面不是 HTML 内容，无法抓取网页标题",
            ));
        }
        const TITLE_PREFIX_LIMIT: usize = 1_048_576;
        let mut body = Vec::new();
        while body.len() < TITLE_PREFIX_LIMIT {
            let Some(chunk) = response.chunk().await.map_err(|_| {
                ExternalPlatformError::new(
                    "web_page.title.fetch_failed",
                    "页面读取失败，无法抓取网页标题",
                )
            })?
            else {
                break;
            };
            let retained = chunk.len().min(TITLE_PREFIX_LIMIT - body.len());
            body.extend_from_slice(&chunk[..retained]);
        }
        drop(response);
        let text = String::from_utf8_lossy(&body);
        let lower = text.to_ascii_lowercase();
        let Some(title_start_tag) = lower.find("<title") else {
            return Err(ExternalPlatformError::new(
                "web_page.title.missing",
                "页面没有标题，无法抓取网页标题",
            ));
        };
        let Some(title_start) = text[title_start_tag..].find('>') else {
            return Err(ExternalPlatformError::new(
                "web_page.title.missing",
                "页面没有标题，无法抓取网页标题",
            ));
        };
        let title_start = title_start_tag + title_start + 1;
        let Some(title_end) = lower[title_start..].find("</title>") else {
            return Err(ExternalPlatformError::new(
                "web_page.title.missing",
                "页面没有标题，无法抓取网页标题",
            ));
        };
        let title = text[title_start..title_start + title_end].trim();
        if title.is_empty() {
            return Err(ExternalPlatformError::new(
                "web_page.title.missing",
                "页面没有标题，无法抓取网页标题",
            ));
        }
        let mut title = title.to_owned();
        if title.chars().count() > 256 {
            title = title.chars().take(256).collect();
        }
        Ok(Some(title))
    }

    pub fn browser_capture_tab(
        &self,
        browser: &ExternalIndexV2BrowserKind,
    ) -> Result<Option<browser_bridge::BridgeCapture>, &'static str> {
        Ok(self.browser_bridge.take_capture(Self::browser_key(browser)))
    }

    pub fn browser_capture_pairing(&self) -> Result<(u16, String), &'static str> {
        self.browser_bridge.ensure_started()?;
        self.browser_bridge.pairing_info()
    }

    fn browser_key(browser: &ExternalIndexV2BrowserKind) -> &'static str {
        match browser {
            ExternalIndexV2BrowserKind::Chrome => "chrome",
            ExternalIndexV2BrowserKind::Edge => "edge",
            ExternalIndexV2BrowserKind::Firefox => "firefox",
        }
    }

    // ------------------------------------------------------------------
    // Shared helpers.
    // ------------------------------------------------------------------

    fn insert_login_session(&self, session: LoginSession) -> ExternalPlatformResult<String> {
        // Replacing a login generation must be serialized with credential
        // commit/cancel/logout so an older poll cannot pass its authority check
        // and persist after this newer session has been issued.
        let _credential_guard = self.credential_mutations.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.credential_store_unavailable",
                "登录会话更新服务暂时不可用",
            )
        })?;
        let session_id = random_session_id();
        let mut sessions = self.login_sessions.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.login_session_unavailable",
                "登录会话服务暂时不可用",
            )
        })?;
        let now = now_unix_ms();
        let replaced_session_ids = sessions
            .iter()
            .filter(|(_, existing)| {
                existing.expires_at_unix_ms <= now
                    || (existing.owner_id == session.owner_id
                        && existing.module_id == session.module_id
                        && existing.provider == session.provider)
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for replaced_session_id in &replaced_session_ids {
            sessions.remove(replaced_session_id);
        }
        sessions.insert(session_id.clone(), session);
        drop(sessions);
        if let Ok(mut clients) = self.netease_login_clients.lock() {
            for replaced_session_id in replaced_session_ids {
                clients.remove(&replaced_session_id);
            }
        }
        Ok(session_id)
    }

    fn peek_login_session(
        &self,
        owner_id: &str,
        module_id: &str,
        provider: Option<&str>,
        session_id: &str,
    ) -> Option<LoginSession> {
        let mut sessions = self.login_sessions.lock().ok()?;
        let expired = sessions
            .get(session_id)
            .map(|session| session.expires_at_unix_ms <= now_unix_ms())
            .unwrap_or(false);
        if expired {
            sessions.remove(session_id);
            drop(sessions);
            if let Ok(mut clients) = self.netease_login_clients.lock() {
                clients.remove(session_id);
            }
            return None;
        }
        sessions
            .get(session_id)
            .filter(|session| {
                session.owner_id == owner_id
                    && session.module_id == module_id
                    && session.provider.as_deref() == provider
            })
            .cloned()
    }

    fn update_qq_login_session_cookies(
        &self,
        owner_id: &str,
        session_id: &str,
        cookie_header: String,
    ) -> ExternalPlatformResult<()> {
        let mut sessions = self.login_sessions.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.login_session_unavailable",
                "QQ 登录会话服务暂时不可用",
            )
        })?;
        let session = sessions.get_mut(session_id).ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.login_session_expired",
                "QQ 登录会话不存在或已过期",
            )
        })?;
        if session.expires_at_unix_ms <= now_unix_ms()
            || session.owner_id != owner_id
            || session.module_id != NETMUSIC_MODULE_ID
            || session.provider.as_deref() != Some(NETMUSIC_QQ_CHANNEL)
        {
            return Err(ExternalPlatformError::new(
                "external_platform.login_session_authority_lost",
                "QQ 登录会话已取消或被新会话替代",
            ));
        }
        let LoginSessionKind::Qq {
            cookie_header: current,
            ..
        } = &mut session.kind
        else {
            return Err(ExternalPlatformError::new(
                "external_platform.login_session_invalid",
                "QQ 登录会话类型不匹配",
            ));
        };
        *current = cookie_header;
        Ok(())
    }

    fn remove_login_session(&self, session_id: &str) {
        if let Ok(mut sessions) = self.login_sessions.lock() {
            sessions.remove(session_id);
        }
        if let Ok(mut clients) = self.netease_login_clients.lock() {
            clients.remove(session_id);
        }
    }

    fn insert_netease_login_session(
        &self,
        session: LoginSession,
        client: netease_music::NeteaseMusicClient,
    ) -> ExternalPlatformResult<String> {
        let _credential_guard = self.credential_mutations.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.credential_store_unavailable",
                "网易云登录会话更新服务暂时不可用",
            )
        })?;
        let session_id = random_session_id();
        let mut sessions = self.login_sessions.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.login_session_unavailable",
                "网易云登录会话暂时不可用",
            )
        })?;
        let mut clients = self.netease_login_clients.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.login_session_unavailable",
                "网易云登录会话暂时不可用",
            )
        })?;
        let now = now_unix_ms();
        let replaced_session_ids = sessions
            .iter()
            .filter(|(_, existing)| {
                existing.expires_at_unix_ms <= now
                    || (existing.owner_id == session.owner_id
                        && existing.module_id == session.module_id
                        && existing.provider == session.provider)
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for replaced_session_id in replaced_session_ids {
            sessions.remove(&replaced_session_id);
            clients.remove(&replaced_session_id);
        }
        sessions.insert(session_id.clone(), session);
        clients.insert(
            session_id.clone(),
            NeteaseLoginClientState {
                client,
                poll_in_flight: false,
            },
        );
        Ok(session_id)
    }

    fn begin_netease_login_poll(
        &self,
        session_id: &str,
    ) -> ExternalPlatformResult<netease_music::NeteaseMusicClient> {
        let mut clients = self.netease_login_clients.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.login_session_unavailable",
                "网易云登录会话暂时不可用",
            )
        })?;
        let state = clients.get_mut(session_id).ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.login_session_expired",
                "网易云登录会话不存在或已过期",
            )
        })?;
        if state.poll_in_flight {
            return Err(ExternalPlatformError::new(
                "external_platform.login_poll_in_flight",
                "网易云登录轮询仍在进行",
            ));
        }
        state.poll_in_flight = true;
        Ok(state.client.clone())
    }

    fn finish_netease_login_poll(&self, session_id: &str) {
        if let Ok(mut clients) = self.netease_login_clients.lock() {
            if let Some(state) = clients.get_mut(session_id) {
                state.poll_in_flight = false;
            }
        }
    }

    fn login_session_is_current(
        &self,
        owner_id: &str,
        module_id: &str,
        provider: Option<&str>,
        session_id: &str,
    ) -> ExternalPlatformResult<bool> {
        let sessions = self.login_sessions.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.login_session_unavailable",
                "登录会话服务暂时不可用",
            )
        })?;
        Ok(sessions.get(session_id).is_some_and(|session| {
            session.expires_at_unix_ms > now_unix_ms()
                && session.owner_id == owner_id
                && session.module_id == module_id
                && session.provider.as_deref() == provider
        }))
    }

    fn begin_login_poll(&self, session_id: &str) -> ExternalPlatformResult<()> {
        let mut in_flight = self.login_polls_in_flight.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.login_session_unavailable",
                "登录轮询服务暂时不可用",
            )
        })?;
        if !in_flight.insert(session_id.to_owned()) {
            return Err(ExternalPlatformError::new(
                "external_platform.login_poll_in_flight",
                "该登录会话仍在轮询中",
            ));
        }
        Ok(())
    }

    fn finish_login_poll(&self, session_id: &str) {
        if let Ok(mut in_flight) = self.login_polls_in_flight.lock() {
            in_flight.remove(session_id);
        }
    }

    fn invalidate_login_session(
        &self,
        owner_id: &str,
        module_id: &str,
        provider: Option<&str>,
        session_id: &str,
    ) -> ExternalPlatformResult<()> {
        let mut sessions = self.login_sessions.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.login_session_unavailable",
                "登录会话服务暂时不可用",
            )
        })?;
        let is_current = sessions.get(session_id).is_some_and(|session| {
            session.expires_at_unix_ms > now_unix_ms()
                && session.owner_id == owner_id
                && session.module_id == module_id
                && session.provider.as_deref() == provider
        });
        if !is_current {
            return Err(ExternalPlatformError::new(
                "external_platform.login_session_expired",
                "登录会话不存在、已过期或不属于当前登录范围",
            ));
        }
        sessions.remove(session_id);
        drop(sessions);
        self.netease_login_clients
            .lock()
            .map_err(|_| {
                ExternalPlatformError::new(
                    "external_platform.login_session_unavailable",
                    "登录会话服务暂时不可用",
                )
            })?
            .remove(session_id);
        Ok(())
    }

    fn invalidate_login_scope(
        &self,
        owner_id: &str,
        module_id: &str,
        provider: Option<&str>,
    ) -> ExternalPlatformResult<()> {
        let mut sessions = self.login_sessions.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.login_session_unavailable",
                "登录会话服务暂时不可用",
            )
        })?;
        let removed = sessions
            .iter()
            .filter(|(_, session)| {
                session.owner_id == owner_id
                    && session.module_id == module_id
                    && session.provider.as_deref() == provider
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for session_id in &removed {
            sessions.remove(session_id);
        }
        drop(sessions);
        let mut clients = self.netease_login_clients.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.login_session_unavailable",
                "登录会话服务暂时不可用",
            )
        })?;
        for session_id in removed {
            clients.remove(&session_id);
        }
        Ok(())
    }

    fn load_credential(&self, reference: &str) -> ExternalPlatformResult<Option<String>> {
        use yichen_identity::{
            ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind,
        };
        let Ok(reference) = ProtectedSecretRef::new(reference) else {
            return Err(ExternalPlatformError::new(
                "external_platform.credential_reference_invalid",
                "凭据引用无效",
            ));
        };
        match self.secret_store.load(&reference) {
            Ok(secret) => String::from_utf8(secret.expose().to_vec())
                .ok()
                .map(Some)
                .ok_or_else(|| {
                    ExternalPlatformError::new(
                        "external_platform.credential_invalid",
                        "凭据格式无效",
                    )
                }),
            Err(error) => match error.kind() {
                ProtectedSecretStoreErrorKind::NotFound => Ok(None),
                ProtectedSecretStoreErrorKind::InvalidSecret => Err(ExternalPlatformError::new(
                    "external_platform.credential_invalid",
                    "凭据已损坏，请重新登录",
                )),
                ProtectedSecretStoreErrorKind::Unavailable
                | ProtectedSecretStoreErrorKind::ResourceExhausted
                | ProtectedSecretStoreErrorKind::AlreadyExists => Err(ExternalPlatformError::new(
                    "external_platform.credential_store_unavailable",
                    "Windows 凭据管理器暂时不可用",
                )),
            },
        }
    }

    fn save_credential(&self, reference: &str, payload: &str) -> ExternalPlatformResult<()> {
        let _credential_guard = self.credential_mutations.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.credential_store_unavailable",
                "凭据更新服务暂时不可用",
            )
        })?;
        self.save_credential_unlocked(reference, payload)
    }

    fn save_credential_unlocked(
        &self,
        reference: &str,
        payload: &str,
    ) -> ExternalPlatformResult<()> {
        use yichen_identity::{ProtectedSecretRef, SecretBytes};
        let Ok(reference) = ProtectedSecretRef::new(reference) else {
            return Err(ExternalPlatformError::new(
                "external_platform.credential_reference_invalid",
                "凭据引用无效",
            ));
        };
        let secret = SecretBytes::from_bytes(payload.as_bytes().to_vec()).map_err(|_| {
            ExternalPlatformError::new("external_platform.credential_invalid", "凭据编码失败")
        })?;
        self.secret_store
            .store_replace(&reference, &secret)
            .map_err(|_| {
                ExternalPlatformError::new(
                    "external_platform.credential_store_failed",
                    "无法保存凭据到 Windows 凭据管理器",
                )
            })
    }

    fn delete_credential(&self, reference: &str) -> ExternalPlatformResult<()> {
        use yichen_identity::{
            ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind,
        };
        let Ok(reference) = ProtectedSecretRef::new(reference) else {
            return Err(ExternalPlatformError::new(
                "external_platform.credential_reference_invalid",
                "凭据引用无效",
            ));
        };
        match self.secret_store.delete(&reference) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => Ok(()),
            Err(_) => Err(ExternalPlatformError::new(
                "external_platform.credential_store_unavailable",
                "Windows 凭据管理器暂时不可用",
            )),
        }
    }
}

/// Runs the synchronous external-index imports on a blocking thread.
///
/// The PostgreSQL store uses a synchronous ``postgres::Client``; calling it
/// (or dropping it) from inside a Tokio worker panics with
/// ``Cannot start a runtime from within a runtime``. Network discovery stays
/// on the async executor, but the whole import loop is moved to a dedicated
/// blocking thread. Individual malformed candidates are recorded as skipped;
/// the returned counters let Bilibili's refresh keep its
/// “all writes failed” error while music channels keep their per-item
/// behavior.
async fn run_storage_imports(
    cover_cache: DesktopExternalCoverCacheState,
    store: Arc<PostgresExternalCollectionStore>,
    owner_id: &str,
    module_id: &str,
    candidates: Vec<ExternalIndexV2ImportCandidate>,
    sources: Vec<ExternalIndexV2ImportSourceSummary>,
    mut skipped_items: Vec<ExternalIndexV2Skipped>,
) -> ExternalPlatformResult<(
    Vec<ExternalIndexV2Entry>,
    Vec<ExternalIndexV2Skipped>,
    usize,
    bool,
)> {
    let owner_id = owner_id.to_owned();
    let module_id = module_id.to_owned();
    let cover_owner_id = owner_id.clone();
    let cover_module_id = module_id.clone();
    let cover_store = Arc::clone(&store);
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let mut imported = Vec::new();
        let mut any_success = false;
        let mut storage_failures = 0_usize;
        for batch in candidates.chunks(yichen_contracts::EXTERNAL_INDEX_V2_MAX_CANDIDATES) {
            let request = ExternalIndexV2ImportRequest {
                module_id: module_id.clone(),
                candidates: batch.to_vec(),
            };
            match store.external_index_v2_import(&owner_id, &request) {
                Ok(result) => {
                    any_success =
                        any_success || !result.created.is_empty() || !result.existing.is_empty();
                    imported.extend(result.created);
                    imported.extend(result.existing);
                    skipped_items.extend(result.skipped);
                }
                Err(error) => {
                    if matches!(
                        error.kind(),
                        ExternalCollectionErrorKind::StorageUnavailable
                            | ExternalCollectionErrorKind::StorageIntegrity
                            | ExternalCollectionErrorKind::NetworkUnavailable
                            | ExternalCollectionErrorKind::NetworkTimeout
                            | ExternalCollectionErrorKind::NetworkResponseInvalid
                            | ExternalCollectionErrorKind::NetworkPolicyViolation
                    ) {
                        storage_failures += batch.len();
                    }
                    for candidate in batch {
                        skipped_items
                            .push(skipped(&candidate.remote_id, &format!("storage: {error}")));
                    }
                }
            }
        }
        if let Err(error) =
            store.external_index_v2_record_import_sources(&owner_id, &module_id, &sources)
        {
            for source in &sources {
                skipped_items.push(skipped(
                    &source.remote_source_id,
                    &format!("来源记录保存失败: {error}"),
                ));
            }
        }
        (imported, skipped_items, storage_failures, any_success)
    })
    .await
    .map_err(|_| {
        ExternalPlatformError::new(
            "external_platform.storage_worker_failed",
            "外部资源存储工作线程不可用，引入未能写入外部索引。",
        )
    })?;
    let (imported, skipped_items, storage_failures, any_success) = outcome;
    let imported = finalize_imported_covers_with_cache(
        &cover_cache,
        cover_store,
        &cover_owner_id,
        &cover_module_id,
        imported,
    )
    .await;
    Ok((imported, skipped_items, storage_failures, any_success))
}

async fn finalize_imported_covers_with_cache(
    cover_cache: &DesktopExternalCoverCacheState,
    store: Arc<PostgresExternalCollectionStore>,
    owner_id: &str,
    module_id: &str,
    entries: Vec<ExternalIndexV2Entry>,
) -> Vec<ExternalIndexV2Entry> {
    let mut position_by_id: HashMap<u64, usize> = HashMap::new();
    let mut latest_entries: Vec<ExternalIndexV2Entry> = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Some(position) = position_by_id.get(&entry.module_resource_id).copied() {
            let current = &mut latest_entries[position];
            if entry.row_revision >= current.row_revision {
                *current = entry;
            }
        } else {
            position_by_id.insert(entry.module_resource_id, latest_entries.len());
            latest_entries.push(entry);
        }
    }
    let entries = latest_entries;
    let providers = entries
        .iter()
        .filter_map(|entry| {
            crate::external_cover_cache::canonical_cover_provider(
                module_id,
                entry.remote_provider.as_deref(),
            )
        })
        .map(str::to_owned)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let Ok(_scope_guards) = cover_cache.lock_scopes(owner_id, &providers).await else {
        return entries;
    };
    let refs = cover_cache
        .persist_imported_covers(owner_id, module_id, &entries)
        .await;
    let imported_identities = entries
        .iter()
        .map(|entry| {
            (
                entry.module_resource_id,
                (
                    entry.row_revision,
                    entry.remote_provider.clone(),
                    entry.remote_id.clone(),
                ),
            )
        })
        .collect::<HashMap<_, _>>();
    let attachments = refs
        .into_iter()
        .filter_map(|(id, cover_ref)| {
            imported_identities
                .get(&id)
                .map(|(row_revision, remote_provider, remote_id)| {
                    (
                        id,
                        *row_revision,
                        remote_provider.clone(),
                        remote_id.clone(),
                        cover_ref,
                    )
                })
        })
        .collect::<Vec<_>>();
    if attachments.is_empty() {
        return entries;
    }
    let attachment_refs = attachments
        .iter()
        .map(|(id, _, _, _, cover_ref)| (*id, cover_ref.clone()))
        .collect::<HashMap<_, _>>();
    let owner = owner_id.to_owned();
    let module = module_id.to_owned();
    let attached = tauri::async_runtime::spawn_blocking(move || {
        let mut attached = Vec::new();
        for batch in attachments.chunks(yichen_contracts::EXTERNAL_INDEX_V2_MAX_CANDIDATES) {
            let Ok(batch_attached) =
                store.external_index_v2_replace_cover_refs(&owner, &module, batch)
            else {
                break;
            };
            attached.extend(batch_attached);
        }
        attached
    })
    .await;
    let Ok(attached) = attached else {
        return entries;
    };
    let attached = attached.into_iter().collect::<HashSet<_>>();
    entries
        .into_iter()
        .map(|mut entry| {
            if attached.contains(&entry.module_resource_id) {
                entry.cover_ref = attachment_refs.get(&entry.module_resource_id).cloned();
            }
            entry
        })
        .collect()
}

pub fn qr_matrix_for_content(content: &str) -> Vec<Vec<bool>> {
    let Ok(code) = qrcode::QrCode::new(content.as_bytes()) else {
        return Vec::new();
    };
    let size = code.width();
    let mut matrix = Vec::with_capacity(size);
    for y in 0..size {
        let mut row = Vec::with_capacity(size);
        for x in 0..size {
            row.push(code[(x, y)] == qrcode::Color::Dark);
        }
        matrix.push(row);
    }
    matrix
}

fn random_session_id() -> String {
    let mut bytes = [0_u8; 16];
    if getrandom::fill(&mut bytes).is_ok() {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    } else {
        format!("{:x}{:x}", now_unix_ms(), std::process::id())
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(0))
        .unwrap_or(0)
}

fn netmusic_module_descriptor() -> ExternalIndexV2ModuleDescriptor {
    ExternalIndexV2ModuleDescriptor {
        module_id: NETMUSIC_MODULE_ID.to_owned(),
        display_name: "网络音乐".to_owned(),
        channels: vec![
            ExternalIndexV2ChannelDescriptor {
                channel_id: NETMUSIC_NETEASE_CHANNEL.to_owned(),
                display_name: "网易云音乐".to_owned(),
            },
            ExternalIndexV2ChannelDescriptor {
                channel_id: NETMUSIC_QQ_CHANNEL.to_owned(),
                display_name: "QQ 音乐".to_owned(),
            },
            ExternalIndexV2ChannelDescriptor {
                channel_id: NETMUSIC_KUGOU_CHANNEL.to_owned(),
                display_name: "酷狗音乐".to_owned(),
            },
        ],
        resource_kinds: vec![ExternalIndexV2ResourceKindDescriptor {
            resource_kind: "music_song".to_owned(),
            display_name: "歌曲".to_owned(),
            usage_pipeline: Some(ExternalIndexV2UsagePipeline::Audio),
        }],
        source_fields: vec![
            field("name", "歌曲名称"),
            field("cover_url", "封面来源"),
            field("album", "专辑"),
            field("duration_seconds", "时长（秒）"),
            field("artist", "歌手"),
            field("lyrics_lrc", "歌词"),
            field("lyrics_tlrc", "翻译歌词"),
        ],
    }
}

fn bilibili_module_descriptor() -> ExternalIndexV2ModuleDescriptor {
    ExternalIndexV2ModuleDescriptor {
        module_id: BILIBILI_MODULE_ID.to_owned(),
        display_name: "Bilibili".to_owned(),
        channels: vec![ExternalIndexV2ChannelDescriptor {
            channel_id: "bilibili".to_owned(),
            display_name: "Bilibili".to_owned(),
        }],
        resource_kinds: vec![
            ExternalIndexV2ResourceKindDescriptor {
                resource_kind: "video".to_owned(),
                display_name: "视频".to_owned(),
                usage_pipeline: Some(ExternalIndexV2UsagePipeline::Video),
            },
            ExternalIndexV2ResourceKindDescriptor {
                resource_kind: "column".to_owned(),
                display_name: "专栏".to_owned(),
                usage_pipeline: Some(ExternalIndexV2UsagePipeline::Web),
            },
        ],
        source_fields: vec![
            field("title", "标题"),
            field("cover_url", "封面来源"),
            field("upper", "UP 主"),
            field("description", "简介"),
            field("duration_seconds", "时长（秒）"),
            field("pub_time_unix_ms", "发布时间"),
            field("bvid", "BV 号"),
        ],
    }
}

fn web_page_module_descriptor() -> ExternalIndexV2ModuleDescriptor {
    ExternalIndexV2ModuleDescriptor {
        module_id: WEB_PAGE_MODULE_ID.to_owned(),
        display_name: "网页".to_owned(),
        channels: Vec::new(),
        resource_kinds: vec![ExternalIndexV2ResourceKindDescriptor {
            resource_kind: "web_page".to_owned(),
            display_name: "网页".to_owned(),
            usage_pipeline: Some(ExternalIndexV2UsagePipeline::Web),
        }],
        source_fields: vec![field("title", "网页标题")],
    }
}

fn field(key: &str, display_name: &str) -> ExternalIndexV2SourceFieldDescriptor {
    ExternalIndexV2SourceFieldDescriptor {
        key: key.to_owned(),
        display_name: display_name.to_owned(),
        value_kind: "string".to_owned(),
    }
}

pub(crate) fn candidate(
    resource_kind: &str,
    provider: Option<&str>,
    remote_id: &str,
    canonical_url: Option<String>,
    mechanical_name: &str,
    source_fields: serde_json::Value,
    usage_pipeline: ExternalIndexV2UsagePipeline,
) -> ExternalIndexV2ImportCandidate {
    ExternalIndexV2ImportCandidate {
        resource_kind: resource_kind.to_owned(),
        remote_provider: provider.map(str::to_owned),
        remote_id: remote_id.to_owned(),
        canonical_url,
        mechanical_name: mechanical_name.to_owned(),
        source_fields,
        usage_pipeline,
        remote_status: "active".to_owned(),
    }
}

pub(crate) fn skipped(remote_id: &str, reason: &str) -> ExternalIndexV2Skipped {
    ExternalIndexV2Skipped {
        remote_id: remote_id.to_owned(),
        reason: reason.to_owned(),
    }
}

pub(crate) fn source_summary(
    source_kind: &str,
    remote_source_id: &str,
    title: &str,
    reported_count: u64,
) -> ExternalIndexV2ImportSourceSummary {
    ExternalIndexV2ImportSourceSummary {
        source_kind: source_kind.to_owned(),
        remote_source_id: remote_source_id.to_owned(),
        title: title.to_owned(),
        last_synced_at_unix_ms: Some(now_unix_ms()),
        reported_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    struct TestDirectory(std::path::PathBuf);

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_services() -> (TestDirectory, ExternalPlatformServices) {
        let directory = TestDirectory(std::env::temp_dir().join(format!(
            "yichen-external-platform-test-{}",
            crate::ipc::random_hex(8).expect("random test directory")
        )));
        let services =
            ExternalPlatformServices::new(directory.0.clone()).expect("external services");
        (directory, services)
    }

    fn sample_session(owner_id: &str, expires_in_ms: u64) -> LoginSession {
        LoginSession {
            owner_id: owner_id.to_owned(),
            module_id: NETMUSIC_MODULE_ID.to_owned(),
            provider: Some(NETMUSIC_NETEASE_CHANNEL.to_owned()),
            kind: LoginSessionKind::Netease {
                unikey: "test-unikey".to_owned(),
            },
            expires_at_unix_ms: now_unix_ms() + expires_in_ms,
        }
    }

    #[test]
    fn web_title_reads_small_html_and_case_insensitive_title_tags() {
        let listener = TcpListener::bind("127.0.0.1:0").expect(
            "expected a value in test web title reads small html and case insensitive title tags",
        );
        let address = listener.local_addr().expect(
            "expected a value in test web title reads small html and case insensitive title tags",
        );
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("expected a value in test web title reads small html and case insensitive title tags");
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .expect("expected a value in test web title reads small html and case insensitive title tags");
            let received = stream.read(&mut [0_u8; 4096]).expect("read test request");
            assert!(
                received > 0,
                "test client must send a request before receiving HTML"
            );
            let body = "<HTML><TITLE>Example title</TITLE></HTML>";
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).expect("expected a value in test web title reads small html and case insensitive title tags");
        });
        let (_directory, mut services) = test_services();
        services.http = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .expect("expected a value in test web title reads small html and case insensitive title tags");
        let title = tauri::async_runtime::block_on(
            services.fetch_web_page_title(&format!("http://{address}/")),
        );
        server.join().expect(
            "expected a value in test web title reads small html and case insensitive title tags",
        );
        assert_eq!(title.expect("expected a value in test web title reads small html and case insensitive title tags").as_deref(), Some("Example title"));
    }

    #[test]
    fn web_title_stops_at_prefix_without_waiting_for_large_or_chunked_body_completion() {
        for chunked in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
            let address = listener.local_addr().expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
            let (release, finished) = std::sync::mpsc::channel();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
                stream
                    .set_write_timeout(Some(std::time::Duration::from_secs(3)))
                    .expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
                let received = stream.read(&mut [0_u8; 4096]).expect("read test request");
                assert!(
                    received > 0,
                    "test client must send a request before receiving HTML"
                );
                let mut body = b"<title>Bounded title</title>".to_vec();
                body.resize(1_048_576, b' ');
                let framing = if chunked {
                    "Transfer-Encoding: chunked"
                } else {
                    "Content-Length: 1073741824"
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{framing}\r\nConnection: close\r\n\r\n").expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
                if chunked {
                    write!(stream, "{:x}\r\n", body.len()).expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
                }
                stream.write_all(&body).expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
                if chunked {
                    stream.write_all(b"\r\n").expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
                }
                stream.flush().expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
                // Neither framing completes: reading the whole response must fail this test.
                let _ = finished.recv_timeout(std::time::Duration::from_secs(3));
            });
            let (_directory, mut services) = test_services();
            services.http = reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(2))
                .build()
                .expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
            let title = tauri::async_runtime::block_on(
                services.fetch_web_page_title(&format!("http://{address}/")),
            );
            let _ = release.send(());
            server.join().expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion");
            assert_eq!(title.expect("expected a value in test web title stops at prefix without waiting for large or chunked body completion").as_deref(), Some("Bounded title"));
        }
    }

    #[test]
    fn component_stream_headers_follow_the_selected_provider_pipeline() {
        let bilibili = stream_request_headers_for(
            BILIBILI_MODULE_ID,
            Some("bilibili"),
            Some(ExternalIndexV2UsagePipeline::Video),
        );
        assert!(
            bilibili
                .iter()
                .any(|(name, value)| { name == "Referer" && value == "https://www.bilibili.com/" })
        );
        assert!(bilibili.iter().any(|(name, _)| name == "User-Agent"));

        for provider in [
            NETMUSIC_NETEASE_CHANNEL,
            NETMUSIC_QQ_CHANNEL,
            NETMUSIC_KUGOU_CHANNEL,
        ] {
            let headers = stream_request_headers_for(
                NETMUSIC_MODULE_ID,
                Some(provider),
                Some(ExternalIndexV2UsagePipeline::Audio),
            );
            assert!(headers.iter().any(|(name, _)| name == "User-Agent"));
            assert!(headers.iter().any(|(name, _)| name == "Referer"));
        }

        assert!(
            stream_request_headers_for(
                BILIBILI_MODULE_ID,
                Some("bilibili"),
                Some(ExternalIndexV2UsagePipeline::Web),
            )
            .is_empty()
        );
    }

    #[test]
    fn login_session_peek_keeps_session_until_terminal_removal() {
        let (_directory, services) = test_services();
        let session_id = services
            .insert_login_session(sample_session("person-alpha", 300_000))
            .expect("session");

        let first = services
            .peek_login_session(
                "person-alpha",
                NETMUSIC_MODULE_ID,
                Some(NETMUSIC_NETEASE_CHANNEL),
                &session_id,
            )
            .expect("first peek");
        let second = services
            .peek_login_session(
                "person-alpha",
                NETMUSIC_MODULE_ID,
                Some(NETMUSIC_NETEASE_CHANNEL),
                &session_id,
            )
            .expect("second peek");
        assert_eq!(first.expires_at_unix_ms, second.expires_at_unix_ms);
        assert!(matches!(
            second.kind,
            LoginSessionKind::Netease { unikey, .. } if unikey == "test-unikey"
        ));

        services.remove_login_session(&session_id);
        assert!(
            services
                .peek_login_session(
                    "person-alpha",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    &session_id,
                )
                .is_none()
        );
    }

    #[test]
    fn qq_poll_merges_response_cookies_back_into_the_owner_bound_session() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind QQ poll mock");
        let address = listener.local_addr().expect("QQ poll mock address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept QQ poll");
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).expect("read QQ poll");
            let request = String::from_utf8_lossy(&request[..read]).to_ascii_lowercase();
            assert!(request.contains("cookie: qrsig=qr-seed; pt_client=show-cookie\r\n"));
            let body = "ptuiCB('66','0','','0','pending','')";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nSet-Cookie: pt_login_sig=poll-cookie; Path=/; HttpOnly\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .expect("write QQ poll response");
        });
        let (_directory, services) = test_services();
        let session_id = services
            .insert_login_session(LoginSession {
                owner_id: "person-qq".to_owned(),
                module_id: NETMUSIC_MODULE_ID.to_owned(),
                provider: Some(NETMUSIC_QQ_CHANNEL.to_owned()),
                kind: LoginSessionKind::Qq {
                    qrsig: "qr-seed".to_owned(),
                    cookie_header: "qrsig=qr-seed; pt_client=show-cookie".to_owned(),
                    poll_url: format!("http://{address}/ptqrlogin"),
                },
                expires_at_unix_ms: now_unix_ms() + 300_000,
            })
            .expect("QQ login session");
        let result =
            tauri::async_runtime::block_on(services.qq_login_poll("person-qq", &session_id))
                .expect("QQ poll result");
        server.join().expect("QQ poll mock server");
        assert_eq!(result.status, "pending");

        let session = services
            .peek_login_session(
                "person-qq",
                NETMUSIC_MODULE_ID,
                Some(NETMUSIC_QQ_CHANNEL),
                &session_id,
            )
            .expect("updated QQ login session");
        let LoginSessionKind::Qq { cookie_header, .. } = session.kind else {
            panic!("expected QQ login session");
        };
        assert!(cookie_header.contains("qrsig=qr-seed"));
        assert!(cookie_header.contains("pt_client=show-cookie"));
        assert!(cookie_header.contains("pt_login_sig=poll-cookie"));
    }

    #[test]
    fn login_session_peek_removes_expired_session() {
        let (_directory, services) = test_services();
        let session_id = services
            .insert_login_session(sample_session("person-alpha", 0))
            .expect("session");

        assert!(
            services
                .peek_login_session(
                    "person-alpha",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    &session_id,
                )
                .is_none()
        );
        assert!(
            services
                .peek_login_session(
                    "person-alpha",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    &session_id,
                )
                .is_none()
        );
    }

    #[test]
    fn login_poll_is_single_flight_per_session_and_releases_after_completion() {
        let (_directory, services) = test_services();
        let session_id = services
            .insert_login_session(sample_session("person-alpha", 300_000))
            .expect("session");

        services
            .begin_login_poll(&session_id)
            .expect("first poll owns the session");
        let overlapping = services
            .begin_login_poll(&session_id)
            .expect_err("an overlapping poll must be rejected");
        assert_eq!(overlapping.code, "external_platform.login_poll_in_flight");

        services.finish_login_poll(&session_id);
        services
            .begin_login_poll(&session_id)
            .expect("the next poll can start after completion");
        services.finish_login_poll(&session_id);
    }

    #[test]
    fn login_session_cannot_cross_authenticated_owner_boundary() {
        let (_directory, services) = test_services();
        let session_id = services
            .insert_login_session(sample_session("person-alpha", 300_000))
            .expect("session");

        assert!(
            services
                .peek_login_session(
                    "person-beta",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    &session_id,
                )
                .is_none()
        );
        assert!(
            services
                .peek_login_session(
                    "person-alpha",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_QQ_CHANNEL),
                    &session_id,
                )
                .is_none()
        );
        assert!(
            services
                .peek_login_session(
                    "person-alpha",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    &session_id,
                )
                .is_some()
        );
    }

    #[test]
    fn newer_login_session_invalidates_the_same_owner_provider_generation() {
        let (_directory, services) = test_services();
        let old_session_id = services
            .insert_login_session(sample_session("person-alpha", 300_000))
            .expect("old session");
        let new_session_id = services
            .insert_login_session(sample_session("person-alpha", 300_000))
            .expect("new session");

        assert_ne!(old_session_id, new_session_id);
        assert!(
            services
                .peek_login_session(
                    "person-alpha",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    &old_session_id,
                )
                .is_none()
        );
        assert!(
            services
                .login_session_is_current(
                    "person-alpha",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    &new_session_id,
                )
                .expect("current session")
        );
    }

    #[test]
    fn netease_session_and_stateful_client_replace_as_one_generation() {
        let (_directory, services) = test_services();
        let first = services
            .insert_netease_login_session(
                sample_session("person-alpha", 300_000),
                netease_music::NeteaseMusicClient::new().expect("first client"),
            )
            .expect("first generation");
        let second = services
            .insert_netease_login_session(
                sample_session("person-alpha", 300_000),
                netease_music::NeteaseMusicClient::new().expect("second client"),
            )
            .expect("second generation");

        let sessions = services.login_sessions.lock().expect("sessions");
        let clients = services
            .netease_login_clients
            .lock()
            .expect("netease clients");
        assert!(!sessions.contains_key(&first));
        assert!(!clients.contains_key(&first));
        assert!(sessions.contains_key(&second));
        assert!(clients.contains_key(&second));
    }

    #[test]
    fn login_cancel_invalidates_only_the_authenticated_session_scope() {
        let (_directory, services) = test_services();
        let session_id = services
            .insert_login_session(sample_session("person-alpha", 300_000))
            .expect("session");
        let request = ExternalIndexV2LoginCancelRequest {
            module_id: NETMUSIC_MODULE_ID.to_owned(),
            provider: Some(NETMUSIC_NETEASE_CHANNEL.to_owned()),
            login_session_id: session_id.clone(),
        };

        let wrong_owner = services
            .login_cancel("person-beta", &request)
            .expect_err("another owner cannot cancel the session");
        assert_eq!(wrong_owner.code, "external_platform.login_session_expired");
        assert!(
            services
                .login_session_is_current(
                    "person-alpha",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    &session_id,
                )
                .expect("session state")
        );

        services
            .login_cancel("person-alpha", &request)
            .expect("cancel current session");
        assert!(
            !services
                .login_session_is_current(
                    "person-alpha",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    &session_id,
                )
                .expect("cancelled session state")
        );
    }

    #[test]
    fn login_cancel_rejects_provider_mismatch_without_invalidating_session() {
        let (_directory, services) = test_services();
        let session_id = services
            .insert_login_session(sample_session("person-alpha", 300_000))
            .expect("session");
        let request = ExternalIndexV2LoginCancelRequest {
            module_id: NETMUSIC_MODULE_ID.to_owned(),
            provider: Some(NETMUSIC_QQ_CHANNEL.to_owned()),
            login_session_id: session_id.clone(),
        };

        let mismatch = services
            .login_cancel("person-alpha", &request)
            .expect_err("provider mismatch must fail closed");
        assert_eq!(mismatch.code, "external_platform.login_session_expired");
        assert!(
            services
                .login_session_is_current(
                    "person-alpha",
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    &session_id,
                )
                .expect("original session remains current")
        );
    }

    #[test]
    fn credential_references_are_stable_and_owner_scoped_without_leaking_owner_id() {
        use yichen_identity::ProtectedSecretRef;

        let first = owner_scoped_credential_reference(
            netease::CREDENTIAL_REFERENCE,
            "person-alpha@example.test",
        );
        let repeated = owner_scoped_credential_reference(
            netease::CREDENTIAL_REFERENCE,
            "person-alpha@example.test",
        );
        let second = owner_scoped_credential_reference(
            netease::CREDENTIAL_REFERENCE,
            "person-beta@example.test",
        );

        assert_eq!(first, repeated);
        assert_ne!(first, second);
        assert!(!first.contains("person-alpha"));
        ProtectedSecretRef::new(first).expect("scoped reference must remain valid");
        ProtectedSecretRef::new(second).expect("scoped reference must remain valid");
    }
}
