//! 抖音相关逻辑的唯一入口（高风险隔离区）。
//!
//! 命令层只允许调用这里暴露的少数函数，不得出现任何 URL、字段名或签名调用
//! —— 这样抖音改版时改动面锁定在本目录。

pub mod api;
pub mod model;
pub mod parser;
pub mod sign;

use std::sync::Arc;

use serde_json::Value;

use crate::douyin::sign::{AbogusProvider, SignatureProvider};
use crate::error::{AppError, AppResult};
use crate::models::{CookieStatus, FetchMode, ProfileInfo};

#[derive(Clone)]
pub struct DouyinClient {
    pub client: reqwest::Client,
    pub sim: Arc<dyn SignatureProvider>,
    safe_pace: Arc<std::sync::atomic::AtomicBool>,
}

impl DouyinClient {
    pub fn new() -> AppResult<Self> {
        Ok(Self {
            client: api::client()?,
            sim: Arc::new(AbogusProvider::new(Some(api::UA.to_string()))),
            safe_pace: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    pub fn set_safe_pace(&self, on: bool) {
        self.safe_pace.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    fn new_ctx(&self, cookie: String) -> api::FetchCtx {
        let mut ctx = api::FetchCtx::new(self.client.clone(), self.sim.clone(), cookie);
        ctx.safe_pace = self.safe_pace.load(std::sync::atomic::Ordering::Relaxed);
        ctx
    }

    pub async fn check_cookie(&self, cookie: &str) -> CookieStatus {
        self.check_cookie_profile(cookie).await.0
    }

    /// 校验 Cookie 并同时返回最新用户资料（零额外网络请求，用于顺手刷新过期头像）。
    pub async fn check_cookie_profile(&self, cookie: &str) -> (CookieStatus, Option<ProfileInfo>) {
        if cookie.len() < 50 || !cookie.contains("sessionid") {
            return (CookieStatus::Empty, None);
        }
        match api::fetch_self_profile(&self.client, cookie).await {
            Ok(p) => (CookieStatus::Ok, Some(p)),
            Err(_) => (CookieStatus::Expired, None),
        }
    }

    /// 按 sec_uid 查任意账号的资料。
    /// 用户列表添加链接时用它拿到最新昵称，免得用户手填一个过期的名字。
    pub async fn profile_by_sec_uid(&self, sec_uid: &str, cookie: &str) -> AppResult<ProfileInfo> {
        api::fetch_profile_info(&self.client, sec_uid, cookie).await
    }

    /// 取当前登录账号信息（昵称 / unique_id / 头像 / sec_uid）。
    pub async fn self_profile(&self, cookie: &str) -> AppResult<ProfileInfo> {
        api::fetch_self_profile(&self.client, cookie).await
    }

    /// 抓当前登录账号自己的关注列表。
    ///
    /// 只能是自己：别人的关注列表接口恒返回隐私错误码 2096。
    pub async fn fetch_following<S>(
        &self,
        sec_user_id: &str,
        cookie: &str,
        should_stop: S,
    ) -> AppResult<api::FollowingOutcome>
    where
        S: Fn() -> bool,
    {
        let ctx = self.new_ctx(cookie.to_string());
        ctx.fetch_following(sec_user_id, should_stop).await
    }

    /// 抓关注列表（支持进度回调 + 可选增量快速同步）。
    pub async fn fetch_following_with_progress<S, P>(
        &self,
        sec_user_id: &str,
        cookie: &str,
        known_ids: Option<&std::collections::HashSet<String>>,
        should_stop: S,
        on_progress: P,
    ) -> AppResult<api::FollowingOutcome>
    where
        S: Fn() -> bool,
        P: FnMut(usize, i64),
    {
        let ctx = self.new_ctx(cookie.to_string());
        ctx.fetch_following_with_progress(sec_user_id, known_ids, should_stop, on_progress)
            .await
    }

    /// 抓取作品。`on_page` 每页回调一次，携带该页原始 aweme，调用方应当
    /// **在回调里就地解析**并把需要的字段留下来——原始 JSON 用完即弃，
    /// 否则几千条作品会把内存顶到几百 MB。
    ///
    /// `url` 为空时抓取**自己账号**——主页/点赞/收藏三种模式都支持，
    /// 因为「没填链接」的自然语义就是「看我的」。单作品模式必须给链接，
    /// 没有「自己的某个作品」这种默认。
    pub async fn fetch_all<F, S, P>(
        &self,
        url: &str,
        cookie: &str,
        mode: FetchMode,
        should_stop: S,
        on_profile: P,
        mut on_page: F,
    ) -> AppResult<(ProfileInfo, api::FetchOutcome)>
    where
        F: FnMut(u32, &[Value]),
        S: Fn() -> bool,
        P: FnOnce(&ProfileInfo),
    {
        let url = url.trim();

        // 单作品模式：直接按 aweme_id 取详情，不需要 sec_user_id
        if mode == FetchMode::Single {
            // 短链不含 aweme_id，需先跟随跳转再解析。
            let aweme_id = match api::extract_aweme_id(url) {
                Some(id) => id,
                None => api::resolve_aweme_id(&self.client, url, cookie)
                    .await
                    .ok_or_else(|| {
                        AppError::msg(
                            "没能从链接里识别出作品 ID。请粘贴作品页地址（/video/ 或 /note/），或抖音分享的短链",
                        )
                    })?,
            };
            let detail = api::fetch_aweme_detail(&self.client, &self.sim, &aweme_id, cookie).await?;
            let profile = api::profile_from_aweme(&detail);
            on_profile(&profile);
            on_page(1, std::slice::from_ref(&detail));
            return Ok((profile, api::FetchOutcome::done(1)));
        }

        // 收藏 / 点赞两个列表接口都只对「本人 cookie + 本人 sec_user_id」返回数据：
        //
        // - 收藏：他人 sec_uid 一律返回 3002279，与风控无关（同账号主页作品可正常抓到，
        //   冷却后重试结果不变）。
        // - 点赞：他人 sec_uid 返回 `aweme_list: []`，连 `max_cursor` 都不给，
        //   而 `status_code` 仍是 0 —— 不报错、不提示，静默给一个空列表。
        //
        // 后者最坑：用户点了「获取」，转一圈回来 0 个文件，日志里也没有任何线索。
        // 与其让人对着空结果发呆，不如在发请求前就把限制说清楚。
        let (sec, self_profile) = if url.is_empty() {
            let p = api::fetch_self_profile(&self.client, cookie).await?;
            if p.sec_uid.is_empty() {
                return Err(AppError::msg("无法获取本人账号标识，请重新登录后再试"));
            }
            (p.sec_uid.clone(), Some(p))
        } else {
            let sec = api::resolve_sec_user_id(&self.client, url, cookie)
                .await
                .ok_or_else(|| AppError::msg("无法从链接解析 sec_user_id"))?;

            if mode == FetchMode::Collect {
                // 只在这一模式下硬校验，避免多打一次 profile 请求
                let me = api::fetch_self_profile(&self.client, cookie).await?;
                if !me.sec_uid.is_empty() && me.sec_uid != sec {
                    return Err(AppError::msg(
                        "收藏作品只能获取当前登录账号的收藏。请留空链接直接获取，或先登录该账号",
                    ));
                }
            } else if mode == FetchMode::Favorite {
                // 点赞同理，但这里取身份失败不拦：批量抓取时每个链接都要多打一次
                // profile，把网络抖动变成硬失败得不偿失。取到了才发现不是本人，
                // 那必须说清楚——否则用户只会看到「0 个文件」。
                if let Ok(me) = api::fetch_self_profile(&self.client, cookie).await {
                    if !me.sec_uid.is_empty() && me.sec_uid != sec {
                        return Err(AppError::msg(
                            "点赞作品只有本人可见，换成别人的链接一律拿不到数据。请留空链接直接获取，或先登录该账号",
                        ));
                    }
                }
            }
            (sec, None)
        };

        let profile = match self_profile {
            Some(p) => p,
            None => api::fetch_profile_info(&self.client, &sec, cookie).await?,
        };
        // 网络开始分页之前就知道昵称了：立刻推给前端，
        // 这样抓取过程中底部状态栏就能显示「正在获取 某某 的作品」
        on_profile(&profile);

        let ctx = self.new_ctx(cookie.to_string());
        let outcome = ctx.fetch_all(&sec, mode, should_stop, on_page).await?;
        Ok((profile, outcome))
    }

    /// 获取当前登录账号创建的收藏夹列表。
    pub async fn list_collect_folders(
        &self,
        cookie: &str,
    ) -> AppResult<Vec<crate::models::CollectFolder>> {
        let ctx = self.new_ctx(cookie.to_string());
        ctx.fetch_collects_list().await
    }

    /// 抓取当前登录账号某个指定收藏夹内的全部作品。
    pub async fn fetch_collect_folder<F, S, P>(
        &self,
        collects_id: &str,
        cookie: &str,
        should_stop: S,
        on_profile: P,
        on_page: F,
    ) -> AppResult<(ProfileInfo, api::FetchOutcome)>
    where
        F: FnMut(u32, &[Value]),
        S: FnMut() -> bool,
        P: FnOnce(&ProfileInfo),
    {
        let profile = api::fetch_self_profile(&self.client, cookie).await?;
        on_profile(&profile);
        let ctx = self.new_ctx(cookie.to_string());
        let outcome = ctx
            .fetch_collect_folder_videos(collects_id, should_stop, on_page)
            .await?;
        Ok((profile, outcome))
    }

    /// 串行抓取（支持可选的增量抓取边界）。
    pub async fn fetch_all_with_boundary<F, S, P>(
        &self,
        url: &str,
        cookie: &str,
        mode: FetchMode,
        boundary: Option<&api::IncrementalBoundary>,
        should_stop: S,
        on_profile: P,
        on_page: F,
    ) -> AppResult<(ProfileInfo, api::FetchOutcome)>
    where
        F: FnMut(u32, &[Value]),
        S: FnMut() -> bool,
        P: FnOnce(&ProfileInfo),
    {
        let (profile, sec) = self.resolve_target(url, cookie, mode, on_profile).await?;
        let ctx = self.new_ctx(cookie.to_string());
        let outcome = ctx
            .fetch_all_with_boundary(&sec, mode, boundary, should_stop, on_page)
            .await?;
        Ok((profile, outcome))
    }

    /// 一次性拿全部作品（不含增量回调）。
    pub async fn fetch_plain(
        &self,
        url: &str,
        cookie: &str,
        mode: FetchMode,
    ) -> AppResult<(ProfileInfo, api::FetchOutcome)> {
        self.fetch_all(url, cookie, mode, || false, |_| {}, |_, _| {}).await
    }

    /// 多账号分段并行抓取。
    ///
    /// 只有「主页作品 / 点赞作品」两种模式走并行：它们的 `max_cursor` 是毫秒
    /// 时间戳，实测与账号无关、可任意跳跃，多条游标链覆盖的区间互不重叠。
    /// 收藏接口的游标在 body 里、步进语义未验证，仍走单账号串行；
    /// 单作品只要一次请求，并行没有意义。
    ///
    /// `cookies` 只有第一份会被用来查资料和解析链接，其余仅参与翻页——
    /// 目标作品的归属与「用谁的 cookie 查」无关，用第一份是为了行为可预期。
    pub async fn fetch_all_multi<F, S, P>(
        &self,
        url: &str,
        cookies: &[String],
        mode: FetchMode,
        should_stop: S,
        on_profile: P,
        on_page: F,
    ) -> AppResult<(ProfileInfo, api::FetchOutcome)>
    where
        F: FnMut(u32, &[Value]) + Send,
        S: Fn() -> bool + Sync,
        P: FnOnce(&ProfileInfo),
    {
        let primary = cookies.first().map(|s| s.as_str()).unwrap_or_default();
        if cookies.len() < 2 || !matches!(mode, FetchMode::Post | FetchMode::Favorite) {
            // 单账号或不可并行的模式：原样退回串行路径
            return self
                .fetch_all(url, primary, mode, should_stop, on_profile, on_page)
                .await;
        }

        // 解析目标与拿资料用第一份 cookie，再按份数造出各自的请求上下文
        let (profile, sec) = self
            .resolve_target(url, primary, mode, on_profile)
            .await?;

        // 点赞列表只对「本人 cookie + 本人 sec_user_id」返回数据。
        //
        // 实测（三个账号两两交叉请求）：用非本人账号的 cookie 请求同一份点赞列表，
        // 服务端返回 `aweme_list: []`，顶层连 `max_cursor` / `has_more` 都不给，
        // 而 `status_code` 仍是 0——不报错、不提示，就是空。
        //
        // 于是并行翻页必然出事：`Frontier` 的游标由所有账号竞争领取，任意一个非本人
        // 账号抢到游标都会拿到空页，`next` 退化成 0 而不再推进，这条游标链当场断掉，
        // 剩下的账号也只会重复同样的空页。最终结果就是「只有第一页那几十条」。
        //
        // 所以点赞模式先把 cookies 收敛到目标账号本人那一份；收敛后不足两份就回串行，
        // 那正是唯一被验证能翻完全程的路径。
        let cookies: Vec<String> = if mode == FetchMode::Favorite {
            let mut mine = Vec::new();
            let mut probed = 0usize;
            for c in cookies {
                if let Ok(p) = api::fetch_self_profile(&self.client, c).await {
                    probed += 1;
                    if p.sec_uid == sec {
                        mine.push(c.clone());
                    }
                }
            }
            if mine.is_empty() {
                // 目标不是任何已登录账号本人：接口对这种请求只会回空列表，
                // 与其让用户看着「0 个文件」发懵，不如直接把原因说清。
                return Err(AppError::msg(if probed == 0 {
                    "无法确认当前登录账号身份，请检查网络后重试"
                } else {
                    "点赞作品只有本人可见：请用该账号登录后留空链接直接获取，或换用本人主页链接"
                }));
            }
            mine
        } else {
            cookies.to_vec()
        };

        if cookies.len() < 2 {
            // 收敛后只剩一份（点赞模式的常态）：并行已无意义，直接串行。
            // 不能再走 fetch_all —— 它会把 on_profile 再调一次，而这里已经消费掉了。
            let ctx = self.new_ctx(cookies[0].clone());
            let outcome = ctx.fetch_all(&sec, mode, should_stop, on_page).await?;
            return Ok((profile, outcome));
        }

        let ctxs: Vec<api::FetchCtx> = cookies
            .iter()
            .map(|c| self.new_ctx(c.clone()))
            .collect();
        let outcome =
            api::FetchCtx::fetch_concurrent(&ctxs, &sec, mode, &should_stop, on_page).await?;
        Ok((profile, outcome))
    }

    /// 解析抓取目标：返回 (目标作者资料, sec_uid)。单作品模式不适用。
    async fn resolve_target<P>(
        &self,
        url: &str,
        cookie: &str,
        mode: FetchMode,
        on_profile: P,
    ) -> AppResult<(ProfileInfo, String)>
    where
        P: FnOnce(&ProfileInfo),
    {
        let url = url.trim();
        let (sec, self_profile) = if url.is_empty() {
            let p = api::fetch_self_profile(&self.client, cookie).await?;
            if p.sec_uid.is_empty() {
                return Err(AppError::msg("无法获取本人账号标识，请重新登录后再试"));
            }
            (p.sec_uid.clone(), Some(p))
        } else {
            let sec = api::resolve_sec_user_id(&self.client, url, cookie)
                .await
                .ok_or_else(|| AppError::msg("无法从链接解析 sec_user_id"))?;
            if mode == FetchMode::Collect {
                let me = api::fetch_self_profile(&self.client, cookie).await?;
                if !me.sec_uid.is_empty() && me.sec_uid != sec {
                    return Err(AppError::msg(
                        "收藏作品只能获取当前登录账号的收藏。请留空链接直接获取，或先登录该账号",
                    ));
                }
            }
            (sec, None)
        };

        let profile = match self_profile {
            Some(p) => p,
            None => api::fetch_profile_info(&self.client, &sec, cookie).await?,
        };
        on_profile(&profile);
        Ok((profile, sec))
    }

    /// 本人主页链接（设置页展示 / 调试用）。
    pub async fn self_home_url(&self, cookie: &str) -> AppResult<String> {
        let p = api::fetch_self_profile(&self.client, cookie).await?;
        if p.sec_uid.is_empty() {
            return Err(AppError::msg("无法获取本人账号标识"));
        }
        Ok(format!("https://www.douyin.com/user/{}", p.sec_uid))
    }
}

impl Default for DouyinClient {
    fn default() -> Self {
        Self::new().expect("failed to build douyin client")
    }
}
