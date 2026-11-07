//! Bilibili adapter.
//!
//! Protocol reference: Fenglin-Maple/star-owner (main) + Bilibili web API.
//! Login uses the passport QR API (no WebView profile dependency).

use std::{collections::HashSet, io::Read, sync::Arc};

use flate2::read::{DeflateDecoder, ZlibDecoder};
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
    BILIBILI_MODULE_ID, ExternalPlatformError, ExternalPlatformResult, ExternalPlatformServices,
    LoginSession, LoginSessionKind, candidate, now_unix_ms, qr_matrix_for_content, skipped,
    source_summary,
};

pub const CREDENTIAL_REFERENCE: &str = "external.bilibili.v1";

struct BilibiliPollGuard<'a> {
    services: &'a ExternalPlatformServices,
    session_id: &'a str,
}

impl Drop for BilibiliPollGuard<'_> {
    fn drop(&mut self) {
        self.services.finish_login_poll(self.session_id);
    }
}

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";
const BILIBILI_DANMAKU_MAX_ENCODED_BYTES: usize = 16 * 1024 * 1024;
const BILIBILI_DANMAKU_MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn bilibili_stream_request_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".to_owned(), USER_AGENT.to_owned()),
        ("Referer".to_owned(), "https://www.bilibili.com/".to_owned()),
        ("Origin".to_owned(), "https://www.bilibili.com".to_owned()),
        ("Accept".to_owned(), "*/*".to_owned()),
    ]
}
const WBI_TABLE: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19, 29,
    28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4, 22, 25,
    54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

#[derive(Clone, Debug, Default)]
pub struct BilibiliCredential {
    pub cookie: String,
    pub account_name: Option<String>,
    pub uid: Option<String>,
}

impl BilibiliCredential {
    fn from_json(value: &Value) -> Self {
        Self {
            cookie: json_str(value, &["cookie"]).unwrap_or_default(),
            account_name: json_str(value, &["account_name"]),
            uid: json_str(value, &["uid"]),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "cookie": self.cookie,
            "account_name": self.account_name,
            "uid": self.uid,
        })
    }
}

impl ExternalPlatformServices {
    pub(crate) async fn bilibili_danmaku_xml(
        &self,
        owner_id: &str,
        cid: u64,
    ) -> ExternalPlatformResult<Vec<u8>> {
        let credential = self.bilibili_load_credential(owner_id)?;
        let url = format!("https://api.bilibili.com/x/v1/dm/list.so?oid={cid}");
        bilibili_danmaku_xml_request(&self.bilibili_danmaku_http, &url, &credential.cookie).await
    }

    async fn bilibili_get(&self, url: &str, cookie: Option<&str>) -> ExternalPlatformResult<Value> {
        let mut request = self
            .http
            .get(url)
            .header("User-Agent", USER_AGENT)
            .header("Referer", "https://www.bilibili.com/")
            .header("Origin", "https://www.bilibili.com")
            .header("Sec-Fetch-Site", "same-site")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Dest", "empty")
            .header("Accept", "application/json, text/plain, */*");
        if let Some(cookie) = cookie {
            if !cookie.is_empty() {
                request = request.header("Cookie", cookie);
            }
        }
        let response = request.send().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.bilibili_network", error.to_string())
        })?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.bilibili_network", error.to_string())
        })?;
        if !status.is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.bilibili_http_error",
                format!("Bilibili 接口返回 HTTP {status}"),
            ));
        }
        serde_json::from_slice(&bytes).map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.bilibili_response_invalid",
                "Bilibili 接口响应无法解析",
            )
        })
    }

    async fn bilibili_get_with_cookies(
        &self,
        url: &str,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<(Value, Vec<String>)> {
        let mut request = self
            .http
            .get(url)
            .header("User-Agent", USER_AGENT)
            .header("Referer", "https://www.bilibili.com/")
            .header("Origin", "https://www.bilibili.com")
            .header("Sec-Fetch-Site", "same-site")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Dest", "empty")
            .header("Accept", "application/json, text/plain, */*");
        if let Some(cookie) = cookie {
            if !cookie.is_empty() {
                request = request.header("Cookie", cookie);
            }
        }
        let response = request.send().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.bilibili_network", error.to_string())
        })?;
        let set_cookies = extract_set_cookie_headers(&response);
        let status = response.status();
        let bytes = response.bytes().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.bilibili_network", error.to_string())
        })?;
        if !status.is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.bilibili_http_error",
                format!("Bilibili 接口返回 HTTP {status}"),
            ));
        }
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Ok((body, set_cookies))
    }

    fn bilibili_load_credential(
        &self,
        owner_id: &str,
    ) -> ExternalPlatformResult<BilibiliCredential> {
        let reference = super::owner_scoped_credential_reference(CREDENTIAL_REFERENCE, owner_id);
        match self.load_credential(&reference)? {
            Some(payload) => serde_json::from_str::<Value>(&payload)
                .map(|value| BilibiliCredential::from_json(&value))
                .map_err(|_| {
                    ExternalPlatformError::new(
                        "external_platform.credential_invalid",
                        "Bilibili 凭据格式无效",
                    )
                }),
            None => Ok(BilibiliCredential::default()),
        }
    }

    fn bilibili_save_credential(
        &self,
        owner_id: &str,
        credential: &BilibiliCredential,
    ) -> ExternalPlatformResult<()> {
        let reference = super::owner_scoped_credential_reference(CREDENTIAL_REFERENCE, owner_id);
        self.save_credential(&reference, &credential.to_json().to_string())
    }

    fn bilibili_commit_login_credential(
        &self,
        owner_id: &str,
        session_id: &str,
        credential: &BilibiliCredential,
    ) -> ExternalPlatformResult<()> {
        let _credential_guard = self.credential_mutations.lock().map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.credential_store_unavailable",
                "凭据更新服务暂时不可用",
            )
        })?;
        if !self.login_session_is_current(
            owner_id,
            BILIBILI_MODULE_ID,
            Some("bilibili"),
            session_id,
        )? {
            return Err(ExternalPlatformError::new(
                "external_platform.login_session_authority_lost",
                "Bilibili 登录会话已取消或被新会话替代",
            ));
        }
        let reference = super::owner_scoped_credential_reference(CREDENTIAL_REFERENCE, owner_id);
        self.save_credential_unlocked(&reference, &credential.to_json().to_string())
    }

    pub(crate) async fn bilibili_login_status(
        &self,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStatusResult> {
        let credential = self.bilibili_load_credential(owner_id)?;
        if credential.cookie.is_empty() {
            return Ok(ExternalIndexV2LoginStatusResult {
                logged_in: false,
                account_name: None,
                expires_at_unix_ms: None,
            });
        }
        // A non-empty cookie alone is not proof of login: device cookies
        // (buvid3/buvid4) also make the cookie string non-empty. Only a
        // successful `nav` call counts as logged in.
        if let Ok(body) = self
            .bilibili_get(
                "https://api.bilibili.com/x/web-interface/nav",
                Some(&credential.cookie),
            )
            .await
            && json_i64(&body, &["code"]) == Some(0)
        {
            return Ok(ExternalIndexV2LoginStatusResult {
                logged_in: true,
                account_name: json_str(&body, &["data", "uname"]),
                expires_at_unix_ms: None,
            });
        }
        Ok(ExternalIndexV2LoginStatusResult {
            logged_in: false,
            account_name: None,
            expires_at_unix_ms: None,
        })
    }

    pub(crate) async fn bilibili_login_start(
        &self,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStartResult> {
        // The web flow first obtains device cookies (buvid3/buvid4) and sends
        // them with every QR request. Without them Bilibili risk control may
        // still accept `nav` (so login looks successful) while rejecting
        // playurl with -412/-403, which the player surfaces as auth_required.
        let buvid_cookie = self.bilibili_buvid_cookie().await.unwrap_or_default();
        let cookie = buvid_cookie.clone();
        let body = self
            .bilibili_get(
                "https://passport.bilibili.com/x/passport-login/web/qrcode/generate",
                if buvid_cookie.is_empty() {
                    None
                } else {
                    Some(&buvid_cookie)
                },
            )
            .await?;
        if json_i64(&body, &["code"]) != Some(0) {
            return Err(ExternalPlatformError::new(
                "external_platform.bilibili_login_failed",
                "Bilibili 二维码生成失败",
            ));
        }
        let qr_content = json_str(&body, &["data", "url"]).ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.bilibili_login_failed",
                "Bilibili 二维码地址为空",
            )
        })?;
        let qrcode_key = json_str(&body, &["data", "qrcode_key"]).ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.bilibili_login_failed",
                "Bilibili 二维码 key 为空",
            )
        })?;
        let expires_at_unix_ms = now_unix_ms() + 300_000;
        let session_id = self.insert_login_session(LoginSession {
            owner_id: owner_id.to_owned(),
            module_id: BILIBILI_MODULE_ID.to_owned(),
            provider: Some("bilibili".to_owned()),
            kind: LoginSessionKind::Bilibili { qrcode_key, cookie },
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

    pub(crate) async fn bilibili_login_poll(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginPollResult> {
        let session = self
            .peek_login_session(owner_id, BILIBILI_MODULE_ID, Some("bilibili"), session_id)
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.login_session_expired",
                    "登录会话不存在或已过期",
                )
            })?;
        let LoginSessionKind::Bilibili { qrcode_key, cookie } = session.kind else {
            self.remove_login_session(session_id);
            return Err(ExternalPlatformError::new(
                "external_platform.login_session_invalid",
                "登录会话类型不匹配",
            ));
        };
        self.begin_login_poll(session_id)?;
        let _poll_guard = BilibiliPollGuard {
            services: self,
            session_id,
        };
        let url = format!(
            "https://passport.bilibili.com/x/passport-login/web/qrcode/poll?qrcode_key={qrcode_key}"
        );
        let (body, set_cookies) = self
            .bilibili_get_with_cookies(
                &url,
                if cookie.is_empty() {
                    None
                } else {
                    Some(&cookie)
                },
            )
            .await?;
        let merged_cookie = merge_cookie_header(&cookie, &set_cookies);
        // The outer `code` is the API envelope status and is always 0 on the
        // web QR poll endpoint; the QR state lives in `data.code`.
        let poll_code = json_i64(&body, &["data", "code"])
            .or_else(|| json_i64(&body, &["code"]))
            .unwrap_or(-1);
        match poll_code {
            0 => {
                let pairs = merged_cookie
                    .split(';')
                    .filter_map(|part| {
                        let part = part.trim();
                        let (key, value) = part.split_once('=')?;
                        let key = key.trim();
                        let value = value.trim();
                        if key.is_empty() || value.is_empty() {
                            None
                        } else {
                            Some((key.to_owned(), value.to_owned()))
                        }
                    })
                    .collect::<Vec<_>>();
                let has_sessdata = pairs
                    .iter()
                    .any(|(key, _)| key.eq_ignore_ascii_case("SESSDATA"));
                if pairs.is_empty() || !has_sessdata {
                    self.remove_login_session(session_id);
                    return Err(ExternalPlatformError::new(
                        "external_platform.bilibili_login_failed",
                        "扫码成功但未返回登录 Cookie",
                    ));
                }
                let cookie = merged_cookie;
                let uid = pairs
                    .iter()
                    .find(|(key, _)| key == "DedeUserID")
                    .map(|(_, value)| value.clone());
                let credential = BilibiliCredential {
                    cookie,
                    account_name: None,
                    uid,
                };
                self.bilibili_commit_login_credential(owner_id, session_id, &credential)?;
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "success".to_owned(),
                    account_name: credential.account_name,
                    message: Some("登录成功".to_owned()),
                })
            }
            86038 => {
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "expired".to_owned(),
                    account_name: None,
                    message: Some("二维码已过期".to_owned()),
                })
            }
            86090 => Ok(ExternalIndexV2LoginPollResult {
                status: "scanned".to_owned(),
                account_name: None,
                message: Some("已扫码，请在手机上确认".to_owned()),
            }),
            86101 => Ok(ExternalIndexV2LoginPollResult {
                status: "pending".to_owned(),
                account_name: None,
                message: Some("等待扫码…".to_owned()),
            }),
            code => {
                self.remove_login_session(session_id);
                let message = json_str(&body, &["data", "message"])
                    .or_else(|| json_str(&body, &["message"]))
                    .unwrap_or_else(|| "未知状态".to_owned());
                eprintln!("[bilibili-login] terminal poll code={code} message={message}");
                Err(ExternalPlatformError::new(
                    "external_platform.bilibili_login_status_unknown",
                    format!("Bilibili 登录返回未识别状态 {code}: {message}"),
                ))
            }
        }
    }

    async fn bilibili_buvid_cookie(&self) -> ExternalPlatformResult<String> {
        let body = self
            .bilibili_get("https://api.bilibili.com/x/frontend/finger/spi", None)
            .await?;
        let mut parts = Vec::new();
        if let Some(value) = json_str(&body, &["data", "b_3"]) {
            parts.push(format!("buvid3={value}"));
        }
        if let Some(value) = json_str(&body, &["data", "b_4"]) {
            parts.push(format!("buvid4={value}"));
        }
        Ok(parts.join("; "))
    }

    async fn ensure_bilibili_device_cookie(
        &self,
        owner_id: &str,
        credential: &mut BilibiliCredential,
    ) -> ExternalPlatformResult<()> {
        if credential.cookie.to_ascii_lowercase().contains("buvid3=") {
            return Ok(());
        }
        let buvid = self.bilibili_buvid_cookie().await.unwrap_or_default();
        if buvid.is_empty() {
            return Ok(());
        }
        let merged = merge_cookie_header(&credential.cookie, &[buvid]);
        if merged != credential.cookie {
            credential.cookie = merged;
            self.bilibili_save_credential(owner_id, credential)?;
        }
        Ok(())
    }

    pub(crate) async fn bilibili_search(
        &self,
        owner_id: &str,
        query: &str,
    ) -> ExternalPlatformResult<yichen_contracts::ExternalIndexV2SearchResult> {
        if let Some(opus_id) = extract_opus_id(query) {
            return self.bilibili_search_opus(&opus_id).await;
        }
        if let Some(article_id) = extract_cv_id(query) {
            return self.bilibili_search_article(&article_id).await;
        }
        let bvid = extract_bvid(query).ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.bilibili_invalid_bv",
                "请输入有效的 BV 号或视频链接",
            )
        })?;
        let credential = self.bilibili_load_credential(owner_id)?;
        let url = format!("https://api.bilibili.com/x/web-interface/view?bvid={bvid}");
        let body = self.bilibili_get(&url, Some(&credential.cookie)).await?;
        if json_i64(&body, &["code"]) != Some(0) {
            return Err(ExternalPlatformError::new(
                "external_platform.remote_gone",
                "该视频原址已失联",
            ));
        }
        let data = body.get("data").cloned().unwrap_or(Value::Null);
        let Some(candidate) = bilibili_video_candidate(&data) else {
            return Err(ExternalPlatformError::new(
                "external_platform.remote_gone",
                "该视频原址已失联",
            ));
        };
        Ok(yichen_contracts::ExternalIndexV2SearchResult {
            candidates: vec![candidate],
            skipped: Vec::new(),
        })
    }

    async fn bilibili_search_opus(
        &self,
        opus_id: &str,
    ) -> ExternalPlatformResult<yichen_contracts::ExternalIndexV2SearchResult> {
        let url = format!("https://api.bilibili.com/x/polymer/web-dynamic/v1/detail?id={opus_id}");
        let body = self.bilibili_get(&url, None).await?;
        if json_i64(&body, &["code"]) != Some(0) {
            return Err(ExternalPlatformError::new(
                "external_platform.remote_gone",
                "该专栏原址已失联",
            ));
        }
        let Some(candidate) = bilibili_opus_candidate(&body, opus_id) else {
            return Err(ExternalPlatformError::new(
                "external_platform.remote_gone",
                "该专栏原址已失联",
            ));
        };
        Ok(yichen_contracts::ExternalIndexV2SearchResult {
            candidates: vec![candidate],
            skipped: Vec::new(),
        })
    }

    async fn bilibili_search_article(
        &self,
        article_id: &str,
    ) -> ExternalPlatformResult<yichen_contracts::ExternalIndexV2SearchResult> {
        let url = format!("https://api.bilibili.com/x/article/view?id={article_id}");
        let body = self.bilibili_get(&url, None).await?;
        if json_i64(&body, &["code"]) != Some(0) {
            return Err(ExternalPlatformError::new(
                "external_platform.remote_gone",
                "该专栏原址已失联",
            ));
        }
        let data = body.get("data").cloned().unwrap_or(Value::Null);
        let Some(candidate) = bilibili_article_candidate(&data) else {
            return Err(ExternalPlatformError::new(
                "external_platform.remote_gone",
                "该专栏原址已失联",
            ));
        };
        Ok(yichen_contracts::ExternalIndexV2SearchResult {
            candidates: vec![candidate],
            skipped: Vec::new(),
        })
    }

    pub(crate) async fn bilibili_import_sources(
        &self,
        store: Arc<PostgresExternalCollectionStore>,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2ImportSourcesResult> {
        let mut credential = self.bilibili_load_credential(owner_id)?;
        if credential.cookie.is_empty() {
            return Err(ExternalPlatformError::new(
                "external_platform.auth_required",
                "请先登录 Bilibili 账号",
            ));
        }
        self.ensure_bilibili_device_cookie(owner_id, &mut credential)
            .await?;
        let nav = self
            .bilibili_get(
                "https://api.bilibili.com/x/web-interface/nav",
                Some(&credential.cookie),
            )
            .await?;
        if json_i64(&nav, &["code"]) != Some(0) {
            return Err(ExternalPlatformError::new(
                "external_platform.auth_required",
                "Bilibili 登录状态已失效，请重新登录",
            ));
        }
        let mid = json_str(&nav, &["data", "mid"]).ok_or_else(|| {
            ExternalPlatformError::new(
                "external_platform.auth_required",
                "Bilibili 登录状态已失效，请重新登录",
            )
        })?;
        let mut folders = self
            .bilibili_folders("created", &mid, &credential.cookie)
            .await?;
        if let Ok(collected) = self
            .bilibili_folders("collected", &mid, &credential.cookie)
            .await
        {
            folders.extend(collected);
        }
        let mut candidates = Vec::new();
        let mut summaries = Vec::new();
        let mut skipped_items = Vec::new();
        for folder in folders {
            let id = json_i64(&folder, &["id"]).unwrap_or(0);
            if id <= 0 {
                continue;
            }
            let title = json_str(&folder, &["title"]).unwrap_or_else(|| format!("收藏夹 {id}"));
            let count = json_i64(&folder, &["media_count"]).unwrap_or(0).max(0) as u64;
            let medias = match self.bilibili_folder_medias(id, &credential.cookie).await {
                Ok(medias) => medias,
                Err(error) => {
                    // A broken or incomplete folder must not discard the
                    // successfully readable folders from the same import.
                    skipped_items.push(skipped(
                        &id.to_string(),
                        &format!("收藏夹读取失败: {}", error.message),
                    ));
                    continue;
                }
            };
            for media in medias {
                let bvid = json_str(&media, &["bvid"]).unwrap_or_default();
                match bilibili_favorite_candidate(&media) {
                    Some(item) => candidates.push(item),
                    None => {
                        if !bvid.is_empty() {
                            skipped_items.push(skipped(&bvid, "视频信息不完整"));
                        }
                    }
                }
            }
            summaries.push(source_summary(
                "favorite_folder",
                &id.to_string(),
                &title,
                count,
            ));
        }
        let total_candidates = candidates.len();
        // The synchronous PostgreSQL import must run on a blocking thread;
        // calling it directly from this async context panics the runtime.
        let (imported, skipped_items, storage_failures, any_success) = super::run_storage_imports(
            self.cover_cache(),
            store,
            owner_id,
            BILIBILI_MODULE_ID,
            candidates,
            summaries.clone(),
            skipped_items,
        )
        .await?;
        if !any_success && storage_failures > 0 && storage_failures == total_candidates {
            return Err(ExternalPlatformError::new(
                "external_platform.storage_failed",
                "外部资源存储不可用，Bilibili 收藏内容未能写入外部索引；请确认资源存储就绪后重试。",
            ));
        }
        Ok(ExternalIndexV2ImportSourcesResult {
            sources: summaries,
            imported,
            skipped: skipped_items,
        })
    }

    async fn bilibili_folders(
        &self,
        kind: &str,
        mid: &str,
        cookie: &str,
    ) -> ExternalPlatformResult<Vec<Value>> {
        let url = format!("https://api.bilibili.com/x/v3/fav/folder/{kind}/list-all?up_mid={mid}");
        let body = self.bilibili_get(&url, Some(cookie)).await?;
        if json_i64(&body, &["code"]) != Some(0) {
            return Ok(Vec::new());
        }
        Ok(json_array(&body, &["data", "list"])
            .cloned()
            .unwrap_or_default())
    }

    async fn bilibili_folder_medias(
        &self,
        media_id: i64,
        cookie: &str,
    ) -> ExternalPlatformResult<Vec<Value>> {
        const MAX_PAGES: usize = 10_000;
        let mut medias = Vec::new();
        let mut seen = HashSet::new();
        for page in 1..=MAX_PAGES {
            let url = format!(
                "https://api.bilibili.com/x/v3/fav/resource/list?media_id={media_id}&pn={page}&ps=20&keyword=&order=mtime&type=0&tid=0&platform=web"
            );
            let body = self.bilibili_get(&url, Some(cookie)).await?;
            if json_i64(&body, &["code"]) != Some(0) {
                return Err(ExternalPlatformError::new(
                    "external_platform.bilibili_response_invalid",
                    format!("Bilibili 收藏夹 {media_id} 的第 {page} 页读取失败，未执行不完整引入"),
                ));
            }
            let page_medias = json_array(&body, &["data", "medias"])
                .cloned()
                .unwrap_or_default();
            let has_more = json_bool(&body, &["data", "has_more"]).unwrap_or(false);
            if page_medias.is_empty() && has_more {
                return Err(ExternalPlatformError::new(
                    "external_platform.bilibili_response_invalid",
                    format!("Bilibili 收藏夹 {media_id} 的分页提前结束，未执行不完整引入"),
                ));
            }
            let mut page_added = 0_usize;
            for media in page_medias {
                let identity = json_str(&media, &["bvid"])
                    .or_else(|| json_str(&media, &["id"]))
                    .or_else(|| json_str(&media, &["aid"]))
                    .unwrap_or_else(|| media.to_string());
                if seen.insert(identity) {
                    medias.push(media);
                    page_added += 1;
                }
            }
            if has_more && page_added == 0 {
                return Err(ExternalPlatformError::new(
                    "external_platform.bilibili_response_invalid",
                    format!("Bilibili 收藏夹 {media_id} 的分页内容重复，未执行不完整引入"),
                ));
            }
            if !has_more {
                return Ok(medias);
            }
        }
        Err(ExternalPlatformError::new(
            "external_platform.bilibili_response_invalid",
            format!("Bilibili 收藏夹 {media_id} 的分页超过安全上限，未执行不完整引入"),
        ))
    }

    pub(crate) async fn bilibili_prepare_video(
        &self,
        owner_id: &str,
        entry: &ExternalIndexV2Entry,
    ) -> ExternalPlatformResult<ExternalIndexV2LaunchPreparation> {
        let mut credential = self.bilibili_load_credential(owner_id)?;
        self.ensure_bilibili_device_cookie(owner_id, &mut credential)
            .await?;
        let bvid = entry
            .source_fields
            .get("bvid")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| entry.remote_id.clone());
        let mut cid = entry
            .source_fields
            .get("cid")
            .and_then(Value::as_i64)
            .map(|value| value.max(0) as u64)
            .filter(|value| *value > 0);
        if cid.is_none() {
            let url = format!("https://api.bilibili.com/x/web-interface/view?bvid={bvid}");
            let body = self.bilibili_get(&url, Some(&credential.cookie)).await?;
            if json_i64(&body, &["code"]) != Some(0) {
                let code = json_i64(&body, &["code"]).unwrap_or(-1);
                let message =
                    json_str(&body, &["message"]).unwrap_or_else(|| "视频信息查询失败".to_owned());
                return Err(ExternalPlatformError::new(
                    match code {
                        -404 => "external_platform.remote_gone",
                        -403 | -412 | -352 => "external_platform.bilibili_risk_control",
                        _ => "external_platform.bilibili_view_failed",
                    },
                    match code {
                        -404 => "该视频原址已失联".to_owned(),
                        -403 | -412 | -352 => {
                            "Bilibili 风控校验未通过，请稍后重试或重新登录".to_owned()
                        }
                        _ => message,
                    },
                ));
            }
            cid = json_i64_path(&body, &["data", "pages", "0", "cid"])
                .map(|value| value.max(0) as u64)
                .filter(|value| *value > 0);
        }
        let Some(cid) = cid else {
            return Err(ExternalPlatformError::new(
                "external_platform.bilibili_cid_missing",
                "该视频分P信息缺失，无法播放",
            ));
        };
        let play_url = match self
            .bilibili_play_url(&bvid, cid, Some(&credential.cookie))
            .await
        {
            Ok(url) => url,
            Err(_) => {
                self.bilibili_play_url_plain(&bvid, cid, Some(&credential.cookie))
                    .await?
            }
        };
        Ok(ExternalIndexV2LaunchPreparation::VideoReady {
            entry: Box::new(entry.clone()),
            play_url,
            danmaku_cid: Some(cid),
        })
    }

    async fn bilibili_play_url(
        &self,
        bvid: &str,
        cid: u64,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<String> {
        let keys = self.bilibili_wbi_keys(cookie).await?;
        let mixin_key = wbi_mixin_key(&keys.0, &keys.1);
        let mut params = [
            ("bvid".to_owned(), bvid.to_owned()),
            ("cid".to_owned(), cid.to_string()),
            ("fnval".to_owned(), "1".to_owned()),
            ("fnver".to_owned(), "0".to_owned()),
            ("fourk".to_owned(), "1".to_owned()),
            ("qn".to_owned(), "64".to_owned()),
            ("wts".to_owned(), now_unix_secs().to_string()),
        ];
        params.sort();
        let query = params
            .iter()
            .map(|(key, value)| {
                format!(
                    "{key}={}",
                    percent_encoding::utf8_percent_encode(
                        value,
                        percent_encoding::NON_ALPHANUMERIC
                    )
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        let w_rid = md5_hex_str(&format!("{query}{mixin_key}"));
        let url = format!("https://api.bilibili.com/x/player/wbi/playurl?{query}&w_rid={w_rid}");
        let body = self.bilibili_get(&url, cookie).await?;
        bilibili_extract_durl(&body)
    }

    async fn bilibili_play_url_plain(
        &self,
        bvid: &str,
        cid: u64,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<String> {
        let url = format!(
            "https://api.bilibili.com/x/player/playurl?bvid={bvid}&cid={cid}&fnval=1&fnver=0&fourk=1&qn=64"
        );
        let body = self.bilibili_get(&url, cookie).await?;
        bilibili_extract_durl(&body)
    }

    async fn bilibili_wbi_keys(
        &self,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<(String, String)> {
        let body = self
            .bilibili_get("https://api.bilibili.com/x/web-interface/nav", cookie)
            .await?;
        let img_url = json_str(&body, &["data", "wbi_img", "img_url"]).ok_or_else(|| {
            ExternalPlatformError::new("external_platform.bilibili_wbi_failed", "WBI 密钥获取失败")
        })?;
        let sub_url = json_str(&body, &["data", "wbi_img", "sub_url"]).ok_or_else(|| {
            ExternalPlatformError::new("external_platform.bilibili_wbi_failed", "WBI 密钥获取失败")
        })?;
        Ok((wbi_key_from_url(&img_url), wbi_key_from_url(&sub_url)))
    }
}

async fn bilibili_danmaku_xml_request(
    http: &reqwest::Client,
    url: &str,
    cookie: &str,
) -> ExternalPlatformResult<Vec<u8>> {
    let mut request = http
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Referer", "https://www.bilibili.com/")
        .header("Origin", "https://www.bilibili.com")
        .header("Accept", "application/xml,text/xml;q=0.9,*/*;q=0.8")
        .header("Accept-Encoding", "identity");
    if !cookie.is_empty() {
        request = request.header("Cookie", cookie);
    }
    let response = request.send().await.map_err(|_| {
        ExternalPlatformError::new(
            "external_platform.danmaku_transport_failed",
            "Bilibili 弹幕请求未能发送",
        )
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(ExternalPlatformError::new(
            "external_platform.danmaku_http_error",
            format!("Bilibili 弹幕接口返回 HTTP {status}"),
        ));
    }
    let content_encoding = response
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .map(|value| value.to_str())
        .transpose()
        .map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.danmaku_encoding_unsupported",
                "Bilibili 弹幕接口返回了无法识别的内容编码",
            )
        })?
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("identity")
        .to_ascii_lowercase();
    let body = read_bounded_danmaku_body(response).await?;
    let body = decode_bilibili_danmaku_body(&body, &content_encoding)?;
    let text = String::from_utf8_lossy(&body);
    if !text.contains("<i>") || !text.contains("</i>") {
        return Err(ExternalPlatformError::new(
            "external_platform.danmaku_response_invalid",
            "Bilibili 弹幕接口未返回有效 XML",
        ));
    }
    Ok(body)
}

async fn read_bounded_danmaku_body(
    mut response: reqwest::Response,
) -> ExternalPlatformResult<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > BILIBILI_DANMAKU_MAX_ENCODED_BYTES as u64)
    {
        return Err(danmaku_response_too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        ExternalPlatformError::new(
            "external_platform.danmaku_body_read_failed",
            "Bilibili 弹幕响应读取失败",
        )
    })? {
        if body.len().saturating_add(chunk.len()) > BILIBILI_DANMAKU_MAX_ENCODED_BYTES {
            return Err(danmaku_response_too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BilibiliDanmakuDecodeFailure {
    Invalid,
    TooLarge,
}

fn decode_bilibili_danmaku_body(
    body: &[u8],
    content_encoding: &str,
) -> ExternalPlatformResult<Vec<u8>> {
    match content_encoding {
        "identity" => {
            if body.len() > BILIBILI_DANMAKU_MAX_DECODED_BYTES {
                return Err(danmaku_response_too_large());
            }
            Ok(body.to_vec())
        }
        "deflate" => match decode_bounded(DeflateDecoder::new(body)) {
            Ok(decoded) => Ok(decoded),
            Err(BilibiliDanmakuDecodeFailure::TooLarge) => Err(danmaku_response_too_large()),
            Err(BilibiliDanmakuDecodeFailure::Invalid) => {
                match decode_bounded(ZlibDecoder::new(body)) {
                    Ok(decoded) => Ok(decoded),
                    Err(BilibiliDanmakuDecodeFailure::TooLarge) => {
                        Err(danmaku_response_too_large())
                    }
                    Err(BilibiliDanmakuDecodeFailure::Invalid) => Err(ExternalPlatformError::new(
                        "external_platform.danmaku_decode_failed",
                        "Bilibili 弹幕响应解压失败",
                    )),
                }
            }
        },
        _ => Err(ExternalPlatformError::new(
            "external_platform.danmaku_encoding_unsupported",
            "Bilibili 弹幕接口返回了不支持的内容编码",
        )),
    }
}

fn decode_bounded(reader: impl Read) -> Result<Vec<u8>, BilibiliDanmakuDecodeFailure> {
    let mut decoded = Vec::new();
    reader
        .take(BILIBILI_DANMAKU_MAX_DECODED_BYTES as u64 + 1)
        .read_to_end(&mut decoded)
        .map_err(|_| BilibiliDanmakuDecodeFailure::Invalid)?;
    if decoded.len() > BILIBILI_DANMAKU_MAX_DECODED_BYTES {
        return Err(BilibiliDanmakuDecodeFailure::TooLarge);
    }
    Ok(decoded)
}

fn danmaku_response_too_large() -> ExternalPlatformError {
    ExternalPlatformError::new(
        "external_platform.danmaku_response_too_large",
        "Bilibili 弹幕响应超过安全大小限制",
    )
}

fn wbi_key_from_url(url: &str) -> String {
    url.rsplit('/')
        .next()
        .and_then(|segment| segment.split('.').next())
        .unwrap_or_default()
        .to_owned()
}

fn wbi_mixin_key(img_key: &str, sub_key: &str) -> String {
    let combined = format!("{img_key}{sub_key}");
    let mut chars = vec![' '; 64];
    for (index, &table_index) in WBI_TABLE.iter().enumerate() {
        if let Some(ch) = combined.chars().nth(table_index) {
            chars[index] = ch;
        }
    }
    chars.iter().take(32).collect()
}

fn bilibili_extract_durl(body: &Value) -> ExternalPlatformResult<String> {
    let code = json_i64(body, &["code"]).unwrap_or(-1);
    let url = json_array(body, &["data", "durl"])
        .and_then(|list| list.first())
        .and_then(|value| json_str(value, &["url"]))
        .filter(|url| !url.is_empty());
    let Some(url) = url else {
        return Err(ExternalPlatformError::new(
            match code {
                -404 => "external_platform.remote_gone",
                -400 => "external_platform.bilibili_invalid_cid",
                _ => "external_platform.auth_required",
            },
            match code {
                -404 => "该视频原址已失联".to_owned(),
                -400 => "视频分P参数无效，请重新获取视频信息".to_owned(),
                -403 | -412 => "登录状态或风控校验未通过，请重新登录后重试".to_owned(),
                0 => "该视频未返回可播放地址（可能仅提供 DASH 流）".to_owned(),
                _ => "用户账户权限不足".to_owned(),
            },
        ));
    };
    Ok(normalize_bilibili_play_url(&url))
}

fn normalize_bilibili_play_url(value: &str) -> String {
    let value = value.trim();
    let Some(suffix) = value.strip_prefix("http://") else {
        return value.to_owned();
    };
    let authority = suffix.split('/').next().unwrap_or_default();
    let host = authority.split(':').next().unwrap_or_default();
    if host == "bilivideo.com" || host.ends_with(".bilivideo.com") {
        format!("https://{suffix}")
    } else {
        value.to_owned()
    }
}

fn extract_bvid(input: &str) -> Option<String> {
    let input = input.trim();
    if let Some(start) = input.find("BV") {
        let candidate = &input[start..];
        let end = candidate
            .find(|ch: char| !ch.is_ascii_alphanumeric())
            .unwrap_or(candidate.len());
        let bvid = &candidate[..end];
        if bvid.len() >= 8 {
            return Some(bvid.to_owned());
        }
    }
    None
}

fn extract_opus_id(input: &str) -> Option<String> {
    let lower = input.to_ascii_lowercase();
    let marker = "bilibili.com/opus/";
    let start = lower.find(marker)? + marker.len();
    let digits = input[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

fn extract_cv_id(input: &str) -> Option<String> {
    let lower = input.to_ascii_lowercase();
    let marker = "bilibili.com/read/cv";
    let start = lower.find(marker)? + marker.len();
    let digits = input[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

fn normalize_bilibili_jump_url(value: &str) -> Option<String> {
    let value = value.trim();
    if value.starts_with("//") {
        Some(format!("https:{value}"))
    } else if value.starts_with("http://") || value.starts_with("https://") {
        Some(value.to_owned())
    } else {
        None
    }
}

fn normalize_bilibili_cover_url(value: &str) -> Option<String> {
    let value = value.trim();
    if value.starts_with("//") {
        Some(format!("https:{value}"))
    } else if value.starts_with("https://") {
        Some(value.to_owned())
    } else {
        value
            .strip_prefix("http://")
            .map(|suffix| format!("https://{suffix}"))
    }
}

fn bilibili_video_candidate(data: &Value) -> Option<ExternalIndexV2ImportCandidate> {
    let bvid = json_str(data, &["bvid"])?;
    let title = json_str(data, &["title"])?;
    let upper = json_str(data, &["owner", "name"]).unwrap_or_default();
    let duration = json_i64(data, &["duration"]).unwrap_or(0).max(0);
    let cid = json_i64_path(data, &["pages", "0", "cid"]).unwrap_or(0);
    let pub_time = json_i64(data, &["pubdate"]).unwrap_or(0).max(0) as u64;
    let mut source_fields = serde_json::Map::new();
    source_fields.insert("title".to_owned(), json!(title));
    source_fields.insert("bvid".to_owned(), json!(bvid));
    source_fields.insert("upper".to_owned(), json!(upper));
    if let Some(description) = json_str(data, &["desc"])
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    {
        source_fields.insert("description".to_owned(), json!(description));
    }
    if let Some(cover_url) =
        json_str(data, &["pic"]).and_then(|url| normalize_bilibili_cover_url(&url))
    {
        source_fields.insert("cover_url".to_owned(), json!(cover_url));
    }
    source_fields.insert("duration_seconds".to_owned(), json!(duration));
    if cid > 0 {
        source_fields.insert("cid".to_owned(), json!(cid));
    }
    source_fields.insert(
        "pub_time_unix_ms".to_owned(),
        json!(pub_time.saturating_mul(1000)),
    );
    Some(candidate(
        "video",
        None,
        &bvid,
        Some(format!("https://www.bilibili.com/video/{bvid}")),
        &title,
        Value::Object(source_fields),
        ExternalIndexV2UsagePipeline::Video,
    ))
}

fn bilibili_article_candidate(data: &Value) -> Option<ExternalIndexV2ImportCandidate> {
    let title = json_str(data, &["title"])?;
    let article_id = json_i64(data, &["id"])?;
    let upper = json_str(data, &["author", "name"]).unwrap_or_default();
    let description = json_str(data, &["desc"])
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let mut source_fields = serde_json::Map::new();
    source_fields.insert("title".to_owned(), json!(title));
    source_fields.insert("upper".to_owned(), json!(upper));
    source_fields.insert("article_id".to_owned(), json!(article_id));
    if let Some(description) = description {
        source_fields.insert("description".to_owned(), json!(description));
    }
    if let Some(cover_url) = json_str(data, &["banner_url"])
        .or_else(|| {
            json_array(data, &["image_urls"])
                .and_then(|values| values.first())
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .and_then(|url| normalize_bilibili_cover_url(&url))
    {
        source_fields.insert("cover_url".to_owned(), json!(cover_url));
    }
    Some(candidate(
        "column",
        None,
        &article_id.to_string(),
        Some(format!("https://www.bilibili.com/read/cv{article_id}")),
        &title,
        Value::Object(source_fields),
        ExternalIndexV2UsagePipeline::Web,
    ))
}

fn bilibili_opus_candidate(body: &Value, opus_id: &str) -> Option<ExternalIndexV2ImportCandidate> {
    let item = body.get("data")?.get("item")?;
    let upper = item
        .get("modules")?
        .get("module_author")
        .and_then(|author| json_str(author, &["name"]))
        .unwrap_or_default();
    let major = item.get("modules")?.get("module_dynamic")?.get("major")?;
    let article = major.get("article")?;
    let title = json_str(article, &["title"])?;
    let article_id = json_i64(article, &["id"])?;
    let jump_url = json_str(article, &["jump_url"]).unwrap_or_default();
    let canonical_url = normalize_bilibili_jump_url(&jump_url)
        .or_else(|| Some(format!("https://www.bilibili.com/opus/{opus_id}")));
    let description = json_str(article, &["desc"])
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let mut source_fields = serde_json::Map::new();
    source_fields.insert("title".to_owned(), json!(title));
    source_fields.insert("upper".to_owned(), json!(upper));
    source_fields.insert("article_id".to_owned(), json!(article_id));
    if let Some(description) = description {
        source_fields.insert("description".to_owned(), json!(description));
    }
    if let Some(cover_url) = json_array(article, &["covers"])
        .and_then(|values| values.first())
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| json_str(article, &["cover"]))
        .and_then(|url| normalize_bilibili_cover_url(&url))
    {
        source_fields.insert("cover_url".to_owned(), json!(cover_url));
    }
    Some(candidate(
        "column",
        None,
        &article_id.to_string(),
        canonical_url,
        &title,
        Value::Object(source_fields),
        ExternalIndexV2UsagePipeline::Web,
    ))
}

fn bilibili_favorite_candidate(media: &Value) -> Option<ExternalIndexV2ImportCandidate> {
    let bvid = json_str(media, &["bvid"])?;
    let title = json_str(media, &["title"])?;
    let upper = json_str(media, &["upper", "name"]).unwrap_or_default();
    let duration = json_i64(media, &["duration"]).unwrap_or(0).max(0);
    let pub_time = json_i64(media, &["pubtime"]).unwrap_or(0).max(0) as u64;
    let mut source_fields = serde_json::Map::new();
    source_fields.insert("title".to_owned(), json!(title));
    source_fields.insert("bvid".to_owned(), json!(bvid));
    source_fields.insert("upper".to_owned(), json!(upper));
    if let Some(description) = json_str(media, &["intro"])
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    {
        source_fields.insert("description".to_owned(), json!(description));
    }
    if let Some(cover_url) = json_str(media, &["cover"])
        .or_else(|| json_str(media, &["pic"]))
        .and_then(|url| normalize_bilibili_cover_url(&url))
    {
        source_fields.insert("cover_url".to_owned(), json!(cover_url));
    }
    source_fields.insert("duration_seconds".to_owned(), json!(duration));
    source_fields.insert(
        "pub_time_unix_ms".to_owned(),
        json!(pub_time.saturating_mul(1000)),
    );
    Some(candidate(
        "video",
        None,
        &bvid,
        Some(format!("https://www.bilibili.com/video/{bvid}")),
        &title,
        Value::Object(source_fields),
        ExternalIndexV2UsagePipeline::Video,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{
        Compression,
        write::{DeflateEncoder, ZlibEncoder},
    };
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn video_candidate_reads_cid_from_pages_array() {
        let data = json!({
            "bvid": "BV1abc",
            "title": "示例视频",
            "owner": {"name": "up主"},
            "desc": "视频自己的简介",
            "pic": "http://i0.hdslb.com/pic.jpg",
            "duration": 60,
            "pubdate": 1_700_000_000,
            "pages": [{"cid": 123456}]
        });
        let candidate = bilibili_video_candidate(&data).expect("candidate");
        assert_eq!(candidate.remote_id, "BV1abc");
        assert_eq!(candidate.remote_provider, None);
        assert_eq!(candidate.source_fields["cid"], json!(123456));
        assert_eq!(
            candidate.source_fields["description"],
            json!("视频自己的简介")
        );
        assert_eq!(
            candidate.source_fields["cover_url"],
            json!("https://i0.hdslb.com/pic.jpg")
        );
        assert_eq!(
            candidate.canonical_url.as_deref(),
            Some("https://www.bilibili.com/video/BV1abc")
        );
    }

    #[test]
    fn play_url_upgrades_insecure_bilivideo_transport() {
        let body = json!({
            "code": 0,
            "data": {
                "durl": [{"url": "http://upos.example.bilivideo.com/video.m4s"}]
            }
        });

        assert_eq!(
            bilibili_extract_durl(&body).expect("play URL"),
            "https://upos.example.bilivideo.com/video.m4s"
        );
    }

    fn danmaku_xml() -> &'static str {
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
            "<i><d p=\"1.25,1,25,16777215,0,0,0,0\">测试弹幕</d></i>"
        )
    }

    fn assert_danmaku_request_decodes(compressed: Vec<u8>) {
        let xml = danmaku_xml();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local HTTP server");
        let address = listener.local_addr().expect("local HTTP address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).expect("read request");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("GET /danmaku HTTP/1.1\r\n"));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("accept-encoding: identity\r\n")
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Encoding: deflate\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                compressed.len()
            );
            stream
                .write_all(head.as_bytes())
                .expect("write response head");
            stream.write_all(&compressed).expect("write compressed XML");
        });
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .no_gzip()
            .no_brotli()
            .no_zstd()
            .no_deflate()
            .build()
            .expect("HTTP client");
        let body = tauri::async_runtime::block_on(bilibili_danmaku_xml_request(
            &client,
            &format!("http://{address}/danmaku"),
            "",
        ))
        .expect("decoded Bilibili XML");
        server.join().expect("local HTTP server");

        assert_eq!(String::from_utf8(body.clone()).expect("UTF-8 XML"), xml);
        let cues = super::super::parse_bilibili_danmaku_cues(&body);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].time_ms, 1_250);
        assert_eq!(cues[0].text, "测试弹幕");
    }

    #[test]
    fn danmaku_request_decodes_zlib_wrapped_deflate_control() {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(danmaku_xml().as_bytes())
            .expect("compress zlib-wrapped XML");
        let compressed = encoder.finish().expect("finish zlib-wrapped XML");
        assert_danmaku_request_decodes(compressed);
    }

    #[test]
    fn danmaku_request_decodes_bilibili_raw_deflate() {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(danmaku_xml().as_bytes())
            .expect("compress raw DEFLATE XML");
        let compressed = encoder.finish().expect("finish raw DEFLATE XML");
        assert_danmaku_request_decodes(compressed);
    }
}
