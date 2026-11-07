//! NetEase Cloud Music adapter (channel `netease`).
//!
//! Protocol reference: TartaricAcid/NetMusic + ming-sc/NetMusic-BetterLogin.
//! Login: unikey QR flow; credentials are stored as an opaque cookie string in
//! the Windows credential manager (never in the database or logs).

use base64::Engine as _;
use netease_music::{LoginQrCheckParams, NeteaseMusicClient};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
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
    LoginSessionKind, NETMUSIC_MODULE_ID, NETMUSIC_NETEASE_CHANNEL, candidate, now_unix_ms,
    qr_matrix_for_content, skipped, source_summary,
};

pub const CREDENTIAL_REFERENCE: &str = "external.netease.v1";

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

pub(super) fn netease_stream_request_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".to_owned(), USER_AGENT.to_owned()),
        ("Referer".to_owned(), "https://music.163.com/".to_owned()),
        ("Origin".to_owned(), "https://music.163.com".to_owned()),
        ("Accept".to_owned(), "*/*".to_owned()),
    ]
}
const WEAPI_SECRET: &str = "0CoJUm6Qyw8W8jud";
const WEAPI_IV: &str = "0102030405060708";
const WEAPI_MODULUS: &str = "00e0b509f6259df8642dbc35662901477df22677ec152b5ff68ace615bb7b725152b3ab17a876aea8a5aa76d2e417629ec4ee341f56135fccf695280104e0312ecbda92557c93870114af6c9d05c4f7f0c3685b7a46bee255932575cce10b424d813cfe4875d3e82047b97ddef52741d546b8e289dc6935b3ece0462db0a22b8e7";
const WEAPI_EXPONENT: &str = "65537";

#[derive(Clone, Debug, Default)]
pub struct NeteaseCredential {
    pub cookie: String,
    pub account_name: Option<String>,
}

struct NeteasePollGuard<'a> {
    services: &'a ExternalPlatformServices,
    session_id: &'a str,
}

impl Drop for NeteasePollGuard<'_> {
    fn drop(&mut self) {
        self.services.finish_netease_login_poll(self.session_id);
    }
}

impl NeteaseCredential {
    fn from_json(value: &Value) -> Self {
        Self {
            cookie: json_str(value, &["cookie"]).unwrap_or_default(),
            account_name: json_str(value, &["account_name"]),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "cookie": self.cookie,
            "account_name": self.account_name,
        })
    }
}

impl ExternalPlatformServices {
    fn netease_headers(&self, cookie: Option<&str>) -> Vec<(String, String)> {
        let mut headers = vec![
            ("User-Agent".to_owned(), USER_AGENT.to_owned()),
            ("Referer".to_owned(), "https://music.163.com/".to_owned()),
            ("Origin".to_owned(), "https://music.163.com".to_owned()),
            (
                "Accept".to_owned(),
                "application/json, text/plain, */*".to_owned(),
            ),
        ];
        if let Some(cookie) = cookie {
            if !cookie.is_empty() {
                headers.push(("Cookie".to_owned(), cookie.to_owned()));
            }
        }
        headers
    }

    fn netease_load_credential(&self, owner_id: &str) -> ExternalPlatformResult<NeteaseCredential> {
        let reference = super::owner_scoped_credential_reference(CREDENTIAL_REFERENCE, owner_id);
        match self.load_credential(&reference)? {
            Some(payload) => serde_json::from_str::<Value>(&payload)
                .map(|value| NeteaseCredential::from_json(&value))
                .map_err(|_| {
                    ExternalPlatformError::new(
                        "external_platform.credential_invalid",
                        "网易云凭据格式无效",
                    )
                }),
            None => Ok(NeteaseCredential::default()),
        }
    }

    fn netease_commit_login_credential(
        &self,
        owner_id: &str,
        session_id: &str,
        credential: &NeteaseCredential,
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
            Some(NETMUSIC_NETEASE_CHANNEL),
            session_id,
        )? {
            return Err(ExternalPlatformError::new(
                "external_platform.login_session_authority_lost",
                "网易云登录会话已取消或被新会话替代",
            ));
        }
        let reference = super::owner_scoped_credential_reference(CREDENTIAL_REFERENCE, owner_id);
        self.save_credential_unlocked(&reference, &credential.to_json().to_string())
    }

    async fn netease_get(&self, url: &str, cookie: Option<&str>) -> ExternalPlatformResult<Value> {
        self.netease_get_with_cookies(url, cookie)
            .await
            .map(|(body, _)| body)
    }

    async fn netease_get_with_cookies(
        &self,
        url: &str,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<(Value, Vec<String>)> {
        let mut request = self.http.get(url);
        for (key, value) in self.netease_headers(cookie) {
            request = request.header(&key, &value);
        }
        let response = request.send().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.netease_network", error.to_string())
        })?;
        let set_cookies = extract_set_cookie_headers(&response);
        let status = response.status();
        let bytes = response.bytes().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.netease_network", error.to_string())
        })?;
        if !status.is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.netease_http_error",
                format!("网易云接口返回 HTTP {status}"),
            ));
        }
        let body = serde_json::from_slice(&bytes).map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.netease_response_invalid",
                "网易云接口响应无法解析",
            )
        })?;
        Ok((body, set_cookies))
    }

    pub(crate) fn netease_login_status(
        &self,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStatusResult> {
        let credential = self.netease_load_credential(owner_id)?;
        Ok(ExternalIndexV2LoginStatusResult {
            logged_in: cookie_header_value(&credential.cookie, "MUSIC_U").is_some(),
            account_name: credential.account_name,
            expires_at_unix_ms: None,
        })
    }

    pub(crate) async fn netease_login_start(
        &self,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginStartResult> {
        let login = tauri::async_runtime::spawn_blocking(|| {
            let client = NeteaseMusicClient::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .map_err(|error| error.to_string())?;
            let (response, qr_content) =
                client.login_qr_key().map_err(|error| error.to_string())?;
            Ok::<_, String>((client, response, qr_content))
        })
        .await
        .map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.netease_network",
                "网易云登录任务异常终止",
            )
        })?
        .map_err(|error| ExternalPlatformError::new("external_platform.netease_network", error))?;
        let (client, response, qr_content) = login;
        let code = response
            .code
            .or_else(|| json_i64(&response.body, &["code"]));
        if code != Some(200) {
            return Err(ExternalPlatformError::new(
                "external_platform.netease_login_failed",
                "网易云二维码 key 获取失败",
            ));
        }
        let unikey = json_str(&response.body, &["unikey"])
            .or_else(|| json_str(&response.body, &["data", "unikey"]))
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.netease_login_failed",
                    "网易云二维码 key 为空",
                )
            })?;
        let expires_at_unix_ms = now_unix_ms() + 300_000;
        let session_id = self.insert_netease_login_session(
            LoginSession {
                owner_id: owner_id.to_owned(),
                module_id: NETMUSIC_MODULE_ID.to_owned(),
                provider: Some(NETMUSIC_NETEASE_CHANNEL.to_owned()),
                kind: LoginSessionKind::Netease { unikey },
                expires_at_unix_ms,
            },
            client,
        )?;
        Ok(ExternalIndexV2LoginStartResult {
            login_session_id: session_id,
            qr_content: Some(qr_content.clone()),
            qr_matrix: qr_matrix_for_content(&qr_content),
            qr_image_png_base64: None,
            qr_image_mime_type: None,
            expires_at_unix_ms,
        })
    }

    pub(crate) async fn netease_login_poll(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2LoginPollResult> {
        let session = self
            .peek_login_session(
                owner_id,
                NETMUSIC_MODULE_ID,
                Some(NETMUSIC_NETEASE_CHANNEL),
                session_id,
            )
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.login_session_expired",
                    "登录会话不存在或已过期",
                )
            })?;
        let LoginSessionKind::Netease { unikey } = session.kind else {
            self.remove_login_session(session_id);
            return Err(ExternalPlatformError::new(
                "external_platform.login_session_invalid",
                "登录会话类型不匹配",
            ));
        };
        let client = self.begin_netease_login_poll(session_id)?;
        let _poll_guard = NeteasePollGuard {
            services: self,
            session_id,
        };
        async {
        let poll_client = client.clone();
        let response = tauri::async_runtime::spawn_blocking(move || {
            poll_client
                .login_qr_check(LoginQrCheckParams { unikey })
                .map_err(|error| error.to_string())
        })
        .await;
        let response = response
        .map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.netease_network",
                "网易云登录轮询任务异常终止",
            )
        })?
        .map_err(|error| {
            ExternalPlatformError::new("external_platform.netease_network", error)
        })?;
        let body = &response.body;
        let code = response.code.or_else(|| json_i64(body, &["code"]));
        match code {
            Some(801) => Ok(ExternalIndexV2LoginPollResult {
                status: "pending".to_owned(),
                account_name: None,
                message: Some("等待扫码…".to_owned()),
            }),
            Some(800) => {
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "expired".to_owned(),
                    account_name: None,
                    message: Some("二维码已过期".to_owned()),
                })
            }
            Some(802) => Ok(ExternalIndexV2LoginPollResult {
                status: "scanned".to_owned(),
                account_name: None,
                message: Some("已扫码，请在手机上确认".to_owned()),
            }),
            Some(803) => {
                if let Some(body_cookie) = json_str(body, &["cookie"]) {
                    let cookie_parts = body_cookie
                        .split(';')
                        .map(|part| part.trim().to_owned())
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>();
                    for (name, value) in cookie_pairs(&cookie_parts) {
                        client.set_cookie(name, value);
                    }
                }
                let cookie = netease_client_cookie_header(&client);
                if client
                    .cookie("MUSIC_U")
                    .filter(|value| !value.trim().is_empty())
                    .is_none()
                {
                    self.remove_login_session(session_id);
                    return Err(ExternalPlatformError::new(
                        "external_platform.netease_login_failed",
                        "扫码成功但未返回登录 Cookie",
                    ));
                }
                if !self.login_session_is_current(
                    owner_id,
                    NETMUSIC_MODULE_ID,
                    Some(NETMUSIC_NETEASE_CHANNEL),
                    session_id,
                )? {
                    return Err(ExternalPlatformError::new(
                        "external_platform.login_session_authority_lost",
                        "网易云登录会话已取消或被新会话替代",
                    ));
                }
                let credential = NeteaseCredential {
                    cookie,
                    account_name: json_str(body, &["nickname"])
                        .or_else(|| json_str(body, &["profile", "nickname"])),
                };
                self.netease_commit_login_credential(owner_id, session_id, &credential)?;
                self.remove_login_session(session_id);
                Ok(ExternalIndexV2LoginPollResult {
                    status: "success".to_owned(),
                    account_name: credential.account_name,
                    message: Some("登录成功".to_owned()),
                })
            }
            Some(code) => {
                let message =
                    json_str(body, &["message"]).unwrap_or_else(|| "未知状态".to_owned());
                self.remove_login_session(session_id);
                let error_code = if code == 8821 {
                    "external_platform.netease_login_blocked"
                } else {
                    "external_platform.netease_login_status_unknown"
                };
                eprintln!(
                    "[netease-login] terminal poll code={code} message={message} mapped={error_code}"
                );
                Err(ExternalPlatformError::new(
                    error_code,
                    if code == 8821 {
                        message.to_owned()
                    } else {
                        format!("网易云登录返回未识别状态 {code}: {message}")
                    },
                ))
            }
            None => {
                self.remove_login_session(session_id);
                Err(ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    "网易云登录响应缺少状态码",
                ))
            }
        }
        }
        .await
    }

    pub(crate) async fn netease_search(
        &self,
        query: &str,
    ) -> ExternalPlatformResult<yichen_contracts::ExternalIndexV2SearchResult> {
        let url = format!(
            "https://music.163.com/api/search/get/web?s={}&type=1&limit=30",
            percent_encoding::utf8_percent_encode(query, percent_encoding::NON_ALPHANUMERIC)
        );
        let body = self.netease_get(&url, None).await?;
        let songs = json_array(&body, &["result", "songs"])
            .cloned()
            .unwrap_or_default();
        let mut candidates = Vec::new();
        let mut skipped_items = Vec::new();
        for song in songs {
            match netease_song_candidate(&song) {
                Some(candidate) => candidates.push(candidate),
                None => {
                    if let Some(id) = json_i64(&song, &["id"]) {
                        skipped_items.push(skipped(&id.to_string(), "歌曲信息不完整"));
                    }
                }
            }
        }
        Ok(yichen_contracts::ExternalIndexV2SearchResult {
            candidates,
            skipped: skipped_items,
        })
    }

    pub(crate) async fn netease_import_sources(
        &self,
        store: Arc<PostgresExternalCollectionStore>,
        owner_id: &str,
    ) -> ExternalPlatformResult<ExternalIndexV2ImportSourcesResult> {
        let credential = self.netease_load_credential(owner_id)?;
        if credential.cookie.is_empty() {
            return Err(ExternalPlatformError::new(
                "external_platform.auth_required",
                "请先登录网易云账号",
            ));
        }
        let account = self.netease_fetch_account(Some(&credential.cookie)).await?;
        let uid = account
            .as_ref()
            .and_then(|value| json_i64(value, &["userId"]))
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.auth_required",
                    "网易云登录状态已失效，请重新登录",
                )
            })?;
        let playlists = self
            .netease_user_playlists(uid, Some(&credential.cookie))
            .await?;
        let mut candidates = Vec::new();
        let mut summaries = Vec::new();
        let mut skipped_items = Vec::new();
        for playlist in playlists {
            let id = json_i64(&playlist, &["id"]).unwrap_or(0);
            if id <= 0 {
                continue;
            }
            let title =
                json_str(&playlist, &["name"]).unwrap_or_else(|| format!("网易云歌单 {id}"));
            let expected_track_count = json_i64(&playlist, &["trackCount"])
                .filter(|value| *value >= 0)
                .and_then(|value| usize::try_from(value).ok());
            let tracks = match self
                .netease_playlist_tracks(id, expected_track_count, Some(&credential.cookie))
                .await
            {
                Ok(tracks) => tracks,
                Err(error) => {
                    // One playlist failing must not abort the whole import.
                    skipped_items.push(skipped(
                        &id.to_string(),
                        &format!("歌单读取失败: {}", error.message),
                    ));
                    continue;
                }
            };
            let count = expected_track_count
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or_else(|| u64::try_from(tracks.len()).unwrap_or(u64::MAX));
            for track in tracks {
                match netease_song_candidate(&track) {
                    Some(item) => candidates.push(item),
                    None => {
                        if let Some(track_id) = json_i64(&track, &["id"]) {
                            skipped_items.push(skipped(&track_id.to_string(), "歌曲信息不完整"));
                        }
                    }
                }
            }
            summaries.push(source_summary("playlist", &id.to_string(), &title, count));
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

    async fn netease_user_playlists(
        &self,
        uid: i64,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<Vec<Value>> {
        const PAGE_SIZE: usize = 200;
        const MAX_PAGES: usize = 5_000;

        let mut playlists = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut response_total = None;
        let mut consumed = 0_usize;
        let mut offset = 0_usize;

        for _ in 0..MAX_PAGES {
            let url = format!(
                "https://music.163.com/api/user/playlist/?uid={uid}&limit={PAGE_SIZE}&offset={offset}"
            );
            let body = self.netease_get(&url, cookie).await?;
            let page = json_array(&body, &["playlist"])
                .or_else(|| json_array(&body, &["result", "playlist"]))
                .ok_or_else(|| {
                    ExternalPlatformError::new(
                        "external_platform.netease_response_invalid",
                        "网易云用户歌单分页响应缺少 playlist",
                    )
                })?;
            if page.len() > PAGE_SIZE {
                return Err(ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    "网易云用户歌单单页数量超过请求上限，未执行不完整引入",
                ));
            }

            if let Some(total) = netease_user_playlist_total(&body) {
                if response_total.is_some_and(|previous| previous != total) {
                    return Err(ExternalPlatformError::new(
                        "external_platform.netease_response_invalid",
                        "网易云用户歌单分页总数发生变化，未执行不完整引入",
                    ));
                }
                response_total = Some(total);
            }
            let more = netease_user_playlist_more(&body);
            let received = page.len();
            consumed = consumed.checked_add(received).ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    "网易云用户歌单数量溢出，未执行不完整引入",
                )
            })?;

            for playlist in page {
                let id = json_i64(playlist, &["id"])
                    .filter(|value| *value > 0)
                    .ok_or_else(|| {
                        ExternalPlatformError::new(
                            "external_platform.netease_response_invalid",
                            "网易云用户歌单分页包含无效歌单标识，未执行不完整引入",
                        )
                    })?;
                if !seen_ids.insert(id) {
                    return Err(ExternalPlatformError::new(
                        "external_platform.netease_response_invalid",
                        format!("网易云用户歌单分页重复返回歌单 {id}，未执行不完整引入"),
                    ));
                }
                playlists.push(playlist.clone());
            }

            match netease_user_playlist_page_state(
                consumed,
                received,
                PAGE_SIZE,
                response_total,
                more,
            ) {
                NeteaseUserPlaylistPageState::Complete => return Ok(playlists),
                NeteaseUserPlaylistPageState::Continue => {
                    offset = offset.checked_add(received).ok_or_else(|| {
                        ExternalPlatformError::new(
                            "external_platform.netease_response_invalid",
                            "网易云用户歌单分页游标溢出，未执行不完整引入",
                        )
                    })?;
                }
                NeteaseUserPlaylistPageState::EarlyEnd => {
                    return Err(ExternalPlatformError::new(
                        "external_platform.netease_response_invalid",
                        "网易云用户歌单分页提前结束，未执行不完整引入",
                    ));
                }
                NeteaseUserPlaylistPageState::CountMismatch => {
                    return Err(ExternalPlatformError::new(
                        "external_platform.netease_response_invalid",
                        "网易云用户歌单分页的 total/more 与实际数量矛盾，未执行不完整引入",
                    ));
                }
            }
        }

        Err(ExternalPlatformError::new(
            "external_platform.netease_response_invalid",
            "网易云用户歌单分页超过安全上限，未执行不完整引入",
        ))
    }

    async fn netease_fetch_account(
        &self,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<Option<Value>> {
        for url in [
            "https://music.163.com/api/nuser/account/get",
            "https://music.163.com/api/w/nuser/account/get",
        ] {
            if let Ok(body) = self.netease_get(url, cookie).await {
                if let Some(profile) = body.get("profile") {
                    return Ok(Some(profile.clone()));
                }
            }
        }
        Ok(None)
    }

    async fn netease_playlist_tracks(
        &self,
        playlist_id: i64,
        fallback_expected_total: Option<usize>,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<Vec<Value>> {
        let mut observed_total = fallback_expected_total;
        let url = format!("https://music.163.com/api/playlist/detail?id={playlist_id}");
        if let Ok(body) = self.netease_get(&url, cookie).await {
            if let Some(total) = netease_playlist_declared_total(&body) {
                if observed_total.is_some_and(|previous| previous != total) {
                    return Err(ExternalPlatformError::new(
                        "external_platform.netease_response_invalid",
                        format!("网易云歌单 {playlist_id} 的 trackCount 在读取期间发生变化"),
                    ));
                }
                observed_total = Some(total);
            }
            match netease_playlist_snapshot(&body) {
                Ok(Some(snapshot)) => {
                    return self
                        .netease_resolve_playlist_tracks(playlist_id, snapshot, cookie)
                        .await;
                }
                Ok(None) => {}
                Err(message) => {
                    return Err(ExternalPlatformError::new(
                        "external_platform.netease_response_invalid",
                        format!("网易云歌单 {playlist_id} {message}，未执行不完整引入"),
                    ));
                }
            }
        }
        let (params, enc_sec_key) = weapi_encrypt(&json!({
            "id": playlist_id,
            "n": 1000,
            "s": 8,
        }))?;
        let body = self
            .netease_post_weapi(
                "https://music.163.com/weapi/v3/playlist/detail",
                &params,
                &enc_sec_key,
                cookie,
            )
            .await?;
        if let Some(total) = netease_playlist_declared_total(&body) {
            if observed_total.is_some_and(|previous| previous != total) {
                return Err(ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    format!("网易云歌单 {playlist_id} 的 trackCount 在读取期间发生变化"),
                ));
            }
        }
        let snapshot = netease_playlist_snapshot(&body)
            .map_err(|message| {
                ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    format!("网易云歌单 {playlist_id} {message}，未执行不完整引入"),
                )
            })?
            .ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    format!(
                        "网易云歌单 {playlist_id} 响应缺少权威 trackCount/trackIds，未执行不完整引入"
                    ),
                )
            })?;
        self.netease_resolve_playlist_tracks(playlist_id, snapshot, cookie)
            .await
    }

    async fn netease_resolve_playlist_tracks(
        &self,
        playlist_id: i64,
        snapshot: NeteasePlaylistSnapshot,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<Vec<Value>> {
        const DETAIL_BATCH_SIZE: usize = 200;
        const MAX_DETAIL_BATCHES: usize = 5_000;

        if snapshot.track_ids.is_empty() {
            return Ok(Vec::new());
        }
        if snapshot.embedded_tracks.len() == snapshot.track_ids.len() {
            return Ok(snapshot.embedded_tracks);
        }

        let mut details = HashMap::with_capacity(snapshot.track_ids.len());
        for track in snapshot.embedded_tracks {
            let id = json_i64(&track, &["id"]).ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    format!("网易云歌单 {playlist_id} 内嵌歌曲缺少 id"),
                )
            })?;
            details.insert(id, track);
        }
        let missing_ids = snapshot
            .track_ids
            .iter()
            .copied()
            .filter(|id| !details.contains_key(id))
            .collect::<Vec<_>>();
        let detail_batches = missing_ids.len().div_ceil(DETAIL_BATCH_SIZE);
        if detail_batches > MAX_DETAIL_BATCHES {
            return Err(ExternalPlatformError::new(
                "external_platform.netease_response_invalid",
                format!("网易云歌单 {playlist_id} 歌曲详情批次数超过安全上限"),
            ));
        }

        for batch in missing_ids.chunks(DETAIL_BATCH_SIZE) {
            let requested = batch.iter().copied().collect::<HashSet<_>>();
            let descriptor = serde_json::to_string(
                &batch.iter().map(|id| json!({"id": id})).collect::<Vec<_>>(),
            )
            .map_err(|_| {
                ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    format!("网易云歌单 {playlist_id} 歌曲详情请求无法编码"),
                )
            })?;
            let (params, enc_sec_key) = weapi_encrypt(&json!({"c": descriptor}))?;
            let body = self
                .netease_post_weapi(
                    "https://music.163.com/weapi/v3/song/detail",
                    &params,
                    &enc_sec_key,
                    cookie,
                )
                .await?;
            let songs = json_array(&body, &["songs"])
                .or_else(|| json_array(&body, &["result", "songs"]))
                .ok_or_else(|| {
                    ExternalPlatformError::new(
                        "external_platform.netease_response_invalid",
                        format!("网易云歌单 {playlist_id} 歌曲详情响应缺少 songs"),
                    )
                })?;
            if songs.is_empty() {
                return Err(ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    format!("网易云歌单 {playlist_id} 歌曲详情分页提前返回空结果"),
                ));
            }
            let mut returned = HashSet::with_capacity(songs.len());
            for song in songs {
                let id = json_i64(song, &["id"])
                    .filter(|id| *id > 0)
                    .ok_or_else(|| {
                        ExternalPlatformError::new(
                            "external_platform.netease_response_invalid",
                            format!("网易云歌单 {playlist_id} 歌曲详情缺少有效 id"),
                        )
                    })?;
                if !requested.contains(&id) || !returned.insert(id) || details.contains_key(&id) {
                    return Err(ExternalPlatformError::new(
                        "external_platform.netease_response_invalid",
                        format!("网易云歌单 {playlist_id} 歌曲详情返回重复或非请求歌曲 {id}"),
                    ));
                }
                details.insert(id, song.clone());
            }
            if returned.len() != requested.len() {
                return Err(ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    format!("网易云歌单 {playlist_id} 歌曲详情缺失，未执行不完整引入"),
                ));
            }
        }

        let mut ordered = Vec::with_capacity(snapshot.track_ids.len());
        for id in snapshot.track_ids {
            let song = details.remove(&id).ok_or_else(|| {
                ExternalPlatformError::new(
                    "external_platform.netease_response_invalid",
                    format!("网易云歌单 {playlist_id} 歌曲 {id} 缺少详情"),
                )
            })?;
            ordered.push(song);
        }
        if !details.is_empty() {
            return Err(ExternalPlatformError::new(
                "external_platform.netease_response_invalid",
                format!("网易云歌单 {playlist_id} 歌曲详情集合与 trackIds 不一致"),
            ));
        }
        Ok(ordered)
    }

    async fn netease_post_weapi(
        &self,
        url: &str,
        params: &str,
        enc_sec_key: &str,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<Value> {
        self.netease_post_weapi_with_cookies(url, params, enc_sec_key, cookie)
            .await
            .map(|(body, _)| body)
    }

    async fn netease_post_weapi_with_cookies(
        &self,
        url: &str,
        params: &str,
        enc_sec_key: &str,
        cookie: Option<&str>,
    ) -> ExternalPlatformResult<(Value, Vec<String>)> {
        let mut request = self.http.post(url).form(&[
            ("params", params.to_owned()),
            ("encSecKey", enc_sec_key.to_owned()),
        ]);
        for (key, value) in self.netease_headers(cookie) {
            request = request.header(&key, &value);
        }
        let response = request.send().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.netease_network", error.to_string())
        })?;
        let set_cookies = extract_set_cookie_headers(&response);
        let status = response.status();
        let bytes = response.bytes().await.map_err(|error| {
            ExternalPlatformError::new("external_platform.netease_network", error.to_string())
        })?;
        if !status.is_success() {
            return Err(ExternalPlatformError::new(
                "external_platform.netease_http_error",
                format!("网易云接口返回 HTTP {status}"),
            ));
        }
        let body = serde_json::from_slice(&bytes).map_err(|_| {
            ExternalPlatformError::new(
                "external_platform.netease_response_invalid",
                "网易云接口响应无法解析",
            )
        })?;
        Ok((body, set_cookies))
    }

    pub(crate) async fn netease_prepare_audio(
        &self,
        owner_id: &str,
        entry: &ExternalIndexV2Entry,
    ) -> ExternalPlatformResult<ExternalIndexV2LaunchPreparation> {
        let credential = self.netease_load_credential(owner_id)?;
        let song_id = entry
            .source_fields
            .get("song_id")
            .and_then(Value::as_i64)
            .or_else(|| entry.remote_id.parse::<i64>().ok())
            .ok_or_else(|| {
                ExternalPlatformError::new("external_platform.remote_gone", "该音乐原址已失联")
            })?;
        let url = format!(
            "https://music.163.com/api/song/enhance/player/url/v1?encodeType=flac&ids=[{song_id}]&level=higher"
        );
        let body = self.netease_get(&url, Some(&credential.cookie)).await?;
        let first = json_array(&body, &["data"])
            .and_then(|list| list.first().cloned())
            .unwrap_or(Value::Null);
        let code = json_i64(&first, &["code"]).unwrap_or(-1);
        let stream_url = json_str(&first, &["url"]).filter(|url| !url.is_empty());
        let stream_url = match stream_url {
            Some(url) => Some(url),
            None if code == 200 => {
                let fallback =
                    format!("https://music.163.com/song/media/outer/url?id={song_id}.mp3");
                Some(fallback)
            }
            None => None,
        };
        let Some(stream_url) = stream_url else {
            let fee = json_i64(&entry.source_fields, &["fee"]).unwrap_or(0);
            return Err(ExternalPlatformError::new(
                if fee > 0 || code == 200 {
                    "external_platform.auth_required"
                } else {
                    "external_platform.remote_gone"
                },
                if fee > 0 || code == 200 {
                    "账号权限不足"
                } else {
                    "该音乐原址已失联"
                },
            ));
        };
        let (lyrics_lrc, lyrics_tlrc) = self
            .netease_fetch_lyrics(song_id)
            .await
            .unwrap_or((None, None));
        Ok(ExternalIndexV2LaunchPreparation::AudioReady {
            entry: Box::new(entry.clone()),
            mime_type: audio_mime_type_from_url(&stream_url).to_owned(),
            stream_url,
            lyrics_lrc,
            lyrics_tlrc,
        })
    }

    async fn netease_fetch_lyrics(
        &self,
        song_id: i64,
    ) -> ExternalPlatformResult<(Option<String>, Option<String>)> {
        let url = format!("https://music.163.com/api/song/lyric/?id={song_id}&lv=-1&kv=-1&tv=-1");
        let body = self.netease_get(&url, None).await?;
        Ok((
            json_str(&body, &["lrc", "lyric"]).filter(|text| !text.trim().is_empty()),
            json_str(&body, &["tlyric", "lyric"]).filter(|text| !text.trim().is_empty()),
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NeteaseUserPlaylistPageState {
    Continue,
    Complete,
    EarlyEnd,
    CountMismatch,
}

#[derive(Clone, Debug)]
struct NeteasePlaylistSnapshot {
    track_ids: Vec<i64>,
    embedded_tracks: Vec<Value>,
}

fn netease_user_playlist_total(body: &Value) -> Option<usize> {
    [
        json_i64(body, &["total"]),
        json_i64(body, &["count"]),
        json_i64(body, &["playlistCount"]),
        json_i64(body, &["result", "total"]),
        json_i64(body, &["result", "count"]),
        json_i64(body, &["result", "playlistCount"]),
    ]
    .into_iter()
    .flatten()
    .find_map(|value| (value >= 0).then(|| usize::try_from(value).ok()).flatten())
}

fn netease_user_playlist_more(body: &Value) -> Option<bool> {
    json_bool(body, &["more"]).or_else(|| json_bool(body, &["result", "more"]))
}

fn netease_user_playlist_page_state(
    consumed: usize,
    received: usize,
    page_size: usize,
    expected_total: Option<usize>,
    more: Option<bool>,
) -> NeteaseUserPlaylistPageState {
    if received == 0 && more == Some(true) {
        return NeteaseUserPlaylistPageState::EarlyEnd;
    }
    if let Some(total) = expected_total {
        if consumed > total {
            return NeteaseUserPlaylistPageState::CountMismatch;
        }
        if consumed == total {
            return if more == Some(true) {
                NeteaseUserPlaylistPageState::CountMismatch
            } else {
                NeteaseUserPlaylistPageState::Complete
            };
        }
        if more == Some(false) {
            return NeteaseUserPlaylistPageState::CountMismatch;
        }
        if received == 0 || (received < page_size && more.is_none()) {
            return NeteaseUserPlaylistPageState::EarlyEnd;
        }
        return NeteaseUserPlaylistPageState::Continue;
    }
    match more {
        Some(true) => NeteaseUserPlaylistPageState::Continue,
        Some(false) => NeteaseUserPlaylistPageState::Complete,
        None if received < page_size => NeteaseUserPlaylistPageState::Complete,
        None => NeteaseUserPlaylistPageState::Continue,
    }
}

fn netease_playlist_node(body: &Value) -> Option<&Value> {
    body.get("playlist")
        .filter(|value| value.is_object())
        .or_else(|| {
            body.get("result")
                .and_then(|value| value.get("playlist"))
                .filter(|value| value.is_object())
        })
        .or_else(|| body.get("result").filter(|value| value.is_object()))
}

fn netease_playlist_declared_total(body: &Value) -> Option<usize> {
    let node = netease_playlist_node(body)?;
    json_i64(node, &["trackCount"])
        .filter(|value| *value >= 0)
        .and_then(|value| usize::try_from(value).ok())
}

fn netease_playlist_snapshot(
    body: &Value,
) -> Result<Option<NeteasePlaylistSnapshot>, &'static str> {
    const MAX_TRACKS: usize = 1_000_000;

    let Some(node) = netease_playlist_node(body) else {
        return Ok(None);
    };
    let track_count = match node.get("trackCount") {
        None | Some(Value::Null) => return Ok(None),
        Some(_) => json_i64(node, &["trackCount"])
            .filter(|value| *value >= 0)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or("包含无效 trackCount")?,
    };
    if track_count > MAX_TRACKS {
        return Err("歌曲总数超过安全上限");
    }
    let track_id_values = match node.get("trackIds") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(values)) => values,
        Some(_) => return Err("trackIds 不是数组"),
    };
    if track_id_values.len() != track_count {
        return Err("trackCount 与 trackIds 数量不一致");
    }

    let mut track_ids = Vec::with_capacity(track_id_values.len());
    let mut seen_track_ids = HashSet::with_capacity(track_id_values.len());
    for value in track_id_values {
        let id = netease_positive_id(value).ok_or("trackIds 包含无效歌曲标识")?;
        if !seen_track_ids.insert(id) {
            return Err("trackIds 包含重复歌曲标识");
        }
        track_ids.push(id);
    }

    let embedded_tracks = match node.get("tracks") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values.clone(),
        Some(_) => return Err("tracks 不是数组"),
    };
    if embedded_tracks.len() > track_count {
        return Err("内嵌 tracks 数量超过 trackCount");
    }
    let mut embedded_ids = Vec::with_capacity(embedded_tracks.len());
    let mut seen_embedded_ids = HashSet::with_capacity(embedded_tracks.len());
    for track in &embedded_tracks {
        let id = netease_positive_id(track).ok_or("内嵌 tracks 包含无效歌曲标识")?;
        if !seen_track_ids.contains(&id) || !seen_embedded_ids.insert(id) {
            return Err("内嵌 tracks 包含重复或非权威歌曲标识");
        }
        embedded_ids.push(id);
    }
    if embedded_tracks.len() == track_count && embedded_ids != track_ids {
        return Err("完整 tracks 顺序与 trackIds 不一致");
    }
    Ok(Some(NeteasePlaylistSnapshot {
        track_ids,
        embedded_tracks,
    }))
}

fn netease_positive_id(value: &Value) -> Option<i64> {
    let id = match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.parse::<i64>().ok(),
        Value::Object(_) => json_i64(value, &["id"]),
        _ => None,
    }?;
    (id > 0).then_some(id)
}

fn netease_client_cookie_header(client: &NeteaseMusicClient) -> String {
    let mut pairs = client
        .cookies()
        .into_iter()
        .filter(|cookie| !cookie.name.is_empty() && !cookie.value.is_empty())
        .map(|cookie| (cookie.name, cookie.value))
        .collect::<Vec<_>>();
    pairs.sort_by(|left, right| left.0.cmp(&right.0));
    cookie_header(&pairs)
}

fn cookie_header_value(cookie_header: &str, name: &str) -> Option<String> {
    cookie_header.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        let value = value.trim();
        (key.trim().eq_ignore_ascii_case(name) && !value.is_empty()).then(|| value.to_owned())
    })
}

fn weapi_encrypt(data: &Value) -> ExternalPlatformResult<(String, String)> {
    let random_key = random_netease_key();
    let first = aes_cbc_encrypt_raw(
        data.to_string().as_bytes(),
        WEAPI_SECRET.as_bytes(),
        WEAPI_IV.as_bytes(),
    )?;
    let first_b64 = base64::engine::general_purpose::STANDARD.encode(&first);
    let second = aes_cbc_encrypt_raw(first_b64.as_bytes(), &random_key, WEAPI_IV.as_bytes())?;
    let mut reversed = random_key;
    reversed.reverse();
    let modulus = rsa::BigUint::parse_bytes(WEAPI_MODULUS.as_bytes(), 16).ok_or_else(|| {
        ExternalPlatformError::new("external_platform.crypto_invalid", "网易云 RSA 模数无效")
    })?;
    let exponent = rsa::BigUint::parse_bytes(WEAPI_EXPONENT.as_bytes(), 10).ok_or_else(|| {
        ExternalPlatformError::new("external_platform.crypto_invalid", "网易云 RSA 指数无效")
    })?;
    let mut padded = vec![0_u8; 128];
    padded[128 - reversed.len()..].copy_from_slice(&reversed);
    let message = rsa::BigUint::from_bytes_be(&padded);
    let encrypted = message.modpow(&exponent, &modulus);
    let encrypted_bytes = encrypted.to_bytes_be();
    let mut enc_sec_key_bytes = vec![0_u8; 128];
    enc_sec_key_bytes[128 - encrypted_bytes.len()..].copy_from_slice(&encrypted_bytes);
    Ok((
        base64::engine::general_purpose::STANDARD.encode(&second),
        hex::encode(enc_sec_key_bytes),
    ))
}

fn random_netease_key() -> [u8; 16] {
    const CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut bytes = [0_u8; 64];
    let mut out = [0_u8; 16];
    for slot in out.iter_mut() {
        let _ = getrandom::fill(&mut bytes);
        *slot = CHARS[usize::from(bytes[0]) % CHARS.len()];
    }
    out
}

fn netease_song_candidate(song: &Value) -> Option<ExternalIndexV2ImportCandidate> {
    let id = json_i64(song, &["id"])?;
    let name = json_str(song, &["name"])?;
    let artists = json_array(song, &["artists"])
        .or_else(|| json_array(song, &["ar"]))
        .cloned()
        .unwrap_or_default();
    let artist = artists
        .iter()
        .filter_map(|item| json_str(item, &["name"]))
        .collect::<Vec<_>>()
        .join("/");
    let album = json_str(song, &["album", "name"])
        .or_else(|| json_str(song, &["al", "name"]))
        .unwrap_or_default();
    let duration_ms = json_i64(song, &["duration"]).unwrap_or(0).max(0);
    let fee = json_i64(song, &["fee"]).unwrap_or(0);
    let mut source_fields = serde_json::Map::new();
    source_fields.insert("name".to_owned(), json!(name));
    source_fields.insert("song_id".to_owned(), json!(id));
    source_fields.insert("artist".to_owned(), json!(artist));
    source_fields.insert("album".to_owned(), json!(album));
    if let Some(cover_url) = json_str(song, &["album", "picUrl"])
        .or_else(|| json_str(song, &["al", "picUrl"]))
        .and_then(|url| normalize_netease_cover_url(&url))
    {
        source_fields.insert("cover_url".to_owned(), json!(cover_url));
    }
    source_fields.insert("duration_seconds".to_owned(), json!(duration_ms / 1000));
    source_fields.insert("fee".to_owned(), json!(fee));
    let mechanical_name = if artist.is_empty() {
        name.clone()
    } else {
        format!("{artist} - {name}")
    };
    Some(candidate(
        "music_song",
        Some(NETMUSIC_NETEASE_CHANNEL),
        &id.to_string(),
        Some(format!("https://music.163.com/#/song?id={id}")),
        &mechanical_name,
        Value::Object(source_fields),
        ExternalIndexV2UsagePipeline::Audio,
    ))
}

fn normalize_netease_cover_url(value: &str) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::{
        NeteaseUserPlaylistPageState, cookie_header_value, netease_client_cookie_header,
        netease_playlist_snapshot, netease_song_candidate, netease_user_playlist_more,
        netease_user_playlist_page_state, netease_user_playlist_total, weapi_encrypt,
    };
    use netease_music::NeteaseMusicClient;
    use serde_json::json;

    #[test]
    fn weapi_encrypt_produces_params_and_raw_rsa_sec_key() {
        let (params, enc_sec_key) = weapi_encrypt(&json!({ "type": 1 })).expect("weapi encrypt");
        assert!(!params.is_empty());
        assert!(
            params
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '+' || ch == '/' || ch == '=')
        );
        assert_eq!(enc_sec_key.len(), 256);
        assert!(enc_sec_key.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn stateful_login_cookie_header_preserves_device_and_account_cookies() {
        let client = NeteaseMusicClient::new().expect("client");
        client.prepare_login_context();
        client.set_cookie("MUSIC_U", "account-token");
        client.set_cookie("__csrf", "csrf-token");

        let cookie = netease_client_cookie_header(&client);
        assert!(cookie.contains("MUSIC_U=account-token"));
        assert!(cookie.contains("__csrf=csrf-token"));
        assert!(cookie.contains("deviceId="));
        assert!(cookie.contains("sDeviceId="));
        assert!(cookie.contains("appver=3.1.17"));
        assert_eq!(
            cookie_header_value(&cookie, "MUSIC_U").as_deref(),
            Some("account-token")
        );
        assert!(cookie_header_value("MUSIC_U=; os=pc", "MUSIC_U").is_none());
    }

    #[test]
    fn user_playlist_pagination_enforces_total_and_more() {
        assert_eq!(
            netease_user_playlist_total(&json!({"result": {"total": "401"}})),
            Some(401)
        );
        assert_eq!(
            netease_user_playlist_more(&json!({"result": {"more": true}})),
            Some(true)
        );
        assert_eq!(
            netease_user_playlist_page_state(200, 200, 200, Some(401), Some(true)),
            NeteaseUserPlaylistPageState::Continue
        );
        assert_eq!(
            netease_user_playlist_page_state(401, 1, 200, Some(401), Some(false)),
            NeteaseUserPlaylistPageState::Complete
        );
        assert_eq!(
            netease_user_playlist_page_state(400, 0, 200, Some(401), Some(true)),
            NeteaseUserPlaylistPageState::EarlyEnd
        );
        assert_eq!(
            netease_user_playlist_page_state(400, 200, 200, Some(401), Some(false)),
            NeteaseUserPlaylistPageState::CountMismatch
        );
    }

    #[test]
    fn playlist_snapshot_accepts_result_variant_and_partial_details() {
        let snapshot = netease_playlist_snapshot(&json!({
            "result": {
                "trackCount": 3,
                "trackIds": [{"id": 11}, {"id": 12}, {"id": 13}],
                "tracks": [
                    {"id": 11, "name": "one"},
                    {"id": 13, "name": "three"}
                ]
            }
        }))
        .expect("valid snapshot")
        .expect("snapshot authority");

        assert_eq!(snapshot.track_ids, vec![11, 12, 13]);
        assert_eq!(snapshot.embedded_tracks.len(), 2);
    }

    #[test]
    fn playlist_snapshot_rejects_incomplete_or_repeated_authority() {
        assert!(
            netease_playlist_snapshot(&json!({
                "playlist": {
                    "trackCount": 3,
                    "trackIds": [{"id": 11}, {"id": 12}],
                    "tracks": []
                }
            }))
            .is_err()
        );
        assert!(
            netease_playlist_snapshot(&json!({
                "playlist": {
                    "trackCount": 2,
                    "trackIds": [{"id": 11}, {"id": 11}],
                    "tracks": []
                }
            }))
            .is_err()
        );
    }

    #[test]
    fn song_candidate_keeps_remote_cover_as_source_metadata() {
        let candidate = netease_song_candidate(&json!({
            "id": 42,
            "name": "No remote artwork",
            "ar": [{"name": "Artist"}],
            "al": {
                "name": "Album",
                "picUrl": "https://p3.music.126.net/example.jpg"
            },
            "duration": 180_000,
            "fee": 0
        }))
        .expect("song candidate");

        assert_eq!(
            candidate.source_fields["cover_url"],
            json!("https://p3.music.126.net/example.jpg")
        );
    }
}
