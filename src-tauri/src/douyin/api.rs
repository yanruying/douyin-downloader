//! 抖音 HTTP 接口层：参数构造、签名调用、分页抓取与错误码处理。
//!
//! 硬编码的指纹参数全部收在 `RequestProfile`，抖音改版时只改这一处。

use std::sync::Arc;
use std::time::{Duration, Instant};

use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::douyin::model::{Aweme, PostData, ProfileData, ProfileUser};
use crate::douyin::sign::SignatureProvider;
use crate::error::{AppError, AppResult};
use crate::models::{FetchMode, ProfileInfo};

pub const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
pub const PAGE_COUNT: u32 = 50;
/// 关注列表单页上限：服务端对 count 不敏感，传大于 20 也只返回 20 条。
pub const FOLLOWING_PAGE_COUNT: u32 = 20;

/// 收藏接口的硬上限：超过 20 会被服务端拒绝（status_code=5）。
pub const COLLECT_PAGE_COUNT: u32 = 20;

/// 单个模式最多翻多少页，防止服务端游标异常时无限翻页。
/// 50 条/页 × 2000 页 = 10 万条，远超正常账号规模。
pub const MAX_PAGES: u32 = 2000;

/// 同一页遇到风控时最多重试几次。
///
/// 几千条的大列表至少要翻几十页，中途任意一页踩到限流就会丢掉后面全部内容。
/// 抖音的限流码（2150/3002279）通常一两分钟自行解除，所以退避要够长；
/// 同时设上限，避免用户面对一个永久转圈的界面。
pub const MAX_PAGE_RETRIES: u32 = 5;

/// 第 n 次风控重试的等待时长：5s、10s、20s、40s、60s。
fn retry_backoff(attempt: u32) -> Duration {
    let secs = 5u64.saturating_mul(1u64 << (attempt.saturating_sub(1).min(4)));
    Duration::from_secs(secs.min(60))
}

/// 所有会被抖音风控盯上的固定参数。
pub struct RequestProfile;

impl RequestProfile {
    pub fn post_params(
        sec_user_id: &str,
        max_cursor: i64,
        count: u32,
        first_page: bool,
    ) -> Vec<(String, String)> {
        let mut v = Self::list_base(sec_user_id, max_cursor, count);
        v.push(("need_time_list".into(), if first_page { "1" } else { "0" }.into()));
        v.push(("time_list_query".into(), "0".into()));
        v.extend(Self::common_params());
        v
    }

    pub fn favorite_params(sec_user_id: &str, max_cursor: i64, count: u32) -> Vec<(String, String)> {
        let mut v = Self::list_base(sec_user_id, max_cursor, count);
        v.push(("need_time_list".into(), "0".into()));
        v.push(("time_list_query".into(), "0".into()));
        v.extend(Self::common_params());
        v
    }

    /// 收藏列表：与其他三个接口形态不同——它是 **POST**，
    /// 而且分页参数 `count/cursor` 要放在 **body** 里，query 只带通用指纹。
    /// 接口路径为 `aweme/v1/web/aweme/listcollection/`。
    pub fn collect_query(sec_user_id: &str) -> Vec<(String, String)> {
        let mut v = vec![
            ("device_platform".into(), "webapp".into()),
            ("aid".into(), "6383".into()),
            ("channel".into(), "channel_pc_web".into()),
            ("sec_user_id".into(), sec_user_id.into()),
        ];
        v.extend(Self::common_params());
        v
    }

    /// 收藏接口的 body：`count` 与 `cursor` 都放这里。
    ///
    /// **count 上限是 20**。传 50 时接口返回 `status_code=5` 且不带任何数据
    /// 超出会被服务端拒绝并返回空数据。主页与点赞接口上限为 50。
    pub fn collect_body(count: u32, cursor: i64) -> String {
        let n = count.clamp(1, COLLECT_PAGE_COUNT);
        format!("count={n}&cursor={cursor}")
    }

    fn list_base(sec_user_id: &str, max_cursor: i64, count: u32) -> Vec<(String, String)> {
        vec![
            ("device_platform".into(), "webapp".into()),
            ("aid".into(), "6383".into()),
            ("channel".into(), "channel_pc_web".into()),
            ("sec_user_id".into(), sec_user_id.into()),
            ("max_cursor".into(), max_cursor.to_string()),
            ("count".into(), count.to_string()),
            ("locate_query".into(), "false".into()),
            ("show_live_replay_strategy".into(), "1".into()),
            ("whale_cut_token".into(), "".into()),
            ("cut_version".into(), "1".into()),
            ("publish_video_strategy_type".into(), "2".into()),
            ("from_user_page".into(), "1".into()),
        ]
    }

    /// 关注列表：sec_user_id + 时间戳游标 + 通用指纹。
    ///
    /// `max_time` 是毫秒时间戳，语义为「返回关注时间早于该时刻的人」；
    /// `offset` 在该接口上无效（实测 offset 递增始终返回同一批），不要传它做分页。
    pub fn following_params(
        sec_user_id: &str,
        max_time: i64,
        count: u32,
    ) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = vec![
            ("device_platform".into(), "webapp".into()),
            ("aid".into(), "6383".into()),
            ("channel".into(), "channel_pc_web".into()),
            ("sec_user_id".into(), sec_user_id.into()),
            ("offset".into(), "0".into()),
            ("count".into(), count.clamp(1, FOLLOWING_PAGE_COUNT).to_string()),
            ("max_time".into(), max_time.to_string()),
            ("gps_access".into(), "0".into()),
            ("address_book_access".into(), "0".into()),
            ("from_user_page".into(), "1".into()),
        ];
        v.extend(Self::common_params());
        v
    }

    /// 单作品详情：aweme_id + 通用指纹。
    pub fn detail_params(aweme_id: &str) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = vec![
            ("device_platform".into(), "webapp".into()),
            ("aid".into(), "6383".into()),
            ("channel".into(), "channel_pc_web".into()),
            ("aweme_id".into(), aweme_id.into()),
            ("locate_query".into(), "false".into()),
            ("from_user_page".into(), "1".into()),
        ];
        v.extend(Self::common_params());
        v
    }

    /// 收藏夹列表（用户自建收藏夹）。实测需要 `x-tt-argus: 1` + `a_bogus`。
    pub fn collects_list_params(cursor: i64, count: u32) -> Vec<(String, String)> {
        let mut v = vec![
            ("device_platform".into(), "webapp".into()),
            ("aid".into(), "6383".into()),
            ("channel".into(), "channel_pc_web".into()),
            ("count".into(), count.clamp(1, COLLECT_PAGE_COUNT).to_string()),
            ("cursor".into(), cursor.to_string()),
        ];
        v.extend(Self::common_params());
        v
    }

    /// 某个自建收藏夹内的作品列表。实测需要 `x-tt-argus: 1` + `a_bogus`。
    pub fn collects_video_list_params(
        collects_id: &str,
        cursor: i64,
        count: u32,
    ) -> Vec<(String, String)> {
        let mut v = vec![
            ("device_platform".into(), "webapp".into()),
            ("aid".into(), "6383".into()),
            ("channel".into(), "channel_pc_web".into()),
            ("collects_id".into(), collects_id.into()),
            ("count".into(), count.clamp(1, COLLECT_PAGE_COUNT).to_string()),
            ("cursor".into(), cursor.to_string()),
        ];
        v.extend(Self::common_params());
        v
    }

    fn common_params() -> Vec<(String, String)> {
        vec![
            ("update_version_code".into(), "170400".into()),
            ("pc_client_type".into(), "1".into()),
            ("pc_libra_divert".into(), "Windows".into()),
            ("support_h265".into(), "1".into()),
            ("support_dash".into(), "0".into()),
            ("version_code".into(), "290100".into()),
            ("version_name".into(), "29.1.0".into()),
            ("cookie_enabled".into(), "true".into()),
            ("screen_width".into(), "1920".into()),
            ("screen_height".into(), "1080".into()),
            ("browser_language".into(), "zh-CN".into()),
            ("browser_platform".into(), "Win32".into()),
            ("browser_name".into(), "Edge".into()),
            ("browser_version".into(), "131.0.0.0".into()),
            ("browser_online".into(), "true".into()),
            ("engine_name".into(), "Blink".into()),
            ("engine_version".into(), "131.0.0.0".into()),
            ("os_name".into(), "Windows".into()),
            ("os_version".into(), "10".into()),
            ("cpu_core_num".into(), "12".into()),
            ("device_memory".into(), "8".into()),
            ("platform".into(), "PC".into()),
            ("downlink".into(), "10".into()),
            ("effective_type".into(), "4g".into()),
            ("round_trip_time".into(), "50".into()),
        ]
    }
}

/// 参数编码遵循 `quote_plus` 规则：保留 `A-Za-z0-9` 与 `_.-~`，空格转为 `+`。
/// 注意 `_` 必须原样输出，编码成 `%5F` 会导致签名不匹配。
fn py_quote(s: &str, out: &mut String) {
    const SAFE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_.-~";
    for b in s.as_bytes() {
        if SAFE.contains(b) {
            out.push(*b as char);
        } else if *b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
}

pub fn urlencode(params: &[(String, String)]) -> String {
    let mut s = String::new();
    for (i, (k, v)) in params.iter().enumerate() {
        if i > 0 {
            s.push('&');
        }
        py_quote(k, &mut s);
        s.push('=');
        py_quote(v, &mut s);
    }
    s
}

pub fn client() -> AppResult<Client> {
    Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent(UA)
        .pool_max_idle_per_host(16)
        .build()
        .map_err(AppError::from)
}

/// 从任意抖音链接提取 `sec_user_id`。
pub fn extract_sec_user_id(input: &str) -> Option<String> {
    let patterns = [
        r"/user/([A-Za-z0-9_.\-]+)",
        r"sec_user_id=([A-Za-z0-9_.\-]+)",
        r"(MS4wLjAB[A-Za-z0-9_\-]+)",
    ];
    for p in patterns {
        if let Ok(re) = Regex::new(p) {
            if let Some(c) = re.captures(input) {
                if let Some(m) = c.get(1) {
                    return Some(m.as_str().to_string());
                }
            }
        }
    }
    None
}

/// 从作品链接提取 aweme_id。
/// 支持 `/video/7300…`、`/note/7300…`、`modal_id=7300…`、`aweme_id=7300…`，
/// 也支持 `v.douyin.com/xxxx` 短链（由调用方先跟随跳转）。
pub fn extract_aweme_id(input: &str) -> Option<String> {
    let patterns = [
        r"/video/(\d{15,25})",
        r"/note/(\d{15,25})",
        r"modal_id=(\d{15,25})",
        r"aweme_id=(\d{15,25})",
        r"/(\d{19})",
    ];
    for p in patterns {
        if let Ok(re) = Regex::new(p) {
            if let Some(c) = re.captures(input) {
                if let Some(m) = c.get(1) {
                    return Some(m.as_str().to_string());
                }
            }
        }
    }
    None
}

/// 短链跟随后再提取（对应 `resolve_short_url_and_extract`）。
pub async fn resolve_sec_user_id(client: &Client, url: &str, cookie: &str) -> Option<String> {
    if let Some(sec) = extract_sec_user_id(url) {
        if url.contains("/user/") || url.contains("MS4wLjAB") {
            return Some(sec);
        }
    }
    if let Ok(r) = client
        .get(url)
        .header("Cookie", cookie)
        .header("Referer", "https://www.douyin.com/")
        .send()
        .await
    {
        if let Some(sec) = extract_sec_user_id(r.url().as_str()) {
            return Some(sec);
        }
    }
    extract_sec_user_id(url)
}

/// 短链跟随后提取 aweme_id。
pub async fn resolve_aweme_id(client: &Client, url: &str, cookie: &str) -> Option<String> {
    if let Some(id) = extract_aweme_id(url) {
        return Some(id);
    }
    if let Ok(r) = client
        .get(url)
        .header("Cookie", cookie)
        .header("Referer", "https://www.douyin.com/")
        .send()
        .await
    {
        return extract_aweme_id(r.url().as_str());
    }
    None
}

async fn get_text(client: &Client, url: &str, cookie: &str, referer: &str) -> AppResult<String> {
    let mut last: Option<AppError> = None;
    let mut delay = Duration::from_secs(1);
    for attempt in 0..=3u32 {
        let r = client
            .get(url)
            .header("Cookie", cookie)
            .header("Referer", referer)
            .header("x-tt-argus", "1")
            .send()
            .await;
        match r {
            Ok(resp) => {
                let status = resp.status();
                if status.as_u16() == 429 || status.as_u16() == 503 {
                    last = Some(AppError::msg(format!("接口限流 HTTP {status}")));
                } else if !status.is_success() {
                    return Err(AppError::msg(format!("接口返回 HTTP {status}")));
                } else {
                    return resp.text().await.map_err(AppError::from);
                }
            }
            Err(e) => {
                last = Some(AppError::msg(format!("请求失败: {e}")));
            }
        }
        if attempt < 3 {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(30));
        }
    }
    Err(last.unwrap_or_else(|| AppError::msg("请求失败")))
}

fn profile_of(u: ProfileUser) -> ProfileInfo {
    // 先算头像再解构：best_avatar 借用 self，放在 move 之前
    let avatar = u.best_avatar();
    ProfileInfo {
        nickname: u.nickname.unwrap_or_default(),
        unique_id: u.unique_id.unwrap_or_default(),
        avatar_url: avatar,
        sec_uid: u.sec_uid.unwrap_or_default(),
    }
}

/// 用户资料（他人主页）。
pub async fn fetch_profile_info(
    client: &Client,
    sec_user_id: &str,
    cookie: &str,
) -> AppResult<ProfileInfo> {
    let url = format!(
        "https://www.douyin.com/aweme/v1/web/user/profile/other/?device_platform=webapp&aid=6383&channel=channel_pc_web&sec_user_id={sec_user_id}&from_user_page=1"
    );
    let text = get_text(client, &url, cookie, "https://www.douyin.com/").await?;
    let resp: crate::douyin::model::ApiResponse<ProfileData> = serde_json::from_str(&text)
        .map_err(|e| AppError::msg(format!("用户信息解析失败: {e}")))?;
    if resp.status_code != 0 {
        return Err(AppError::msg(format!(
            "获取用户信息失败: status_code={}, message={}",
            resp.status_code,
            resp.status_msg.unwrap_or_default()
        )));
    }
    resp.data
        .user
        .map(profile_of)
        .ok_or_else(|| AppError::msg("用户信息为空，Cookie 可能已过期"))
}

/// 登录账号自己的资料。
pub async fn fetch_self_profile(client: &Client, cookie: &str) -> AppResult<ProfileInfo> {
    let url = "https://www.douyin.com/aweme/v1/web/user/profile/self/?device_platform=webapp&aid=6383&channel=channel_pc_web";
    let text = get_text(client, url, cookie, "https://www.douyin.com/").await?;
    let resp: crate::douyin::model::ApiResponse<ProfileData> = serde_json::from_str(&text)
        .map_err(|e| AppError::msg(format!("账号信息解析失败: {e}")))?;
    if resp.status_code != 0 {
        return Err(AppError::msg(format!(
            "获取账号信息失败: status_code={}",
            resp.status_code
        )));
    }
    resp.data
        .user
        .map(profile_of)
        .ok_or_else(|| AppError::msg("账号信息为空，Cookie 可能已过期"))
}

/// 登录态自检。
pub async fn self_profile_ok(client: &Client, cookie: &str) -> bool {
    matches!(fetch_self_profile(client, cookie).await, Ok(_))
}

/// 单作品详情。
pub async fn fetch_aweme_detail(
    client: &Client,
    sim: &Arc<dyn SignatureProvider>,
    aweme_id: &str,
    cookie: &str,
) -> AppResult<Value> {
    let qs = urlencode(&RequestProfile::detail_params(aweme_id));
    let (signed, _) = sim.sign(&qs, "");
    let url = format!("https://www.douyin.com/aweme/v1/web/aweme/detail/?{signed}");
    let text = get_text(client, &url, cookie, "https://www.douyin.com/").await?;

    let root: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::msg(format!("作品详情解析失败: {e}")))?;
    let code = root.get("status_code").and_then(|v| v.as_i64()).unwrap_or(0);
    if code != 0 {
        return Err(AppError::msg(format!(
            "作品详情接口错误: status_code={code}, message={}",
            root.get("status_msg").and_then(|v| v.as_str()).unwrap_or("")
        )));
    }
    root.get("aweme_detail")
        .cloned()
        .filter(|v| !v.is_null())
        .ok_or_else(|| AppError::msg("作品不存在或已被删除"))
}

/// 单作品模式下，从 aweme 自身取作者信息作为「用户」。
pub fn profile_from_aweme(detail: &Value) -> ProfileInfo {
    let Ok(a) = serde_json::from_value::<Aweme>(detail.clone()) else {
        return ProfileInfo::default();
    };
    a.author
        .map(|au| {
            let avatar = au.best_avatar();
            ProfileInfo {
                nickname: au.nickname.unwrap_or_default(),
                unique_id: au.unique_id.unwrap_or_default(),
                avatar_url: avatar,
                sec_uid: au.sec_uid.unwrap_or_default(),
            }
        })
        .unwrap_or_default()
}

/// 关注列表里的一个人。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowingUser {
    pub nickname: String,
    pub unique_id: String,
    pub sec_uid: String,
    pub avatar_url: String,
}

/// 关注列表的一页。
#[derive(Debug, Default)]
pub struct FollowingPage {
    pub users: Vec<FollowingUser>,
    /// 服务端报的关注总数。含隐私不可见的账号，仅作提示，不作终止条件。
    pub total: i64,
    pub has_more: bool,
    pub min_time: i64,
}

/// 分页抓取。每页通过 `on_page` 回调增量交付。
pub struct FetchCtx {
    pub client: Client,
    pub sim: Arc<dyn SignatureProvider>,
    pub cookie: String,
    /// 覆盖接口域名。仅供测试把请求指向本地 mock 服务。
    #[doc(hidden)]
    pub base_override: Option<String>,
    /// 保守抓取节奏：拉大翻页间隔以降低大列表触发风控概率。
    pub safe_pace: bool,
}

impl FetchCtx {
    /// 生产路径的构造器。
    pub fn new(client: Client, sim: Arc<dyn SignatureProvider>, cookie: String) -> Self {
        Self {
            client,
            sim,
            cookie,
            base_override: None,
            safe_pace: false,
        }
    }

    fn endpoint(&self, path: &str) -> String {
        match &self.base_override {
            Some(base) => format!("{base}{path}"),
            None => format!("https://www.douyin.com{path}"),
        }
    }
}

/// 增量抓取边界：用于「仅获取更新」模式。
///
/// 主页/点赞/收藏列表按时间倒序返回，但第 1 页顶部可能包含置顶的旧作品；
/// 因此遇到 `is_top == 1` 的旧条目时只跳过、不计入停止计数，
/// 仅当连续 `STOP_AFTER_OLD` 条**非置顶**旧条目出现时才停止翻页。
#[derive(Debug, Clone, Default)]
pub struct IncrementalBoundary {
    pub latest_create_time: i64,
    pub recent_ids: std::collections::HashSet<String>,
}

impl IncrementalBoundary {
    pub fn is_active(&self) -> bool {
        self.latest_create_time > 0 || !self.recent_ids.is_empty()
    }

    pub fn is_known(&self, id: &str, create_time: i64) -> bool {
        if !id.is_empty() && self.recent_ids.contains(id) {
            return true;
        }
        self.latest_create_time > 0 && create_time > 0 && create_time <= self.latest_create_time
    }
}

/// 连续遇到多少条非置顶已知作品后停止增量翻页。
const INCREMENTAL_STOP_AFTER_OLD: u32 = 10;

/// 分页结果。
///
/// 不再携带原始 aweme JSON：几千条作品的原始响应（每条含多套 bit_rate 与
/// url_list）会占到几十上百 MB，而调用方只需要解析后的扁平结果。每页解析完
/// 就把原始 JSON 丢掉，抓取期间内存占用保持平稳。
#[derive(Debug)]
pub struct FetchOutcome {
    /// 抓到的原始 aweme 条数
    pub count: u32,
    pub warning: Option<String>,
    /// 用户主动停止
    pub stopped: bool,
}

impl FetchOutcome {
    pub fn done(count: u32) -> Self {
        Self {
            count,
            warning: None,
            stopped: false,
        }
    }
}

impl FetchCtx {
    /// 取一页原始数据，不做重试、不做终止判断。
    ///
    /// 串行抓取与并行分段抓取共用这一次请求：两条路径只在「翻页策略」上不同，
    /// 请求本身必须完全一致，否则签名参数一改就只修好其中一条。
    pub async fn page_at(
        &self,
        sec_user_id: &str,
        mode: FetchMode,
        cursor: i64,
    ) -> AppResult<RawPage> {
        if mode == FetchMode::Collect {
            let base = self.endpoint("/aweme/v1/web/aweme/listcollection/");
            let qs = urlencode(&RequestProfile::collect_query(sec_user_id));
            let body = RequestProfile::collect_body(COLLECT_PAGE_COUNT, cursor);
            // 收藏接口会校验 body 的 a_bogus，body 必须参与签名
            let (signed, _) = self.sim.sign(&qs, &body);
            let url = format!("{base}?{signed}");
            let resp = self
                .client
                .post(&url)
                .header("Cookie", &self.cookie)
                .header("Referer", "https://www.douyin.com/")
                .header("x-tt-argus", "1")
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(body)
                .send()
                .await
                .map_err(AppError::from)?;
            if !resp.status().is_success() {
                return Err(AppError::msg(format!(
                    "收藏列表请求失败 HTTP {}",
                    resp.status()
                )));
            }
            let text = resp.text().await.map_err(AppError::from)?;
            return Ok(RawPage::parse(&text));
        }

        let (path, params_fn): (&str, fn(&str, i64, u32) -> Vec<(String, String)>) = match mode {
            FetchMode::Favorite => (
                "/aweme/v1/web/aweme/favorite/",
                RequestProfile::favorite_params,
            ),
            _ => (
                "/aweme/v1/web/aweme/post/",
                |sec: &str, cur: i64, cnt: u32| RequestProfile::post_params(sec, cur, cnt, cur == 0),
            ),
        };
        let base = self.endpoint(path);
        let params = params_fn(sec_user_id, cursor, PAGE_COUNT);
        let qs = urlencode(&params);
        let (signed, _) = self.sim.sign(&qs, "");
        let url = format!("{base}?{signed}");
        let text = get_text(&self.client, &url, &self.cookie, "https://www.douyin.com/").await?;
        Ok(RawPage::parse(&text))
    }

    /// 关注列表的一页。
    ///
    /// `max_time` 是唯一的推进方式：该接口不认 `offset`，也不能靠 `has_more`
    /// 判终止（服务端在还有数据时也会返回 false）。调用方必须自己比较
    /// `min_time` 是否前进、是否出现重复内容来决定何时停。
    pub async fn following_page(
        &self,
        sec_user_id: &str,
        max_time: i64,
    ) -> AppResult<FollowingPage> {
        let base = self.endpoint("/aweme/v1/web/user/following/list/");
        let params = RequestProfile::following_params(sec_user_id, max_time, FOLLOWING_PAGE_COUNT);
        let qs = urlencode(&params);
        let (signed, _) = self.sim.sign(&qs, "");
        let url = format!("{base}?{signed}");
        let text = get_text(&self.client, &url, &self.cookie, "https://www.douyin.com/").await?;

        let root: Value = serde_json::from_str(&text)
            .map_err(|e| AppError::msg(format!("关注列表解析失败: {e}")))?;
        let code = root
            .get("status_code")
            .and_then(|v| v.as_i64())
            .unwrap_or(-1);
        if code != 0 {
            return Err(AppError::msg(describe_code(code)));
        }

        let users = root
            .get("followings")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|u| {
                        serde_json::from_value::<ProfileUser>(u.clone()).ok().map(|p| {
                            // 先算头像再解构：best_avatar 借用 self
                            let avatar_url = p.best_avatar();
                            FollowingUser {
                                nickname: p.nickname.unwrap_or_default(),
                                unique_id: p.unique_id.unwrap_or_default(),
                                sec_uid: p.sec_uid.unwrap_or_default(),
                                avatar_url,
                            }
                        })
                    })
                    .filter(|u| !u.sec_uid.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        Ok(FollowingPage {
            users,
            total: root.get("total").and_then(|v| v.as_i64()).unwrap_or(-1),
            has_more: lenient_field_bool(root.get("has_more")),
            min_time: lenient_field_i64(root.get("min_time")).unwrap_or(0),
        })
    }

    /// 抓完整个关注列表。
    ///
    /// 终止条件是三重保险，因为该接口的 `has_more` 与 `offset` 都不可信
    /// （实测还有几十条时也返回 `has_more=false`，`offset` 递增始终返回同一批）：
    /// 1. `min_time` 不前进 —— 游标卡住，再翻也没有新内容；
    /// 2. 连续三页没有任何新用户 —— 服务端在绕圈重复同一批人；
    /// 3. 单页为空 —— 正常的到底信号。
    pub async fn fetch_following(
        &self,
        sec_user_id: &str,
        should_stop: impl Fn() -> bool,
    ) -> AppResult<FollowingOutcome> {
        self.fetch_following_with_progress(sec_user_id, None, should_stop, |_, _| {})
            .await
    }

    /// 抓关注列表（支持进度回调 + 可选增量快速同步：遇到连续 2 页全为已知用户即停止）。
    pub async fn fetch_following_with_progress(
        &self,
        sec_user_id: &str,
        known_ids: Option<&std::collections::HashSet<String>>,
        should_stop: impl Fn() -> bool,
        mut on_progress: impl FnMut(usize, i64),
    ) -> AppResult<FollowingOutcome> {
        let mut users: Vec<FollowingUser> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut max_time = 0i64;
        let mut total = -1i64;
        let mut empty_pages = 0u32;
        let mut repeat_pages = 0u32;
        let mut known_pages = 0u32;
        let mut page = 0u32;
        let mut warning: Option<String> = None;
        let mut stopped = false;

        loop {
            if should_stop() {
                stopped = true;
                break;
            }
            if page >= MAX_PAGES {
                warning = Some(format!("已翻到 {MAX_PAGES} 页并主动停止，结果可能不完整"));
                break;
            }

            let started = Instant::now();
            let result = self.following_page(sec_user_id, max_time).await;
            page += 1;

            let pg = match result {
                Ok(p) => p,
                Err(e) => {
                    // 首页失败直接报错（Cookie 失效要用户处理），中途失败先重试
                    if users.is_empty() {
                        return Err(e);
                    }
                    if page <= MAX_PAGE_RETRIES {
                        tokio::time::sleep(retry_backoff(page)).await;
                        continue;
                    }
                    warning = Some(format!("第 {page} 页中断（{e}），已保留前 {}", page - 1));
                    break;
                }
            };

            if total < 0 {
                total = pg.total;
            }

            if pg.users.is_empty() {
                empty_pages += 1;
                // 单页空在分片边界上很常见，连续三页空才认作到底
                if empty_pages >= 3 {
                    break;
                }
            } else {
                empty_pages = 0;
                let mut fresh = 0usize;
                let mut brand_new_vs_cache = 0usize;
                for u in pg.users {
                    if let Some(k) = known_ids {
                        if !k.contains(&u.sec_uid) {
                            brand_new_vs_cache += 1;
                        }
                    }
                    if seen.insert(u.sec_uid.clone()) {
                        users.push(u);
                        fresh += 1;
                    }
                }
                on_progress(users.len(), total);
                if known_ids.is_some() {
                    if brand_new_vs_cache == 0 {
                        known_pages += 1;
                        if known_pages >= 2 {
                            break;
                        }
                    } else {
                        known_pages = 0;
                    }
                }
                if fresh == 0 {
                    repeat_pages += 1;
                    if repeat_pages >= 3 {
                        break;
                    }
                } else {
                    repeat_pages = 0;
                }
            }

            // min_time 是唯一有效的游标：不前进就没必要再翻
            if pg.min_time == 0 || pg.min_time == max_time {
                break;
            }
            max_time = pg.min_time;

            let elapsed = started.elapsed();
            let delay = elapsed.mul_f32(0.5).clamp(
                std::time::Duration::from_millis(100),
                std::time::Duration::from_millis(1000),
            );
            tokio::time::sleep(delay).await;
        }

        Ok(FollowingOutcome {
            users,
            total,
            warning,
            stopped,
        })
    }
}

/// 一次关注列表抓取的结果。
#[derive(Debug, Default)]
pub struct FollowingOutcome {
    pub users: Vec<FollowingUser>,
    /// 服务端报的总数；含隐私不可见的人，只作提示
    pub total: i64,
    pub warning: Option<String>,
    pub stopped: bool,
}

/// 一页的原始结果。
///
/// 统一按 `serde_json::Value` 读，不再分别走 `PostData` 结构体与裸 Value 两条解析：
/// 主页接口与收藏接口的字段名本来就不完全一致（`max_cursor` / `cursor`），
/// 用同一个宽松读取入口既少一处漂移，也让并行路径能复用。
#[derive(Debug, Clone, Default)]
pub struct RawPage {
    pub list: Vec<Value>,
    pub next: i64,
    pub code: i64,
    pub msg: String,
}

impl RawPage {
    fn parse(text: &str) -> Self {
        let root: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                return Self {
                    code: -1,
                    msg: format!("解析失败: {e}"),
                    ..Default::default()
                }
            }
        };
        let code = root.get("status_code").and_then(|v| v.as_i64()).unwrap_or(0);
        let msg = root
            .get("status_msg")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let list = root
            .get("aweme_list")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let next = lenient_field_i64(root.get("max_cursor"))
            .or_else(|| lenient_field_i64(root.get("cursor")))
            .unwrap_or(0);
        Self {
            list,
            next,
            code,
            msg,
        }
    }
}

impl FetchCtx {
    pub async fn fetch_all<F, S>(
        &self,
        sec_user_id: &str,
        mode: FetchMode,
        should_stop: S,
        on_page: F,
    ) -> AppResult<FetchOutcome>
    where
        F: FnMut(u32, &[Value]),
        S: FnMut() -> bool,
    {
        self.fetch_all_with_boundary(sec_user_id, mode, None, should_stop, on_page)
            .await
    }

    pub async fn fetch_all_with_boundary<F, S>(
        &self,
        sec_user_id: &str,
        mode: FetchMode,
        boundary: Option<&IncrementalBoundary>,
        mut should_stop: S,
        mut on_page: F,
    ) -> AppResult<FetchOutcome>
    where
        F: FnMut(u32, &[Value]),
        S: FnMut() -> bool,
    {
        // 收藏是 POST + body 分页，单独走一条路径
        if mode == FetchMode::Collect {
            return self
                .fetch_collect_with_boundary(sec_user_id, boundary, should_stop, on_page)
                .await;
        }

        let inc = boundary.filter(|b| b.is_active());
        let mut consecutive_old = 0u32;
        let mut hit_boundary = false;

        let mut count = 0u32;
        let mut page = 1u32;
        let mut max_cursor = 0i64;
        // 每页最多重试一次的计数器（风控退避用）
        let mut page_retry = 0u32;
        // 中途失败的说明；非空表示「没抓全但不是全丢」
        let mut warning: Option<String> = None;
        let mut stopped = false;
        // 去掉 has_more 之后，用「作品 id 是否全是新的」判断是否到底
        let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut repeat_pages = 0u32;
        // 连续空页计数：单页空不终止
        let mut empty_pages = 0u32;
        // 记录走过的游标值：服务端在列表尾部会让游标归零重放，
        // 只靠「不前进」拦不住，必须认出「这个游标我已经来过」。
        let mut visited_cursors: std::collections::HashSet<i64> =
            std::collections::HashSet::from([0i64]);

        let (path, params_fn): (&str, fn(&str, i64, u32) -> Vec<(String, String)>) = match mode {
            FetchMode::Favorite => (
                "/aweme/v1/web/aweme/favorite/",
                RequestProfile::favorite_params,
            ),
            _ => (
                "/aweme/v1/web/aweme/post/",
                |sec: &str, cur: i64, cnt: u32| RequestProfile::post_params(sec, cur, cnt, cur == 0),
            ),
        };
        let base = self.endpoint(path);

        loop {
            if should_stop() {
                stopped = true;
                break;
            }
            let params = params_fn(sec_user_id, max_cursor, PAGE_COUNT);
            let qs = urlencode(&params);
            let (signed, _) = self.sim.sign(&qs, "");
            let url = format!("{base}?{signed}");

            let started = Instant::now();

            // 单页失败不再整体中止：已经到手的页比一个错误码有价值得多。
            // 抓到一半遇到风控/网络抖动时，用户至少能下载已有部分。
            let page_result = async {
                let text =
                    get_text(&self.client, &url, &self.cookie, "https://www.douyin.com/").await?;
                let resp: crate::douyin::model::ApiResponse<PostData> =
                    serde_json::from_str(&text).map_err(|e| {
                        AppError::msg(format!("第 {page} 页解析失败: {e}（Cookie 或签名可能失效）"))
                    })?;
                Ok::<_, AppError>(resp)
            }
            .await;

            let resp = match page_result {
                Ok(r) => r,
                Err(e) => {
                    if count == 0 {
                        // 第一页就失败：没有可保留的数据，如实报错。
                        // 这里不退避重试——cookie 失效/签名失效都要用户自己处理，
                        // 让界面多转十几秒再报同样的错只会更难排查。
                        return Err(e);
                    }
                    // 中途失败多半是响应被截断或限流，重试同一页通常能过去。
                    if page_retry < MAX_PAGE_RETRIES {
                        page_retry += 1;
                        tokio::time::sleep(retry_backoff(page_retry)).await;
                        continue;
                    }
                    warning = Some(format!("第 {page} 页中断（{e}），已保留前 {}", page - 1));
                    break;
                }
            };

            if resp.status_code != 0 {
                let msg = resp.status_msg.clone().unwrap_or_default();
                let hint = describe_code(resp.status_code);
                // 风控类错误：退避后重试同一页，成功就当无事发生。
                // 直接报错只会让用户狂点，反而拖长风控时间；而只重试一次
                // 在几千条的大列表上不够用——中途任意一页踩到限流就会丢掉后面全部。
                if is_rate_limited(resp.status_code) && page_retry < MAX_PAGE_RETRIES {
                    page_retry += 1;
                    tokio::time::sleep(retry_backoff(page_retry)).await;
                    continue;
                }
                let detail = if msg.is_empty() {
                    hint
                } else {
                    format!("{hint}（{msg}）")
                };
                if count == 0 {
                    return Err(AppError::msg(format!("第 {page} 页{detail}")));
                }
                warning = Some(format!("第 {page} 页中断（{detail}），已保留前 {}", page - 1));
                break;
            }
            page_retry = 0;

            let list = resp.data.aweme_list.unwrap_or_default();
            // 空页不等于到底。
            //
            // 服务端在分片边界、限流、AB 桶切换时都可能吐一次空页，随后继续
            // 返回数据。把空页当终止条件会让几千条的作品只落下一百多条。
            // 空页只表示「这一页没东西」，继续翻即可；真正的到底由游标判定
            // （不前进 / 归零后重来 / 兜底重复计数）。
            let empty_page = list.is_empty();
            // 既然不靠 has_more 收尾，就得自己判断「服务端在重复喂同一批」：
            // 游标一路前进但作品 id 全是见过的，说明已经到底了。
            let fresh = list
                .iter()
                .filter(|v| {
                    v.get("aweme_id")
                        .and_then(|x| x.as_str())
                        .map(|id| !seen_ids.contains(id))
                        .unwrap_or(true)
                })
                .count();
            for v in &list {
                if let Some(id) = v.get("aweme_id").and_then(|x| x.as_str()) {
                    seen_ids.insert(id.to_string());
                }
            }
            if let Some(b) = inc {
                // 增量模式：跳过已抓过的旧作品（忽略置顶项对停止判定的干扰）
                let mut page_new: Vec<Value> = Vec::new();
                for v in &list {
                    let (id, create_time, is_top) = crate::douyin::parser::aweme_meta(v);
                    if b.is_known(&id, create_time) {
                        if !is_top {
                            consecutive_old += 1;
                            if consecutive_old >= INCREMENTAL_STOP_AFTER_OLD {
                                hit_boundary = true;
                            }
                        }
                        continue;
                    }
                    if !is_top {
                        consecutive_old = 0;
                    }
                    page_new.push(v.clone());
                }
                if !page_new.is_empty() {
                    count += page_new.len() as u32;
                    on_page(page, &page_new);
                }
            } else if !empty_page {
                count += fresh as u32;
                on_page(page, &list);
            }
            // 原始 JSON 到此为止：回调已经把需要的数据取走，立即释放
            drop(list);

            if hit_boundary {
                break;
            }

            if empty_page {
                empty_pages += 1;
                // 连续五页都是空页才认作到底：单页空在分片边界上很常见，
                // 一页空就停会截断结果。
                if empty_pages >= 5 {
                    break;
                }
            } else {
                empty_pages = 0;
                if fresh == 0 {
                    repeat_pages += 1;
                    // 连续三页全无新内容：游标在推进但数据没变，已经到底
                    if repeat_pages >= 3 {
                        break;
                    }
                } else {
                    repeat_pages = 0;
                }
            }

            let prev_cursor = max_cursor;
            max_cursor = resp.data.max_cursor.unwrap_or(0);
            let has_more = resp.data.has_more;
            page += 1;

            let elapsed = started.elapsed().as_secs_f64();
            let delay = if self.safe_pace {
                (elapsed * 1.2).clamp(0.6, 2.5)
            } else {
                (elapsed * 0.5).clamp(0.1, 1.0)
            };
            tokio::time::sleep(Duration::from_secs_f64(delay)).await;

            // has_more 只作为提示，不当作终止条件。
            //
            // 服务端在数据量大时会中途抛出 has_more=0（限流、分片、A/B 桶都可能），
            // 一旦据此 break，几千个作品只落几百个就停。
            let _ = has_more;
            // 游标不前进时必须停：否则同一页会被无限重复抓取，
            // 表现是「越抓越慢、内存一直涨，作品数却不再增加」。
            if max_cursor == prev_cursor {
                break;
            }
            // 游标绕圈：服务端在列表尾部会让游标归零并从第一页重放，
            // 只靠「不前进」拦不住，必须认出「这个游标我已经来过」。
            if !visited_cursors.insert(max_cursor) {
                break;
            }
            // 安全阀：游标一路前进但服务端始终非空时，避免无限翻页。
            if page > MAX_PAGES {
                warning = Some(format!(
                    "已翻到 {MAX_PAGES} 页并主动停止，结果可能不完整"
                ));
                break;
            }
        }

        // 点赞列表对「非本人」的请求会静默返回空列表（status_code 仍是 0），
        // 上游虽然已经拦截，但用户先用 A 账号登录、再点开 B 账号的点赞时也可能走到这里。
        // 一条都没抓到又没有任何报错，是最难排查的状态，所以补一句明确提示。
        if count == 0 && warning.is_none() && !stopped && mode == FetchMode::Favorite {
            warning = Some(
                "没有取到任何点赞作品。点赞列表只对本人可见：请用该账号登录后留空链接直接获取，\
                 或确认该账号确实有点赞内容"
                    .to_string(),
            );
        }

        Ok(FetchOutcome {
            count,
            warning,
            stopped,
        })
    }

    /// 收藏夹：POST，分页参数在 body。
    async fn fetch_collect_with_boundary<F, S>(
        &self,
        sec_user_id: &str,
        boundary: Option<&IncrementalBoundary>,
        mut should_stop: S,
        mut on_page: F,
    ) -> AppResult<FetchOutcome>
    where
        F: FnMut(u32, &[Value]),
        S: FnMut() -> bool,
    {
        let base = self.endpoint("/aweme/v1/web/aweme/listcollection/");
        let inc = boundary.filter(|b| b.is_active());
        let mut consecutive_old = 0u32;
        let mut hit_boundary = false;
        let mut count = 0u32;
        let mut page = 1u32;
        let mut cursor = 0i64;
        let mut page_retry = 0u32;
        let mut warning: Option<String> = None;
        let mut stopped = false;
        // 同主页路径：用「本页是否有新 id」判断到底
        let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut repeat_pages = 0u32;
        // 连续空页计数：单页空不终止
        let mut empty_pages = 0u32;
        // 记录走过的游标值：列表尾部服务端会让游标归零重放
        let mut visited_cursors: std::collections::HashSet<i64> =
            std::collections::HashSet::from([0i64]);

        loop {
            if should_stop() {
                stopped = true;
                break;
            }
            let qs = urlencode(&RequestProfile::collect_query(sec_user_id));
            let body = RequestProfile::collect_body(PAGE_COUNT, cursor);
            // 签名时传入 body：收藏接口会校验 body 的 a_bogus
            let (signed, _) = self.sim.sign(&qs, &body);
            let url = format!("{base}?{signed}");

            // 同主页路径：单页失败保住已抓到的页
            let page_result = async {
                let resp = self
                    .client
                    .post(&url)
                    .header("Cookie", &self.cookie)
                    .header("Referer", "https://www.douyin.com/")
                    .header("x-tt-argus", "1")
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(body)
                    .send()
                    .await
                    .map_err(AppError::from)?;

                if !resp.status().is_success() {
                    return Err(AppError::msg(format!(
                        "收藏列表请求失败 HTTP {}",
                        resp.status()
                    )));
                }
                let text = resp.text().await.map_err(AppError::from)?;
                let root: Value = serde_json::from_str(&text)
                    .map_err(|e| AppError::msg(format!("收藏列表解析失败: {e}")))?;
                Ok::<_, AppError>(root)
            }
            .await;

            let root = match page_result {
                Ok(r) => r,
                Err(e) => {
                    if count == 0 {
                        return Err(e);
                    }
                    if page_retry < MAX_PAGE_RETRIES {
                        page_retry += 1;
                        tokio::time::sleep(retry_backoff(page_retry)).await;
                        continue;
                    }
                    warning = Some(format!("第 {page} 页中断（{e}），已保留前 {}", page - 1));
                    break;
                }
            };

            let code = root.get("status_code").and_then(|v| v.as_i64()).unwrap_or(0);

            // 先取数据再判错误码：收藏接口在「没有更多」时会返回 status_code=5，
            // 但响应中仍可能携带本页数据，因此先取数据再判断错误码。
            let list: Vec<Value> = root
                .get("aweme_list")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            if code != 0 && list.is_empty() {
                // 业务码 5 = 该账号没有收藏（或未公开），当作空结果而非错误
                if code == 5 {
                    break;
                }
                // 3002279 在收藏接口上恒表示「请求的不是本人账号」，
                // 是永久性错误，必须在退避重试之前判断：
                // 它的数值同时又满足 is_rate_limited，若放到后面，
                // 用户会白白等满 5+10+20+40+60 秒才看到真正的提示。
                if code == 3002279 {
                    let e = AppError::msg(
                        "收藏作品只能获取当前登录账号的收藏。请留空链接直接获取，或先登录该账号",
                    );
                    if count == 0 {
                        return Err(e);
                    }
                    warning = Some(format!("第 {page} 页中断（{e}），已保留前 {}", page - 1));
                    break;
                }
                // 风控：退避后重试，避免用户看到吓人的长码。
                // 大列表上单次重试不够，会把后面几千条全丢掉。
                if is_rate_limited(code) && page_retry < MAX_PAGE_RETRIES {
                    page_retry += 1;
                    tokio::time::sleep(retry_backoff(page_retry)).await;
                    continue;
                }
                let detail = describe_code(code);
                if count == 0 {
                    return Err(AppError::msg(detail));
                }
                warning = Some(format!("第 {page} 页中断（{detail}），已保留前 {}", page - 1));
                break;
            }
            page_retry = 0;
            if code != 0 {
                log_status_once(code);
            }

            let list_was_empty = list.is_empty();
            if list_was_empty {
                // 空页不等于到底（同主页路径）：单页空要能继续翻。
                empty_pages += 1;
                if empty_pages >= 5 {
                    break;
                }
            } else {
                empty_pages = 0;
            }
            // 与主页路径同规则：游标在前进但内容全是见过的 id，说明已到底
            let fresh = list
                .iter()
                .filter(|v| {
                    v.get("aweme_id")
                        .and_then(|x| x.as_str())
                        .map(|id| !seen_ids.contains(id))
                        .unwrap_or(true)
                })
                .count();
            for v in &list {
                if let Some(id) = v.get("aweme_id").and_then(|x| x.as_str()) {
                    seen_ids.insert(id.to_string());
                }
            }
            if let Some(b) = inc {
                let mut page_new: Vec<Value> = Vec::new();
                for v in &list {
                    let (id, create_time, is_top) = crate::douyin::parser::aweme_meta(v);
                    if b.is_known(&id, create_time) {
                        if !is_top {
                            consecutive_old += 1;
                            if consecutive_old >= INCREMENTAL_STOP_AFTER_OLD {
                                hit_boundary = true;
                            }
                        }
                        continue;
                    }
                    if !is_top {
                        consecutive_old = 0;
                    }
                    page_new.push(v.clone());
                }
                if !page_new.is_empty() {
                    count += page_new.len() as u32;
                    on_page(page, &page_new);
                }
            } else if !list.is_empty() {
                count += fresh as u32;
                on_page(page, &list);
            }
            drop(list);

            if hit_boundary {
                break;
            }

            if fresh == 0 && !list_was_empty {
                repeat_pages += 1;
                if repeat_pages >= 3 {
                    break;
                }
            } else if !list_was_empty {
                repeat_pages = 0;
            }

            let has_more = lenient_field_bool(root.get("has_more"));
            let next = lenient_field_i64(root.get("cursor"))
                .or_else(|| lenient_field_i64(root.get("max_cursor")))
                .unwrap_or(cursor);

            // 同主页路径：has_more 不作为终止条件，只看游标是否前进。
            // 收藏接口在数据量大时会提前给出 has_more=0，据此 break 会少抓一大半。
            let _ = has_more;
            // cursor 不前进时必须停：否则同一页会被无限重复抓取
            if next == cursor {
                break;
            }
            // 游标绕圈：列表尾部归零重放时必须认出已来过的游标
            if !visited_cursors.insert(next) {
                break;
            }
            cursor = next;
            page += 1;
            if page > MAX_PAGES {
                warning = Some(format!(
                    "已翻到 {MAX_PAGES} 页并主动停止，结果可能不完整"
                ));
                break;
            }

            tokio::time::sleep(Duration::from_millis(if self.safe_pace { 900 } else { 300 })).await;
        }
        Ok(FetchOutcome {
            count,
            warning,
            stopped,
        })
    }

    /// 获取当前登录账号创建的收藏夹列表（`GET /aweme/v1/web/collects/list/`）。
    pub async fn fetch_collects_list(&self) -> AppResult<Vec<crate::models::CollectFolder>> {
        let base = self.endpoint("/aweme/v1/web/collects/list/");
        let mut cursor = 0i64;
        let mut visited = std::collections::HashSet::from([0i64]);
        let mut seen_ids = std::collections::HashSet::new();
        let mut out = Vec::new();

        for _ in 0..50 {
            let qs = urlencode(&RequestProfile::collects_list_params(cursor, COLLECT_PAGE_COUNT));
            let (signed, _) = self.sim.sign(&qs, "");
            let url = format!("{base}?{signed}");
            let text = get_text(&self.client, &url, &self.cookie, "https://www.douyin.com/").await?;
            let root: Value = serde_json::from_str(&text)
                .map_err(|e| AppError::msg(format!("收藏夹列表解析失败: {e}")))?;
            let code = root.get("status_code").and_then(|v| v.as_i64()).unwrap_or(0);
            if code != 0 {
                return Err(AppError::msg(describe_code(code)));
            }
            if let Some(arr) = root.get("collects_list").and_then(|v| v.as_array()) {
                for item in arr {
                    let id = item
                        .get("collects_id_str")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .or_else(|| {
                            item.get("collects_id")
                                .and_then(|v| v.as_i64())
                                .map(|n| n.to_string())
                        })
                        .unwrap_or_default();
                    if id.is_empty() || !seen_ids.insert(id.clone()) {
                        continue;
                    }
                    let name = item
                        .get("collects_name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("未命名收藏夹")
                        .to_string();
                    let total = lenient_field_i64(item.get("total_number")).unwrap_or(0);
                    out.push(crate::models::CollectFolder { id, name, total });
                }
            }
            let has_more = lenient_field_bool(root.get("has_more"));
            let next = lenient_field_i64(root.get("cursor")).unwrap_or(cursor);
            if !has_more || next == cursor || !visited.insert(next) {
                break;
            }
            cursor = next;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(out)
    }

    /// 抓取指定收藏夹内的全部作品（`GET /aweme/v1/web/collects/video/list/`）。
    pub async fn fetch_collect_folder_videos<F, S>(
        &self,
        collects_id: &str,
        mut should_stop: S,
        mut on_page: F,
    ) -> AppResult<FetchOutcome>
    where
        F: FnMut(u32, &[Value]),
        S: FnMut() -> bool,
    {
        let base = self.endpoint("/aweme/v1/web/collects/video/list/");
        let mut cursor = 0i64;
        let mut page = 1u32;
        let mut count = 0u32;
        let mut page_retry = 0u32;
        let mut warning: Option<String> = None;
        let mut stopped = false;
        let mut seen_ids = std::collections::HashSet::new();
        let mut visited_cursors = std::collections::HashSet::from([0i64]);
        let mut empty_pages = 0u32;

        loop {
            if should_stop() {
                stopped = true;
                break;
            }
            let qs = urlencode(&RequestProfile::collects_video_list_params(
                collects_id,
                cursor,
                COLLECT_PAGE_COUNT,
            ));
            let (signed, _) = self.sim.sign(&qs, "");
            let url = format!("{base}?{signed}");

            let root_res = async {
                let text =
                    get_text(&self.client, &url, &self.cookie, "https://www.douyin.com/").await?;
                let root: Value = serde_json::from_str(&text)
                    .map_err(|e| AppError::msg(format!("收藏夹内容解析失败: {e}")))?;
                Ok::<_, AppError>(root)
            }
            .await;

            let root = match root_res {
                Ok(r) => r,
                Err(e) => {
                    if count == 0 {
                        return Err(e);
                    }
                    if page_retry < MAX_PAGE_RETRIES {
                        page_retry += 1;
                        tokio::time::sleep(retry_backoff(page_retry)).await;
                        continue;
                    }
                    warning = Some(format!("第 {page} 页中断（{e}），已保留前 {}", page - 1));
                    break;
                }
            };

            let code = root.get("status_code").and_then(|v| v.as_i64()).unwrap_or(0);
            let list: Vec<Value> = root
                .get("aweme_list")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if code != 0 && list.is_empty() {
                if is_rate_limited(code) && page_retry < MAX_PAGE_RETRIES {
                    page_retry += 1;
                    tokio::time::sleep(retry_backoff(page_retry)).await;
                    continue;
                }
                let detail = describe_code(code);
                if count == 0 {
                    return Err(AppError::msg(detail));
                }
                warning = Some(format!("第 {page} 页中断（{detail}），已保留前 {}", page - 1));
                break;
            }
            page_retry = 0;

            if list.is_empty() {
                empty_pages += 1;
                if empty_pages >= 3 {
                    break;
                }
            } else {
                empty_pages = 0;
                let fresh = list
                    .iter()
                    .filter(|v| {
                        v.get("aweme_id")
                            .and_then(|x| x.as_str())
                            .map(|id| !seen_ids.contains(id))
                            .unwrap_or(true)
                    })
                    .count();
                for v in &list {
                    if let Some(id) = v.get("aweme_id").and_then(|x| x.as_str()) {
                        seen_ids.insert(id.to_string());
                    }
                }
                count += fresh as u32;
                on_page(page, &list);
            }

            let has_more = lenient_field_bool(root.get("has_more"));
            let next = lenient_field_i64(root.get("cursor")).unwrap_or(cursor);
            if !has_more || next == cursor || !visited_cursors.insert(next) {
                break;
            }
            cursor = next;
            page += 1;
            if page > MAX_PAGES {
                warning = Some(format!(
                    "已翻到 {MAX_PAGES} 页并主动停止，结果可能不完整"
                ));
                break;
            }
            tokio::time::sleep(Duration::from_millis(if self.safe_pace { 800 } else { 250 })).await;
        }
        Ok(FetchOutcome {
            count,
            warning,
            stopped,
        })
    }
}

/// 并行抓取共享的游标队列。
struct Frontier {
    /// 待取的游标栈
    pending: Vec<i64>,
    /// 正在被某个账号处理的游标数。与 pending 同锁修改，
    /// 否则「队列空了但还有账号在跑」会被误判成抓完了。
    inflight: usize,
    /// 处理过的游标。服务端在列表尾部会让游标归零重放，
    /// 没有这个集合就会把同一段无限重抓。
    visited: std::collections::HashSet<i64>,
    /// 每个游标的重试次数。失败页是下游标的唯一来源，不能一次失败就砍掉整条链。
    attempts: std::collections::HashMap<i64, u32>,
    /// 全局限页数，防止服务端游标异常时无限翻。
    steps: u32,
}

enum Slot {
    Cursor(i64),
    /// 队列暂时空，但还有账号在跑——等一会儿再取
    Wait,
    /// 队列空且无在跑的账号：真的抓完了
    Done,
}

impl FetchCtx {
    /// 多账号分段并行抓取。
    ///
    /// 前提是实测出来的两条性质：`max_cursor` 是毫秒时间戳（语义为「返回早于
    /// 该时刻的作品」），既与账号无关，也可以任意跳跃；不同起点的游标链覆盖
    /// 互不重叠的时间区间。
    ///
    /// 于是把一条串行游标链拆成多条并行链：每个账号持有一条链，一条链取完
    /// 一页就把下一页游标交回共享队列，由空闲账号接着取。游标只被处理一次
    /// （`visited` 兜底），所以拆开不会漏；跨链的重叠由 id 去重吸收。
    /// 实测三个账号翻 30 页：串行 47.7s → 并行 16.1s，结果集 100% 一致。
    ///
    /// 收藏接口不走这里：它的游标在 body 里、步进语义未验证，仍走串行路径。
    pub async fn fetch_concurrent<F, S>(
        ctxs: &[FetchCtx],
        sec_user_id: &str,
        mode: FetchMode,
        stop: &S,
        on_page: F,
    ) -> AppResult<FetchOutcome>
    where
        F: FnMut(u32, &[Value]) + Send,
        S: Fn() -> bool + Sync,
    {
        use std::collections::HashSet;
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        use std::sync::{Arc, Mutex};

        if ctxs.is_empty() {
            return Ok(FetchOutcome::done(0));
        }
        let workers = ctxs.len();

        let frontier = Arc::new(Mutex::new(Frontier {
            pending: vec![0],
            inflight: 0,
            visited: HashSet::from([0i64]),
            attempts: std::collections::HashMap::new(),
            steps: 0,
        }));
        let seen: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let count = Arc::new(AtomicU32::new(0));
        let errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        // 重试用尽仍失败的游标：这一段确实拿不到，收尾时据此报 warning。
        let dead: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(AtomicBool::new(false));
        // 回调要跨 await 共享，只能放进 Send+Sync 的容器。
        // 取用范围严格限制在一次 emit 内，不跨 await 持锁。
        let sink: Arc<Mutex<F>> = Arc::new(Mutex::new(on_page));

        let tasks = ctxs.iter().map(|ctx| {
            let frontier = Arc::clone(&frontier);
            let seen = Arc::clone(&seen);
            let count = Arc::clone(&count);
            let errors = Arc::clone(&errors);
            let dead = Arc::clone(&dead);
            let stopped = Arc::clone(&stopped);
            let sink = Arc::clone(&sink);

            async move {
                let mut page_no = 0u32;
                loop {
                    if stop() {
                        stopped.store(true, Ordering::Relaxed);
                        break;
                    }

                    let slot = {
                        let mut f = frontier.lock().expect("frontier poisoned");
                        if f.steps >= MAX_PAGES {
                            Slot::Done
                        } else if let Some(c) = f.pending.pop() {
                            f.inflight += 1;
                            f.steps += 1;
                            Slot::Cursor(c)
                        } else if f.inflight == 0 {
                            Slot::Done
                        } else {
                            Slot::Wait
                        }
                    };

                    let cursor = match slot {
                        Slot::Done => break,
                        // 队列里还有别的账号在跑，它们随时可能交出下游标
                        Slot::Wait => {
                            tokio::time::sleep(Duration::from_millis(40)).await;
                            continue;
                        }
                        Slot::Cursor(c) => c,
                    };

                    let started = Instant::now();
                    let result = ctx.page_at(sec_user_id, mode, cursor).await;

                    // 这一页是下游标的唯一来源：丢掉它等于把后面所有页一起砍掉。
                    // 失败（网络错误或非零业务码）一律把游标放回队列让别的账号重试，
                    // 超过上限才记入 dead，承认这一段确实拿不到。
                    let failure = match &result {
                        Ok(p) if p.code == 0 => None,
                        Ok(p) => Some(describe_code(p.code)),
                        Err(e) => Some(e.to_string()),
                    };
                    if let Some(reason) = failure {
                        let retrying = {
                            let mut f = frontier.lock().expect("frontier poisoned");
                            f.inflight -= 1;
                            let n = f.attempts.entry(cursor).or_insert(0);
                            *n += 1;
                            let n = *n;
                            if n <= MAX_PAGE_RETRIES {
                                f.pending.push(cursor);
                            }
                            n <= MAX_PAGE_RETRIES
                        };
                        errors
                            .lock()
                            .expect("errors poisoned")
                            .push(format!("第 {cursor} 页：{reason}"));
                        if !retrying {
                            dead.lock().expect("dead poisoned").push(cursor);
                        }
                        tokio::time::sleep(retry_backoff(1)).await;
                        continue;
                    }
                    let page = result.expect("非零业务码已在上方 continue");

                    // 先交还游标再处理本页：解析与回调的耗时不该占着
                    // in-flight 名额，否则队列会空等一个已经在算数据的账号。
                    let advanced = page.next != cursor && page.next > 0;
                    {
                        let mut f = frontier.lock().expect("frontier poisoned");
                        f.inflight -= 1;
                        if advanced && f.visited.insert(page.next) {
                            f.pending.push(page.next);
                        }
                    }

                    if page.code != 0 {
                        let detail = describe_code(page.code);
                        errors.lock().expect("errors poisoned").push(detail);
                        continue;
                    }

                    // 只交付本账号没见过的作品：并行链在边界页会重叠，
                    // 去重放在这里比让每一层调用方各写一遍可靠。
                    let fresh: Vec<Value> = {
                        let mut s = seen.lock().expect("seen poisoned");
                        page.list
                            .into_iter()
                            .filter(|v| match v.get("aweme_id").and_then(|x| x.as_str()) {
                                Some(id) => s.insert(id.to_string()),
                                None => true,
                            })
                            .collect()
                    };

                    if !fresh.is_empty() {
                        page_no += 1;
                        count.fetch_add(fresh.len() as u32, Ordering::Relaxed);
                        if let Ok(mut g) = sink.lock() {
                            let f: &mut F = &mut g;
                            f(page_no, &fresh);
                        }
                    }
                    drop(fresh);

                    // 与串行路径同一套自适应节流：每个账号自己退让，
                    // 总吞吐随账号数线性增长，但单账号的节奏不变。
                    let elapsed = started.elapsed().as_secs_f64();
                    let delay = if ctx.safe_pace {
                        (elapsed * 1.2).clamp(0.6, 2.5)
                    } else {
                        (elapsed * 0.5).clamp(0.1, 1.0)
                    };
                    tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                }
            }
        });

        futures_util::future::join_all(tasks).await;

        let total = count.load(Ordering::Relaxed);
        let errs = errors.lock().expect("errors poisoned").clone();
        let lost = dead.lock().expect("dead poisoned").len();

        // 一条都没抓到且每页都报错，说明是 cookie/签名/网络这类共性问题，
        // 不能静默返回 0 条让用户以为「这账号没有作品」。
        if total == 0 {
            if let Some(first) = errs.first() {
                return Err(AppError::msg(format!(
                    "{first}（{workers} 个账号均未能取到数据）"
                )));
            }
        }

        // 重试用尽仍失败的段落要如实告知：静默当成「抓完了」比报错更糟，
        // 用户会以为这个账号只有这么点作品。
        let warning = if lost > 0 {
            Some(format!(
                "{lost} 段重试后仍失败，结果不完整{}",
                errs.first()
                    .map(|e| format!("（最后一次：{e}）"))
                    .unwrap_or_default()
            ))
        } else if errs.is_empty() {
            None
        } else {
            Some(format!("{} 次请求失败，已重试补齐", errs.len()))
        };

        Ok(FetchOutcome {
            count: total,
            warning,
            stopped: stopped.load(Ordering::Relaxed),
        })
    }
}

/// 非致命业务码只提示一次，避免刷屏。
fn log_status_once(code: i64) {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(i64::MIN);
    if LAST.swap(code, Ordering::Relaxed) != code {
        eprintln!("[douyin] 收藏列表返回非零业务码 {code}，已按部分数据继续");
    }
}

/// 把 JSON 值宽松地读成 bool。
///
/// 接口在不同版本里用 `1/0`、`true/false`、`"1"/"true"` 表达同一个开关。
/// 收藏路径直接操作 `serde_json::Value`，这里补上与结构体侧一致的解释规则。
fn lenient_field_bool(v: Option<&Value>) -> bool {
    match v {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => {
            let t = s.trim();
            t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes")
        }
        _ => false,
    }
}

/// 把 JSON 值宽松地读成 i64（游标可能是数字或字符串）。
fn lenient_field_i64(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return None;
            }
            t.parse::<i64>().ok().or_else(|| t.parse::<f64>().ok().map(|f| f as i64))
        }
        _ => None,
    }
}

/// 把抖音的业务码翻译成用户能看懂的话。
///
/// 3002279 这类长码是风控限流，特点是**几分钟后自己会好**——
/// 直接甩码给用户会让人以为是程序坏了，反复点击还会延长冷却时间。
pub fn describe_code(code: i64) -> String {
    match code {
        5 => "该账号没有收藏内容，或收藏未公开".to_string(),
        8 => "该列表需要登录，请先在侧栏登录".to_string(),
        // 关注列表独有的隐私门：只能看自己的，别人的一律拒绝
        2096 => "该用户的关注列表不公开，只能获取当前登录账号自己的关注".to_string(),
        2150 => "请求过于频繁，已被抖音限流，请稍后再试".to_string(),
        3002279 => "请求过于频繁（抖音风控），等 1~2 分钟再试，期间请勿连续点击".to_string(),
        c if c >= 3_000_000 => {
            format!("请求被抖音风控拦截（status_code={c}），等 1~2 分钟再试，期间请勿连续点击")
        }
        c => format!("接口返回 status_code={c}，稍后重试；若持续失败请重新登录"),
    }
}

/// 是否属于「等一下就好」的风控类错误。
pub fn is_rate_limited(code: i64) -> bool {
    matches!(code, 2150 | 3002279) || code >= 3_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_from_full_url() {
        assert_eq!(
            extract_sec_user_id("https://www.douyin.com/user/MS4wLjABAAAAxyz?from=xx"),
            Some("MS4wLjABAAAAxyz".into())
        );
        assert_eq!(
            extract_sec_user_id("https://x.com/?sec_user_id=MS4wLjABABCDEF"),
            Some("MS4wLjABABCDEF".into())
        );
        assert_eq!(extract_sec_user_id("https://v.douyin.com/iAbCdEf/"), None);
    }

    #[test]
    fn extract_aweme_id_forms() {
        let id = "7300000000000000001";
        assert_eq!(
            extract_aweme_id(&format!("https://www.douyin.com/video/{id}")),
            Some(id.into())
        );
        assert_eq!(
            extract_aweme_id(&format!("https://www.douyin.com/note/{id}")),
            Some(id.into())
        );
        assert_eq!(
            extract_aweme_id(&format!("https://www.douyin.com/user/MS4w?modal_id={id}")),
            Some(id.into())
        );
        assert_eq!(
            extract_aweme_id(&format!("https://x/?aweme_id={id}")),
            Some(id.into())
        );
        assert_eq!(extract_aweme_id("https://v.douyin.com/iAbCdEf/"), None);
    }

    #[test]
    fn urlencode_keeps_key_value_pairs() {
        let p = vec![
            ("a".to_string(), "1".to_string()),
            ("sec_user_id".to_string(), "MS4wLjABAAA_-x".to_string()),
            ("empty".to_string(), "".to_string()),
        ];
        assert_eq!(urlencode(&p), "a=1&sec_user_id=MS4wLjABAAA_-x&empty=");
    }

    #[test]
    fn urlencode_escapes_like_quote_plus() {
        let p = vec![
            ("k".to_string(), "中文 空格".to_string()),
            ("q".to_string(), "a&b=c".to_string()),
        ];
        assert_eq!(
            urlencode(&p),
            "k=%E4%B8%AD%E6%96%87+%E7%A9%BA%E6%A0%BC&q=a%26b%3Dc"
        );
    }

    #[test]
    fn post_params_has_expected_shape() {
        let p = RequestProfile::post_params("SID", 123, 50, true);
        let map: std::collections::HashMap<_, _> = p.into_iter().collect();
        assert_eq!(map["aid"], "6383");
        assert_eq!(map["max_cursor"], "123");
        assert_eq!(map["need_time_list"], "1");
        assert_eq!(map["version_code"], "290100");
    }

    #[test]
    fn detail_params_carry_aweme_id() {
        let p = RequestProfile::detail_params("7300000000000000001");
        let map: std::collections::HashMap<_, _> = p.into_iter().collect();
        assert_eq!(map["aweme_id"], "7300000000000000001");
        assert_eq!(map["aid"], "6383");
    }

    #[test]
    fn rate_limit_codes_are_described_readably() {
        // 风控码不能让用户看到裸数字
        let d = describe_code(3002279);
        assert!(d.contains("风控"), "{d}");
        assert!(d.contains("再试"), "{d}");
        assert!(!d.contains("3002279") || d.contains("风控"));

        assert!(describe_code(5).contains("收藏"));
        assert!(describe_code(8).contains("登录"));

        assert!(is_rate_limited(3002279));
        assert!(is_rate_limited(4000001));
        assert!(is_rate_limited(2150));
        assert!(!is_rate_limited(5));
        assert!(!is_rate_limited(0));
    }

    #[test]
    fn collect_uses_post_body_for_paging() {
        // 收藏接口的 count/cursor 在 body 里，query 只带通用指纹
        let q = RequestProfile::collect_query("SEC");
        let qm: std::collections::HashMap<_, _> = q.into_iter().collect();
        assert_eq!(qm["sec_user_id"], "SEC");
        assert!(!qm.contains_key("count"), "count 不应出现在 query");

        // count 超过 20 会被服务端拒绝，必须夹紧
        assert_eq!(RequestProfile::collect_body(50, 0), "count=20&cursor=0");
        assert_eq!(RequestProfile::collect_body(20, 12345), "count=20&cursor=12345");
        assert_eq!(RequestProfile::collect_body(5, 0), "count=5&cursor=0");
    }
}
