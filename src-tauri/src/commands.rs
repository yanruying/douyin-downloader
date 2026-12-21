//! 所有 `#[tauri::command]`。纯薄壳：参数转换 → 调业务模块 → 返回/emit。
//!
//! 设计要点：
//! - 长任务（fetch / download）在 `spawn` 里跑，命令立即返回 → 切页不影响任务。
//! - 每个模式（single/post/favorite/collect）有独立状态与独立停止标志。
//! - 事件都带 `mode` 字段，前端据此把增量投递到对应页面。

use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::download::DownloadCtx;
use crate::error::{AppError, AppResult};
use crate::models::*;
use crate::state::AppState;

// ---------- 事件名（前端 events.ts 必须与此一致） ----------
pub const EV_PROGRESS: &str = "progress:update";
pub const EV_SPEED: &str = "speed:update";
pub const EV_FETCH_PAGE: &str = "fetch:page";
pub const EV_LOG: &str = "fetch:log";
pub const EV_FETCH_DONE: &str = "fetch:done";
/// 抓取开始后、分页之前就推送用户名：状态栏需要它
pub const EV_PROFILE_FETCHING: &str = "fetch:profile";
pub const EV_DOWNLOAD_DONE: &str = "download:done";
pub const EV_DOWNLOAD_ITEMS: &str = "download:items";
pub const EV_COOKIE: &str = "cookie:status";
pub const EV_PROFILE: &str = "auth:profile";
/// 账号列表变化（登录/切换/删除/状态复查后推送整份列表）
pub const EV_ACCOUNTS: &str = "auth:accounts";
/// 关注列表更新完成
pub const EV_FOLLOWING: &str = "following:update";
/// 关注列表更新实时进度
pub const EV_FOLLOWING_PROGRESS: &str = "following:progress";
/// 全部收藏夹成员映射完成（用于在「全部收藏」视图下按收藏夹本地筛选）
pub const EV_COLLECT_FOLDERS: &str = "collect:folders";

fn log(app: &AppHandle, level: &str, text: impl Into<String>) {
    let _ = app.emit(
        EV_LOG,
        LogEvent {
            level: level.into(),
            text: text.into(),
        },
    );
}

fn parse_mode(slug: &str) -> AppResult<FetchMode> {
    FetchMode::from_slug(slug).ok_or_else(|| AppError::msg(format!("未知模式: {slug}")))
}

/// 按唯一 `aweme_id` 计算真实作品数（图集多张图片只算 1 个作品）。
fn count_unique_works(rows: &[TaskRow]) -> usize {
    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    for r in rows {
        let key = if r.aweme_id.is_empty() {
            r.id.as_str()
        } else {
            r.aweme_id.as_str()
        };
        seen.insert(key);
    }
    seen.len()
}

// ---------------- 启动 / 设置 ----------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitPayload {
    pub settings: Settings,
    pub app_dir: String,
    pub download_base: String,
    pub legacy_imported: bool,
    pub cookie_status: CookieStatus,
    pub profile: ProfileInfo,
    /// 已登录账号列表（不含 cookie）
    pub accounts: Vec<AccountView>,
    /// 四个模式各自的状态（各自独立的列表与进度）
    pub modes: Vec<ModeState>,
}

#[tauri::command]
pub async fn init_app(app: AppHandle, state: State<'_, AppState>) -> AppResult<InitPayload> {
    let imported = crate::config::import_legacy(&state.app_dir, None);
    let mut legacy_imported = false;
    if let Some(legacy) = imported {
        let current = state.settings_snapshot();
        if current.cookie.is_empty() && current.path.is_empty() {
            let mut merged = legacy;
            merged.nickname = current.nickname;
            merged.unique_id = current.unique_id;
            merged.avatar_url = current.avatar_url;
            merged.sec_uid = current.sec_uid;
            merged.close_to_tray = current.close_to_tray;
            // 旧配置导入后同样要补出账号条目
            if merged.accounts.is_empty() && !merged.cookie.is_empty() {
                let p = ProfileInfo {
                    nickname: merged.nickname.clone(),
                    unique_id: merged.unique_id.clone(),
                    avatar_url: merged.avatar_url.clone(),
                    sec_uid: merged.sec_uid.clone(),
                };
                let a = Account::from_profile(&p, merged.cookie.clone(), CookieStatus::Ok);
                merged.active_account = a.id.clone();
                merged.accounts.push(a);
            }
            crate::config::save(&state.app_dir, &merged)?;
            *state.settings.write().unwrap() = merged;
            legacy_imported = true;
        }
    }

    // 启动仅返回纯本地数据（settings.json + SQLite data.db + 已保存账号快照），
    // 不在此处联网校验 Cookie：避免开 VPN 或网络卡顿时阻塞前端加载本地历史记录与关闭事件。
    // 前端拿到本地快照后再在后台异步调用 `check_cookie` 校验并刷新过期头像。
    let cookie_status = state
        .active_account()
        .map(|a| a.status)
        .unwrap_or(CookieStatus::Empty);

    let _ = app.emit(EV_COOKIE, cookie_status);
    let profile = state.profile_snapshot();
    let _ = app.emit(EV_PROFILE, profile.clone());
    let accounts = account_views(&state);
    let _ = app.emit(EV_ACCOUNTS, accounts.clone());

    Ok(InitPayload {
        settings: state.settings_snapshot(),
        app_dir: state.app_dir.to_string_lossy().to_string(),
        download_base: crate::config::default_download_base()
            .to_string_lossy()
            .to_string(),
        legacy_imported,
        cookie_status,
        profile,
        accounts,
        modes: state.all_modes(),
    })
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    state.settings_snapshot()
}

#[tauri::command]
pub fn save_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: Settings,
) -> AppResult<()> {
    let mut s = settings;
    // 历史用户列表写入 SQLite（不限条数），不再胀大 settings.json
    state.replace_history_users(&s.users)?;
    // 账号列表与当前账号只由账号命令维护。前端拿到的账号视图里没有 cookie，
    // 回传的 Settings 也就不含 accounts 字段——直接落盘会把所有账号清空。
    let cur = state.raw_settings_snapshot();
    s.accounts = cur.accounts;
    s.active_account = cur.active_account;
    s.cookie = cur.cookie;
    s.nickname = cur.nickname;
    s.unique_id = cur.unique_id;
    s.avatar_url = cur.avatar_url;
    s.sec_uid = cur.sec_uid;
    // 保留旧 settings.json 的 users/following 原快照，回退旧版 exe 也不报错
    s.users = cur.users;
    s.following = cur.following;
    s.threads = s.threads.clamp(1, 8);
    let want_tray = s.close_to_tray;
    state.save_settings(s)?;

    // 托盘随设置增删：勾选才出现，取消勾选就移除
    if want_tray {
        if let Err(e) = crate::tray::ensure_tray(&app) {
            log(&app, "warn", format!("创建托盘失败: {e}"));
        }
    } else {
        crate::tray::remove_tray(&app);
    }
    Ok(())
}

// ---------------- 账号 / 登录 ----------------

/// 给前端的账号视图：**不带 cookie**。
/// cookie 只在 Rust 进程内流转，前端没有任何理由拿到它。
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub id: String,
    pub nickname: String,
    pub unique_id: String,
    pub avatar_url: String,
    pub sec_uid: String,
    pub status: CookieStatus,
    pub active: bool,
}

impl AccountView {
    fn of(a: &Account, active_id: &str) -> Self {
        Self {
            id: a.id.clone(),
            nickname: a.nickname.clone(),
            unique_id: a.unique_id.clone(),
            avatar_url: a.avatar_url.clone(),
            sec_uid: a.sec_uid.clone(),
            status: a.status,
            active: a.id == active_id,
        }
    }
}

fn account_views(state: &AppState) -> Vec<AccountView> {
    let active = state.active_account_id();
    state
        .accounts()
        .iter()
        .map(|a| AccountView::of(a, &active))
        .collect()
}

#[tauri::command]
pub fn list_accounts(state: State<'_, AppState>) -> Vec<AccountView> {
    account_views(&state)
}

#[tauri::command]
pub async fn open_login(app: AppHandle, state: State<'_, AppState>) -> AppResult<()> {
    if state.account_login_busy.load(Ordering::Relaxed) {
        return Err(AppError::msg("已有账号正在登录，请先完成或取消"));
    }
    // 先把可能还在跑的上一次轮询停掉。开窗时会关掉旧窗口、复用同一个 label，
    // 旧轮询会把新窗口当自己的目标，抢先把还没扫码的会话写进设置。
    state.login_stop.store(true, Ordering::Relaxed);

    // 打开登录窗之前先清掉抖音域下的 cookie：
    // 要加的是另一个账号，窗口里残留的 sessionid 会让它一加载 douyin.com
    // 就回到已经登录过的那个账号，扫码流程根本走不到。
    // 已登录账号的 cookie 存在 settings 里，清 WebView 不影响它们。
    let removed = crate::auth::clear_douyin_cookies(&app).await.unwrap_or(0);
    if removed > 0 {
        log(&app, "info", format!("登录前清除 {removed} 条残留抖音 Cookie"));
    }
    crate::auth::open_login_window(&app)?;
    state.login_stop.store(false, Ordering::Relaxed);
    state.account_login_busy.store(true, Ordering::Relaxed);
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResult {
    pub cookie: String,
    pub status: CookieStatus,
    pub profile: ProfileInfo,
}

#[tauri::command]
pub async fn wait_login(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<Option<LoginResult>> {
    let stop = state.login_stop.clone();
    let cookie = crate::auth::wait_for_login(
        app.clone(),
        std::time::Duration::from_secs(300),
        move || stop.load(Ordering::Relaxed),
    )
    .await;
    state.account_login_busy.store(false, Ordering::Relaxed);
    let cookie = cookie?;
    let Some(c) = cookie else { return Ok(None) };

    let status = state.douyin.check_cookie(&c).await;
    let profile = if status == CookieStatus::Ok {
        state.douyin.self_profile(&c).await.unwrap_or_default()
    } else {
        ProfileInfo::default()
    };

    if status == CookieStatus::Ok {
        // 同一个账号重复登录时按 id 覆盖旧条目，不会堆出一串同名账号
        let account = Account::from_profile(&profile, c.clone(), status);
        let who = account.display();
        state.upsert_account(account)?;
        log(&app, "info", format!("已登录账号：{who}"));
    } else {
        log(&app, "warn", "登录未完成：Cookie 里没有有效的 sessionid");
    }

    let _ = app.emit(EV_COOKIE, status);
    let _ = app.emit(EV_PROFILE, profile.clone());
    let _ = app.emit(EV_ACCOUNTS, account_views(&state));
    crate::auth::focus_main(&app);
    Ok(Some(LoginResult {
        cookie: c,
        status,
        profile,
    }))
}

#[tauri::command]
pub fn cancel_login(app: AppHandle, state: State<'_, AppState>) {
    state.login_stop.store(true, Ordering::Relaxed);
    state.account_login_busy.store(false, Ordering::Relaxed);
    crate::auth::close_login_window(&app);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieState {
    pub status: CookieStatus,
    pub profile: ProfileInfo,
    pub accounts: Vec<AccountView>,
}

/// 逐个账号复查 cookie 是否还有效，返回全部账号的最新状态。
#[tauri::command]
pub async fn check_cookie(app: AppHandle, state: State<'_, AppState>) -> AppResult<CookieState> {
    let all = state.accounts();
    if all.is_empty() {
        let _ = app.emit(EV_COOKIE, CookieStatus::Empty);
        return Ok(CookieState {
            status: CookieStatus::Empty,
            profile: state.profile_snapshot(),
            accounts: Vec::new(),
        });
    }

    for a in &all {
        let (status, fresh_profile) = if a.cookie.is_empty() {
            (CookieStatus::Empty, None)
        } else {
            state.douyin.check_cookie_profile(&a.cookie).await
        };
        state.set_account_status(&a.id, status);
        // 复用 check_cookie_profile 的最新资料刷新头像/昵称（解决签名过期破图）
        if status == CookieStatus::Ok {
            if let Some(p) = fresh_profile {
                let changed = (!p.avatar_url.is_empty() && p.avatar_url != a.avatar_url)
                    || (!p.nickname.is_empty() && p.nickname != a.nickname)
                    || (!p.unique_id.is_empty() && p.unique_id != a.unique_id)
                    || (!p.sec_uid.is_empty() && p.sec_uid != a.sec_uid);
                if changed {
                    let mut updated = a.clone();
                    if !p.nickname.is_empty() {
                        updated.nickname = p.nickname;
                    }
                    if !p.unique_id.is_empty() {
                        updated.unique_id = p.unique_id;
                    }
                    if !p.avatar_url.is_empty() {
                        updated.avatar_url = p.avatar_url;
                    }
                    if !p.sec_uid.is_empty() {
                        updated.sec_uid = p.sec_uid;
                    }
                    updated.status = status;
                    let _ = state.upsert_existing_account(updated);
                }
            }
        }
    }

    let active = state.active_account();
    let status = active.as_ref().map(|a| a.status).unwrap_or(CookieStatus::Empty);
    // 当前账号失效时不清列表，只把侧栏头像退回登录按钮；账号条目仍在，
    // 用户可以点开换成别的账号，或重新登录同一个账号。
    let profile = state.profile_snapshot();

    let _ = app.emit(EV_COOKIE, status);
    let _ = app.emit(EV_PROFILE, profile.clone());
    let views = account_views(&state);
    let _ = app.emit(EV_ACCOUNTS, views.clone());
    Ok(CookieState {
        status,
        profile,
        accounts: views,
    })
}

/// 切换当前账号。
#[tauri::command]
pub fn switch_account(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> AppResult<Vec<AccountView>> {
    if state.any_fetching() || state.downloading_count() > 0 {
        return Err(AppError::msg("任务进行中，请先停止后再切换账号"));
    }
    state.set_active_account(&id)?;
    let active = state.active_account();
    let status = active.as_ref().map(|a| a.status).unwrap_or(CookieStatus::Empty);
    let profile = state.profile_snapshot();
    let _ = app.emit(EV_COOKIE, status);
    let _ = app.emit(EV_PROFILE, profile);
    let views = account_views(&state);
    let _ = app.emit(EV_ACCOUNTS, views.clone());
    Ok(views)
}

/// 删除一个账号。删的是当前账号时自动切到剩下的第一个。
#[tauri::command]
pub fn remove_account(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> AppResult<Vec<AccountView>> {
    if state.any_fetching() || state.downloading_count() > 0 {
        return Err(AppError::msg("任务进行中，请先停止后再删除账号"));
    }
    state.remove_account(&id)?;
    let status = state
        .active_account()
        .map(|a| a.status)
        .unwrap_or(CookieStatus::Empty);
    let profile = state.profile_snapshot();
    let _ = app.emit(EV_COOKIE, status);
    let _ = app.emit(EV_PROFILE, profile);
    let views = account_views(&state);
    let _ = app.emit(EV_ACCOUNTS, views.clone());
    Ok(views)
}

#[tauri::command]
pub async fn set_cookie(
    app: AppHandle,
    state: State<'_, AppState>,
    cookie: String,
) -> AppResult<CookieState> {
    let c = cookie.trim().to_string();
    if c.is_empty() {
        return Err(AppError::msg("Cookie 为空"));
    }
    let status = state.douyin.check_cookie(&c).await;
    if status == CookieStatus::Ok {
        let p = state.douyin.self_profile(&c).await.unwrap_or_default();
        let account = Account::from_profile(&p, c, status);
        let who = account.display();
        state.upsert_account(account)?;
        log(&app, "info", format!("已添加账号：{who}"));
    } else {
        // 无效 cookie 不建账号，避免列表里堆一堆不能用的条目
        log(&app, "warn", "Cookie 无效，未添加账号");
    }
    let profile = state.profile_snapshot();
    let _ = app.emit(EV_COOKIE, status);
    let _ = app.emit(EV_PROFILE, profile.clone());
    let views = account_views(&state);
    let _ = app.emit(EV_ACCOUNTS, views.clone());
    Ok(CookieState {
        status,
        profile,
        accounts: views,
    })
}

/// 按 sec_uid 查账号资料（用户列表添加链接时自动填最新用户名）。
#[tauri::command]
pub async fn lookup_profile(
    state: State<'_, AppState>,
    sec_uid: String,
) -> AppResult<ProfileInfo> {
    let Some(cookie) = state.active_cookie() else {
        return Err(AppError::msg("请先登录，查询用户信息需要 Cookie"));
    };
    let id = sec_uid.trim();
    if id.is_empty() {
        return Err(AppError::msg("sec_user_id 为空"));
    }
    let p = state.douyin.profile_by_sec_uid(id, &cookie).await?;
    state.cache_user_profile(&p.sec_uid, &p.nickname, &p.avatar_url);
    Ok(p)
}

// ---------------- 关注列表 ----------------

/// 读当前账号缓存的关注列表。
#[tauri::command]
pub fn get_following(state: State<'_, AppState>) -> crate::models::FollowingGroup {
    let account_id = state.active_account_id();
    state.following_of(&account_id)
}

/// 停止正在进行的关注列表更新。
#[tauri::command]
pub fn stop_following(state: State<'_, AppState>) {
    state.following_stop.store(true, Ordering::Relaxed);
}

/// 读取 SQLite 存储统计（供设置页「路径与数据」卡片展示）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStats {
    pub db_path: String,
    pub db_bytes: u64,
    pub history_count: usize,
    pub checkpoint_count: usize,
}

#[tauri::command]
pub fn get_storage_stats(state: State<'_, AppState>) -> StorageStats {
    let (db_path, db_bytes, history_count, checkpoint_count) = state.storage_stats();
    StorageStats {
        db_path,
        db_bytes,
        history_count,
        checkpoint_count,
    }
}

/// 清理全部增量抓取断点（下次抓取将重新从头开始并重建断点）。
#[tauri::command]
pub fn clear_checkpoints(state: State<'_, AppState>) -> AppResult<usize> {
    state.clear_checkpoints()
}

/// 抓取当前账号的关注列表并更新本地缓存。
///
/// - `incremental = true`（快速同步）：从第 1 页往后翻，遇到连续 2 页全为已知用户即停止，
///   把新关注的人合并到列表顶部（新增几人约 1 秒完成）。
/// - `incremental = false`（完整刷新）：全量重抓并覆盖本地缓存（会剔除已取关的人）。
#[tauri::command]
pub async fn refresh_following(
    app: AppHandle,
    state: State<'_, AppState>,
    incremental: Option<bool>,
) -> AppResult<crate::models::FollowingGroup> {
    let Some(account) = state.active_account() else {
        return Err(AppError::msg("请先登录获取 Cookie"));
    };
    if !account.usable() {
        return Err(AppError::msg("当前账号的 Cookie 已失效，请重新登录"));
    }

    let douyin = state.douyin.clone();
    let sec = account.sec_uid.clone();
    let cookie = account.cookie.clone();
    let prev_group = state.following_of(&account.id);
    let fast_mode = incremental.unwrap_or(false) && !prev_group.users.is_empty();
    let known_ids: Option<std::collections::HashSet<String>> = if fast_mode {
        Some(prev_group.users.iter().map(|u| u.sec_uid.clone()).collect())
    } else {
        None
    };

    let stop = state.following_stop.clone();
    stop.store(false, Ordering::Relaxed);
    let stop_cb = stop.clone();
    let app_prog = app.clone();

    log(
        &app,
        "info",
        format!(
            "开始{}关注列表：{}",
            if fast_mode { "快速同步" } else { "完整刷新" },
            account.display()
        ),
    );
    let outcome = douyin
        .fetch_following_with_progress(
            &sec,
            &cookie,
            known_ids.as_ref(),
            move || stop_cb.load(Ordering::Relaxed),
            move |loaded, total| {
                let _ = app_prog.emit(
                    EV_FOLLOWING_PROGRESS,
                    serde_json::json!({ "loaded": loaded, "total": total }),
                );
            },
        )
        .await?;

    if outcome.stopped {
        log(&app, "info", "已停止更新关注列表");
        return Ok(prev_group);
    }

    if let Some(w) = &outcome.warning {
        log(&app, "warn", format!("关注列表未抓全：{w}"));
    }

    // 顺手批量缓存关注用户头像，供「已下载 → 用户列表」直接显示头像
    let avatar_batch: Vec<(String, String, String)> = outcome
        .users
        .iter()
        .filter(|u| !u.sec_uid.is_empty() && !u.avatar_url.is_empty())
        .map(|u| (u.sec_uid.clone(), u.nickname.clone(), u.avatar_url.clone()))
        .collect();
    state.cache_user_profiles_batch(&avatar_batch);

    let fetched_users: Vec<UserEntry> = outcome
        .users
        .into_iter()
        .map(|u| UserEntry {
            username: u.nickname,
            sec_uid: u.sec_uid,
        })
        .collect();

    let users: Vec<UserEntry> = if fast_mode {
        // 增量合并：新抓取的排最前并更新昵称，保留未扫到的旧缓存
        let mut seen = std::collections::HashSet::new();
        let mut merged = Vec::with_capacity(fetched_users.len() + prev_group.users.len());
        for u in fetched_users {
            if seen.insert(u.sec_uid.clone()) {
                merged.push(u);
            }
        }
        for u in prev_group.users {
            if seen.insert(u.sec_uid.clone()) {
                merged.push(u);
            }
        }
        merged
    } else {
        fetched_users
    };

    let group = crate::models::FollowingGroup {
        account_id: account.id.clone(),
        account_nickname: account.display(),
        updated_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        total: outcome.total,
        users,
    };
    state.set_following(group.clone())?;

    // 服务端报的总数可能包含隐私账号，实际取到的通常更少，这里把差异说清楚
    let shown = group.users.len();
    let msg = if fast_mode {
        format!("关注列表快速同步完成：当前共 {shown} 个")
    } else if outcome.total > 0 && (outcome.total as usize) > shown {
        format!(
            "关注列表已更新：{shown} 个（服务端报 {total} 个，差额多为不可见账号）",
            total = outcome.total
        )
    } else {
        format!("关注列表已更新：{shown} 个")
    };
    log(&app, "info", msg);
    let _ = app.emit(EV_FOLLOWING, group.clone());
    Ok(group)
}

/// 读取当前登录账号创建的收藏夹列表（如「111」「222」）。
#[tauri::command]
pub async fn list_collect_folders(state: State<'_, AppState>) -> AppResult<Vec<CollectFolder>> {
    let Some(account) = state.active_account() else {
        return Err(AppError::msg("请先登录获取 Cookie"));
    };
    if !account.usable() {
        return Err(AppError::msg("当前账号的 Cookie 已失效，请重新登录"));
    }
    state.douyin.list_collect_folders(&account.cookie).await
}

/// 退出当前账号（从账号列表里删掉它）。
#[tauri::command]
pub async fn logout(app: AppHandle, state: State<'_, AppState>) -> AppResult<()> {
    if state.any_fetching() || state.downloading_count() > 0 {
        return Err(AppError::msg("任务进行中，请先停止后再退出登录"));
    }
    let active = state.active_account_id();
    if !active.is_empty() {
        state.remove_account(&active)?;
    } else {
        let mut s = state.settings_snapshot();
        s.cookie.clear();
        state.save_settings(s)?;
        state.clear_profile();
    }

    // 先掐掉可能还在跑的登录轮询，再关掉登录窗：否则那个窗口里的页面
    // 会在下一次轮询时把旧 sessionid 又读回来，覆盖掉刚清空的设置。
    state.login_stop.store(true, Ordering::Relaxed);
    state.account_login_busy.store(false, Ordering::Relaxed);
    crate::auth::close_login_window(&app);

    // 只清 settings.json 不够：登录窗口和主窗口共用同一份 WebView2 user data，
    // sessionid 落在磁盘 cookie 库里，下次打开登录窗一加载 douyin.com 就被读出来，
    // 表现为「刚退出登录、再点登录又直接进回原账号」。这里把抖音域下的 cookie 一并删掉。
    let removed = crate::auth::clear_douyin_cookies(&app).await.unwrap_or(0);
    log(&app, "info", format!("已退出登录，清除 {removed} 条抖音 Cookie"));

    let status = state
        .active_account()
        .map(|a| a.status)
        .unwrap_or(CookieStatus::Empty);
    let _ = app.emit(EV_COOKIE, status);
    let _ = app.emit(EV_PROFILE, state.profile_snapshot());
    let _ = app.emit(EV_ACCOUNTS, account_views(&state));
    Ok(())
}

// ---------------- 抓取 ----------------

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchReq {
    pub url: String,
    pub mode: FetchMode,
    /// 仅获取更新（增量追新，单账号串行；忽略置顶作品）
    #[serde(default)]
    pub only_updates: bool,
    /// 收藏模式：指定收藏夹 ID（留空则抓取「全部收藏」）
    #[serde(default)]
    pub collects_id: String,
    /// 收藏模式：指定收藏夹名称（用于给作品行打上所属收藏夹标签）
    #[serde(default)]
    pub collects_name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartAck {
    pub started: bool,
}

/// 启动抓取后立即返回，进度通过事件推送。`mode` 决定写到哪一页。
///
/// 抓取范围始终由「链接 + 当前账号」决定，不受登录了几个账号影响：
/// 留空抓的是当前账号的「我的」数据，填了链接就抓链接指向的那个人。
/// 但**翻页**可以借用其它账号：主页作品与点赞作品的 `max_cursor` 是毫秒
/// 时间戳，实测与账号无关、可任意跳跃，多个账号各领一段互不重叠的区间
/// 并行翻，再按 aweme_id 去重合并，结果与单账号串行完全一致。
#[tauri::command]
pub async fn start_fetch(
    app: AppHandle,
    state: State<'_, AppState>,
    req: FetchReq,
) -> AppResult<StartAck> {
    let usable = state.usable_accounts();
    if usable.is_empty() {
        if state.accounts().is_empty() {
            return Err(AppError::msg("请先登录获取 Cookie"));
        }
        return Err(AppError::msg("所有账号 Cookie 都已失效，请重新登录"));
    }
    // 当前账号排在最前：解析链接、查作者资料都用它，行为才可预期。
    let active_id = state.active_account_id();
    let mut cookies: Vec<String> = Vec::with_capacity(usable.len());
    if let Some(a) = usable.iter().find(|a| a.id == active_id) {
        cookies.push(a.cookie.clone());
    }
    for a in &usable {
        if a.id != active_id {
            cookies.push(a.cookie.clone());
        }
    }
    let parallel = cookies.len();
    if req.url.trim().is_empty() && req.mode == FetchMode::Single {
        return Err(AppError::msg("请粘贴作品链接"));
    }
    if state.downloading_count() > 0 {
        return Err(AppError::msg("正在下载作品，请等待完成或先停止下载"));
    }
    if state.read_mode(req.mode, |st| st.fetching).unwrap_or(false) {
        return Err(AppError::msg("该页面已在获取中，请先停止"));
    }
    // 同一时刻只允许一个页面在抓取：并发请求不同接口更容易触发风控
    if state.any_fetching() {
        return Err(AppError::msg("已有一个页面正在获取，请等待完成或先停止"));
    }

    let url = req.url.trim().to_string();
    let only_updates = req.only_updates && req.mode != FetchMode::Single;
    let collects_id = if req.mode == FetchMode::Collect {
        req.collects_id.trim().to_string()
    } else {
        String::new()
    };
    let collects_name = if req.mode == FetchMode::Collect {
        req.collects_name.trim().to_string()
    } else {
        String::new()
    };
    state.reset_mode(req.mode);
    let mode = req.mode;
    let slug = mode.slug().to_string();
    state.with_mode(mode, |st| {
        st.fetching = true;
        st.url = url.clone();
    });
    state.fetch_flag(mode).store(false, Ordering::Relaxed);

    let douyin = state.douyin.clone();
    let stop = state.fetch_flag(mode);
    let app2 = app.clone();
    let slug_job = slug.clone();

    if !collects_id.is_empty() {
        log(
            &app2,
            "info",
            format!("收藏夹抓取：{}", if collects_name.is_empty() { &collects_id } else { &collects_name }),
        );
    } else if only_updates {
        log(&app2, "info", format!("{}：开启仅获取更新（单账号串行）", mode.label()));
    } else if parallel > 1 && mode == FetchMode::Post {
        log(
            &app2,
            "info",
            format!("{}：{} 个账号并行翻页", mode.label(), parallel),
        );
    }

    tauri::async_runtime::spawn(async move {
        let owner_slot: Arc<std::sync::Mutex<crate::douyin::parser::Owner>> =
            Arc::new(std::sync::Mutex::new(crate::douyin::parser::Owner::default()));
        // 记录本次抓取见到的最新非置顶发布时间与近期 aweme_id，用于更新 SQLite 断点
        let cp_slot: Arc<std::sync::Mutex<(i64, Vec<String>)>> =
            Arc::new(std::sync::Mutex::new((0, Vec::new())));

        let stop_cb = stop.clone();
        let app_cb = app2.clone();
        let app_prof = app2.clone();
        let mode_prof = mode;
        let prof_slot = owner_slot.clone();
        let prof_cb = move |p: &ProfileInfo| {
            if let Some(st) = app_prof.try_state::<AppState>() {
                st.with_mode(mode_prof, |s| {
                    s.summary.nickname = p.nickname.clone();
                    s.summary.unique_id = p.unique_id.clone();
                    s.summary.mode = mode_prof.slug().to_string();
                });
            }
            let _ = app_prof.emit(EV_PROFILE_FETCHING, serde_json::json!({
                "mode": mode_prof.slug(),
                "nickname": p.nickname,
                "uniqueId": p.unique_id,
            }));
            if let Ok(mut o) = prof_slot.lock() {
                *o = crate::douyin::parser::Owner::from_profile(p);
            }
        };

        let owner_for_page = owner_slot.clone();
        let cp_for_page = cp_slot.clone();
        let folder_tag = collects_name.clone();
        // 闭包会拿走一份 slug，收尾时还要再用一次
        let slug_page = slug_job.clone();
        let page_cb = move |page: u32, list: &[serde_json::Value]| {
            if let Ok(mut cp) = cp_for_page.lock() {
                for v in list {
                    let (id, ct, is_top) = crate::douyin::parser::aweme_meta(v);
                    if !is_top && ct > cp.0 {
                        cp.0 = ct;
                    }
                    if !id.is_empty() && cp.1.len() < 300 {
                        cp.1.push(id);
                    }
                }
            }
            let owner = owner_for_page
                .lock()
                .map(|o| o.clone())
                .unwrap_or_default();
            // 就地解析：回调返回后原始 JSON 就被释放，
            // 抓几千条作品时内存不再随页数线性增长。
            let mut rows = crate::douyin::parser::parse_all(list, &owner);
            if !folder_tag.is_empty() {
                for r in &mut rows {
                    r.folders = vec![folder_tag.clone()];
                }
            }
            let stats = crate::douyin::parser::stats_all(list);
            let added = rows.len() as u32;
            let added_works = count_unique_works(&rows) as u32;
            let total = if let Some(st) = app_cb.try_state::<AppState>() {
                st.with_mode(mode, |s| {
                    s.tasks.extend(rows.iter().cloned());
                    s.stats.extend(stats);
                    s.tasks.len() as u32
                })
            } else {
                added
            };
            let _ = app_cb.emit(
                EV_FETCH_PAGE,
                FetchPageEvent {
                    mode: slug_page.clone(),
                    page,
                    added,
                    added_works,
                    total,
                    tasks: rows,
                },
            );
        };

        let result = if !collects_id.is_empty() {
            douyin
                .fetch_collect_folder(
                    &collects_id,
                    &cookies[0],
                    move || stop_cb.load(Ordering::Relaxed),
                    prof_cb,
                    page_cb,
                )
                .await
        } else if only_updates {
            let primary = &cookies[0];
            // 提前解析目标 sec_uid，从 SQLite 读取该 (mode, sec_uid) 的上次断点
            let target_sec = if url.is_empty() {
                douyin.self_profile(primary).await.ok().map(|p| p.sec_uid)
            } else {
                crate::douyin::api::resolve_sec_user_id(&douyin.client, &url, primary).await
            };
            let boundary = target_sec.as_deref().and_then(|sec| {
                let st = app2.state::<AppState>();
                st.get_checkpoint(mode.slug(), sec).map(|cp| {
                    crate::douyin::api::IncrementalBoundary {
                        latest_create_time: cp.latest_create_time,
                        recent_ids: cp.recent_ids.into_iter().collect(),
                    }
                })
            });
            if boundary.is_none() {
                log(&app2, "info", "尚未记录上次抓取断点，本次将执行完整抓取并建立断点");
            }
            douyin
                .fetch_all_with_boundary(
                    &url,
                    primary,
                    mode,
                    boundary.as_ref(),
                    move || stop_cb.load(Ordering::Relaxed),
                    prof_cb,
                    page_cb,
                )
                .await
        } else {
            douyin
                .fetch_all_multi(
                    &url,
                    &cookies,
                    mode,
                    move || stop_cb.load(Ordering::Relaxed),
                    prof_cb,
                    page_cb,
                )
                .await
        };

        let st = app2.state::<AppState>();
        let stopped = stop.load(Ordering::Relaxed);

        match result {
            Ok((profile, outcome)) => {
                if let Some(w) = &outcome.warning {
                    log(&app2, "error", format!("{}未抓全：{w}", mode.label()));
                }
                // 更新增量抓取断点（仅在非停止、非单个收藏夹模式下写入）
                if !stopped && collects_id.is_empty() && mode != FetchMode::Single {
                    if let Ok(cp) = cp_slot.lock() {
                        if cp.0 > 0 || !cp.1.is_empty() {
                            st.update_checkpoint(mode.slug(), &profile.sec_uid, cp.0, &cp.1);
                        }
                    }
                }
                // 「全部收藏」抓取完成后，若收藏夹规模适中（<=20 个且总数 <=1000），
                // 自动建立 aweme_id -> 收藏夹名[] 映射，使表格【收藏夹】表头倒三角可直接本地筛选。
                if !stopped && mode == FetchMode::Collect && collects_id.is_empty() {
                    if let Ok(folders) = douyin.list_collect_folders(&cookies[0]).await {
                        let total_in_folders: i64 = folders.iter().map(|f| f.total.max(0)).sum();
                        if !folders.is_empty() && folders.len() <= 20 && total_in_folders <= 1000 {
                            let mut id_map: std::collections::HashMap<String, Vec<String>> =
                                std::collections::HashMap::new();
                            let ctx = crate::douyin::api::FetchCtx::new(
                                douyin.client.clone(),
                                douyin.sim.clone(),
                                cookies[0].clone(),
                            );
                            for f in &folders {
                                if stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                let fname = f.name.clone();
                                let _ = ctx
                                    .fetch_collect_folder_videos(
                                        &f.id,
                                        || stop.load(Ordering::Relaxed),
                                        |_, items| {
                                            for it in items {
                                                if let Some(id) =
                                                    it.get("aweme_id").and_then(|v| v.as_str())
                                                {
                                                    let entry = id_map
                                                        .entry(id.to_string())
                                                        .or_default();
                                                    if !entry.contains(&fname) {
                                                        entry.push(fname.clone());
                                                    }
                                                }
                                            }
                                        },
                                    )
                                    .await;
                            }
                            if !id_map.is_empty() {
                                st.with_mode(mode, |s| {
                                    for r in &mut s.tasks {
                                        if let Some(fs) = id_map.get(&r.aweme_id) {
                                            r.folders = fs.clone();
                                        }
                                    }
                                });
                                let _ = app2.emit(
                                    EV_COLLECT_FOLDERS,
                                    serde_json::json!({
                                        "mode": slug_job,
                                        "map": id_map,
                                    }),
                                );
                            }
                        }
                    }
                }
                let (count, work_count) = st.with_mode(mode, |s| {
                    let works = count_unique_works(&s.tasks);
                    s.summary = FetchSummary {
                        nickname: profile.nickname.clone(),
                        unique_id: profile.unique_id.clone(),
                        sec_uid: profile.sec_uid.clone(),
                        count: s.tasks.len(),
                        work_count: works,
                        mode: slug_job.clone(),
                    };
                    s.fetching = false;
                    (s.summary.count, works)
                });
                remember_user(&app2, &st, &profile, &url, mode);
                if stopped {
                    log(&app2, "info", "抓取已停止");
                } else if only_updates && work_count == 0 {
                    log(&app2, "info", "已追平上次抓取位置，没有新增作品");
                } else if count != work_count {
                    log(
                        &app2,
                        "info",
                        format!("获取到 {work_count} 个作品（{count} 个文件）"),
                    );
                } else {
                    log(&app2, "info", format!("获取到 {work_count} 个作品"));
                }
                if !profile.sec_uid.is_empty() && !profile.avatar_url.is_empty() {
                    st.cache_user_profile(&profile.sec_uid, &profile.nickname, &profile.avatar_url);
                }
                let summary = st.summary_of(mode);
                let _ = app2.emit(EV_FETCH_DONE, summary);
            }
            Err(e) => {
                st.with_mode(mode, |s| s.fetching = false);
                if !stopped {
                    log(&app2, "error", format!("抓取失败: {e}"));
                }
                let _ = app2.emit(
                    EV_FETCH_DONE,
                    serde_json::json!({
                        "mode": slug_job,
                        "error": if stopped { String::new() } else { e.to_string() },
                        "stopped": stopped
                    }),
                );
            }
        }
    });

    Ok(StartAck { started: true })
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchFetchReq {
    pub urls: Vec<String>,
    pub mode: FetchMode,
    /// 是否把抓到的作者写进「历史记录」。
    ///
    /// 从关注列表发起的批量获取传 false：那些人本来就在关注列表里，
    /// 再往历史记录里塞一份只会让两个列表重复。
    #[serde(default)]
    pub remember: Option<bool>,
    /// 批量仅获取更新（逐个读取 SQLite 断点增量追新）
    #[serde(default)]
    pub only_updates: bool,
}

/// 批量抓取多个主页：串行执行，结果合并到同一页面。
#[tauri::command]
pub async fn batch_fetch(
    app: AppHandle,
    state: State<'_, AppState>,
    req: BatchFetchReq,
) -> AppResult<StartAck> {
    let Some(cookie) = state.active_cookie() else {
        return Err(AppError::msg("请先登录获取 Cookie"));
    };
    if req.urls.is_empty() {
        return Err(AppError::msg("请先勾选要批量获取的用户"));
    }
    if req.mode == FetchMode::Single {
        return Err(AppError::msg("批量获取不支持单作品模式"));
    }
    if state.downloading_count() > 0 {
        return Err(AppError::msg("正在下载作品，请等待完成或先停止下载"));
    }
    if state.any_fetching() {
        return Err(AppError::msg("已有抓取任务在进行中"));
    }

    let mode = req.mode;
    let slug = mode.slug().to_string();
    let remember = req.remember.unwrap_or(true);
    let only_updates = req.only_updates;
    state.reset_mode(mode);
    state.with_mode(mode, |st| st.fetching = true);
    state.fetch_flag(mode).store(false, Ordering::Relaxed);

    let douyin = state.douyin.clone();
    let stop = state.fetch_flag(mode);
    let app2 = app.clone();
    let urls = req.urls.clone();

    tauri::async_runtime::spawn(async move {
        let mut total_count = 0usize;
        let mut ok_users = 0usize;
        let mut failures: Vec<String> = Vec::new();

        for (i, u) in urls.iter().enumerate() {
            if stop.load(Ordering::Relaxed) {
                log(&app2, "info", "批量获取已停止");
                break;
            }
            log(
                &app2,
                "info",
                format!("批量获取 {}/{}：{}", i + 1, urls.len(), u),
            );

            let app_cb = app2.clone();
            let slug_cb = slug.clone();
            let stop_cb = stop.clone();
            // 每个用户单独一份 owner：作品必须带上自己的归属，否则批量下载会全堆一个目录
            let owner_slot: Arc<std::sync::Mutex<crate::douyin::parser::Owner>> =
                Arc::new(std::sync::Mutex::new(crate::douyin::parser::Owner::default()));
            let owner_for_prof = owner_slot.clone();
            let owner_for_page = owner_slot.clone();
            let cp_slot: Arc<std::sync::Mutex<(i64, Vec<String>)>> =
                Arc::new(std::sync::Mutex::new((0, Vec::new())));
            let cp_for_page = cp_slot.clone();
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
            let page_cb = move |page: u32, list: &[serde_json::Value]| {
                if let Ok(mut cp) = cp_for_page.lock() {
                    for v in list {
                        let (id, ct, is_top) = crate::douyin::parser::aweme_meta(v);
                        if !is_top && ct > cp.0 {
                            cp.0 = ct;
                        }
                        if !id.is_empty() && cp.1.len() < 300 {
                            cp.1.push(id);
                        }
                    }
                }
                let owner = owner_for_page
                    .lock()
                    .map(|o| o.clone())
                    .unwrap_or_default();
                // 就地解析，原始 JSON 用完即弃
                let rows = crate::douyin::parser::parse_all(list, &owner);
                let stats = crate::douyin::parser::stats_all(list);
                let mut fresh = Vec::with_capacity(rows.len());
                for r in rows {
                    if seen.insert(r.id.clone()) {
                        fresh.push(r);
                    }
                }
                let added = fresh.len() as u32;
                let added_works = count_unique_works(&fresh) as u32;
                let st = app_cb.state::<AppState>();
                st.with_mode(mode, |s| {
                    s.tasks.extend(fresh.iter().cloned());
                    s.stats.extend(stats);
                });
                let _ = app_cb.emit(
                    EV_FETCH_PAGE,
                    FetchPageEvent {
                        mode: slug_cb.clone(),
                        page,
                        added,
                        added_works,
                        total: 0,
                        tasks: fresh,
                    },
                );
            };
            let result = if only_updates {
                let target_sec =
                    crate::douyin::api::resolve_sec_user_id(&douyin.client, u, &cookie).await;
                let boundary = target_sec.as_deref().and_then(|sec| {
                    let st = app2.state::<AppState>();
                    st.get_checkpoint(mode.slug(), sec).map(|cp| {
                        crate::douyin::api::IncrementalBoundary {
                            latest_create_time: cp.latest_create_time,
                            recent_ids: cp.recent_ids.into_iter().collect(),
                        }
                    })
                });
                douyin
                    .fetch_all_with_boundary(
                        u,
                        &cookie,
                        mode,
                        boundary.as_ref(),
                        move || stop_cb.load(Ordering::Relaxed),
                        move |p: &ProfileInfo| {
                            if let Ok(mut o) = owner_for_prof.lock() {
                                *o = crate::douyin::parser::Owner::from_profile(p);
                            }
                        },
                        page_cb,
                    )
                    .await
            } else {
                douyin
                    .fetch_all(
                        u,
                        &cookie,
                        mode,
                        move || stop_cb.load(Ordering::Relaxed),
                        move |p: &ProfileInfo| {
                            if let Ok(mut o) = owner_for_prof.lock() {
                                *o = crate::douyin::parser::Owner::from_profile(p);
                            }
                        },
                        page_cb,
                    )
                    .await
            };

            match result {
                Ok((profile, outcome)) => {
                    if let Some(w) = &outcome.warning {
                        log(&app2, "error", format!("{u} 未抓全：{w}"));
                    }
                    total_count += outcome.count as usize;
                    ok_users += 1;
                    let st = app2.state::<AppState>();
                    if !profile.sec_uid.is_empty() && !profile.avatar_url.is_empty() {
                        st.cache_user_profile(
                            &profile.sec_uid,
                            &profile.nickname,
                            &profile.avatar_url,
                        );
                    }
                    if !stop.load(Ordering::Relaxed) {
                        if let Ok(cp) = cp_slot.lock() {
                            if cp.0 > 0 || !cp.1.is_empty() {
                                st.update_checkpoint(mode.slug(), &profile.sec_uid, cp.0, &cp.1);
                            }
                        }
                    }
                    st.with_mode(mode, |s| {
                        if s.summary.nickname.is_empty() {
                            s.summary.nickname = profile.nickname.clone();
                            s.summary.unique_id = profile.unique_id.clone();
                            s.summary.sec_uid = profile.sec_uid.clone();
                        }
                    });
                    let app_ref = app2.clone();
                    if remember {
                        remember_user(&app_ref, &app2.state::<AppState>(), &profile, u, mode);
                    }
                }
                Err(e) => {
                    log(&app2, "error", format!("{u} 获取失败: {e}"));
                    failures.push(format!("{u}: {e}"));
                }
            }
            // 用户之间留间隔，降低风控概率
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        }

        let st = app2.state::<AppState>();
        let work_count = st.with_mode(mode, |s| {
            let works = count_unique_works(&s.tasks);
            s.fetching = false;
            s.summary.count = s.tasks.len();
            s.summary.work_count = works;
            works
        });
        log(
            &app2,
            "info",
            format!(
                "批量获取完成：{ok_users}/{} 个用户成功，共获取到 {work_count} 个作品",
                urls.len()
            ),
        );
        let _ = app2.emit(
            EV_FETCH_DONE,
            serde_json::json!({
                "mode": slug,
                "count": total_count,
                "workCount": work_count,
                "nickname": "",
                "uniqueId": "",
            }),
        );
    });

    Ok(StartAck { started: true })
}

#[tauri::command]
pub fn stop_fetch(app: AppHandle, state: State<'_, AppState>, mode: String) {
    if let Ok(m) = parse_mode(&mode) {
        state.fetch_flag(m).store(true, Ordering::Relaxed);
        log(&app, "info", format!("已请求停止获取{}", m.label()));
    }
}

#[tauri::command]
pub fn clear_tasks(state: State<'_, AppState>, mode: String) -> AppResult<()> {
    let m = parse_mode(&mode)?;
    state.reset_mode(m);
    Ok(())
}

/// 查询后端当前状态（前端切页回来 / 热重载时用它恢复视图）。
#[tauri::command]
pub fn get_runtime(state: State<'_, AppState>) -> Vec<ModeState> {
    state.all_modes()
}

#[tauri::command]
pub fn get_tasks(state: State<'_, AppState>, mode: String) -> AppResult<Vec<TaskRow>> {
    let m = parse_mode(&mode)?;
    Ok(state.read_mode(m, |st| st.tasks.clone()).unwrap_or_default())
}

// ---------------- 下载 ----------------

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadReq {
    pub mode: FetchMode,
    #[serde(default)]
    pub ids: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BusyState {
    pub busy: bool,
    pub downloading: bool,
    pub fetching: bool,
}

/// 启动下载后立即返回；进度与结果通过事件推送。
#[tauri::command]
pub async fn start_download(
    app: AppHandle,
    state: State<'_, AppState>,
    req: DownloadReq,
) -> AppResult<BusyState> {
    let mode = req.mode;
    if state.downloading_count() > 0 {
        return Err(AppError::msg("已有下载任务在进行中，请等待完成"));
    }
    if state.read_mode(mode, |st| st.fetching).unwrap_or(false) {
        return Err(AppError::msg("正在获取作品，请先等待获取完成"));
    }

    let settings = state.settings_snapshot();
    let summary = state.summary_of(mode);
    let selected = state.tasks_by_ids(mode, &req.ids);
    if selected.is_empty() {
        return Err(AppError::msg("请先选择要下载的作品"));
    }

    let root = crate::config::download_root(&settings);

    // 目录由每个任务自己的 owner 决定：批量获取多个用户时各进各的文件夹。
    // summary 只用于兜底（单作品模式可能拿不到 owner）。
    let fallback_owner = crate::douyin::parser::Owner {
        nickname: summary.nickname.clone(),
        unique_id: summary.unique_id.clone(),
        sec_uid: summary.sec_uid.clone(),
    };
    let selected: Vec<TaskRow> = selected
        .into_iter()
        .map(|mut t| {
            if t.owner_nickname.is_empty() {
                t.owner_nickname = fallback_owner.nickname.clone();
                t.owner_unique_id = fallback_owner.unique_id.clone();
                t.owner_sec_uid = fallback_owner.sec_uid.clone();
            }
            t
        })
        .collect();

    let ctx = Arc::new(DownloadCtx {
        client: state.download_client.clone(),
        cookie: state.active_cookie().unwrap_or_default(),
        referer: "https://www.douyin.com/".into(),
        concurrency: settings.threads as usize,
        include_date: settings.include_date_in_filename,
        use_mix_folder: settings.use_mix_folder,
        root,
        folder_suffix: mode.folder_suffix().to_string(),
        live_photo_mode: settings.live_photo_mode.clone(),
    });

    let (todo, already) = crate::download::plan_downloads(&selected, &ctx);
    let protected: std::collections::HashSet<std::path::PathBuf> =
        already.iter().map(|p| p.target.clone()).collect();
    let skipped = already.len() as u32;
    // 跳过只报总数：一次几百个作品的批次里逐条打印会把真正的失败信息埋掉
    if skipped > 0 {
        log(&app, "info", format!("跳过 {skipped} 个已存在的文件"));
    }

    let slug = mode.slug().to_string();

    // 初始化单作品下载明细列表（供底部抽屉展示，含待下载项与已跳过项）
    let mut initial_items: Vec<DownloadItemProgress> = Vec::with_capacity(todo.len() + already.len());
    for p in &todo {
        initial_items.push(DownloadItemProgress {
            id: p.row.id.clone(),
            desc: p.row.desc.clone(),
            kind: p.row.kind.clone(),
            status: "pending".to_string(),
            downloaded: 0,
            total: p.row.data_size,
            error: String::new(),
            save_path: String::new(),
        });
    }
    for p in &already {
        let sz = std::fs::metadata(&p.target)
            .map(|m| m.len())
            .unwrap_or(p.row.data_size);
        initial_items.push(DownloadItemProgress {
            id: p.row.id.clone(),
            desc: p.row.desc.clone(),
            kind: p.row.kind.clone(),
            status: "skipped".to_string(),
            downloaded: sz,
            total: sz,
            error: String::new(),
            save_path: p.target.to_string_lossy().to_string(),
        });
    }
    state.with_mode(mode, |s| s.download_items = initial_items.clone());
    let _ = app.emit(
        EV_DOWNLOAD_ITEMS,
        DownloadItemsEvent {
            mode: slug.clone(),
            reset: true,
            items: initial_items,
        },
    );

    if todo.is_empty() {
        let done = DownloadSummary {
            mode: slug.clone(),
            ok: 0,
            skipped,
            reused: 0,
            failed: 0,
            stopped: false,
            failures: Vec::new(),
        };
        state.with_mode(mode, |s| {
            s.progress = ProgressEvent {
                mode: slug.clone(),
                completed: skipped,
                total: skipped,
            };
            s.last_download = Some(done.clone());
        });
        log(&app, "info", format!("全部已存在，跳过 {skipped} 个"));
        let _ = app.emit(EV_DOWNLOAD_DONE, done);
        return Ok(BusyState {
            busy: false,
            downloading: false,
            fetching: false,
        });
    }

    let total = todo.len() as u32;
    state.download_flag(mode).store(false, Ordering::Relaxed);
    state.with_mode(mode, |s| {
        s.downloading = true;
        s.progress = ProgressEvent {
            mode: slug.clone(),
            completed: 0,
            total,
        };
    });

    let app2 = app.clone();
    let stop = state.download_flag(mode);
    let slug2 = slug.clone();

    tauri::async_runtime::spawn(async move {
        let app_ev = app2.clone();
        let slug_ev = slug2.clone();
        let app_items = app2.clone();
        let slug_items = slug2.clone();
        let stop_q = stop.clone();

        let result = crate::download::run_planned_queue_with_items(
            todo,
            protected,
            ctx,
            move || stop_q.load(Ordering::Relaxed),
            move |p| {
                if let Some(st) = app_ev.try_state::<AppState>() {
                    st.with_mode(mode, |s| {
                        s.progress.completed = p.completed;
                        s.progress.total = p.total;
                    });
                }
                let _ = app_ev.emit(
                    EV_PROGRESS,
                    ProgressEvent {
                        mode: slug_ev.clone(),
                        completed: p.completed,
                        total: p.total,
                    },
                );
            },
            move |batch| {
                if let Some(st) = app_items.try_state::<AppState>() {
                    st.with_mode(mode, |s| {
                        let idx: std::collections::HashMap<String, usize> = s
                            .download_items
                            .iter()
                            .enumerate()
                            .map(|(i, it)| (it.id.clone(), i))
                            .collect();
                        for it in &batch {
                            if let Some(&pos) = idx.get(&it.id) {
                                s.download_items[pos] = it.clone();
                            } else {
                                s.download_items.push(it.clone());
                            }
                        }
                    });
                }
                let _ = app_items.emit(
                    EV_DOWNLOAD_ITEMS,
                    DownloadItemsEvent {
                        mode: slug_items.clone(),
                        reset: false,
                        items: batch,
                    },
                );
            },
        )
        .await;

        let st = app2.state::<AppState>();
        st.with_mode(mode, |s| s.downloading = false);

        match result {
            Ok(mut s) => {
                s.skipped += skipped;
                s.mode = slug2.clone();
                st.with_mode(mode, |st2| st2.last_download = Some(s.clone()));
                let reuse_part = if s.reused > 0 {
                    format!("（复用 {}）", s.reused)
                } else {
                    String::new()
                };
                let msg = if s.stopped {
                    format!(
                        "下载已停止：成功 {}{}，失败 {}，跳过 {}",
                        s.ok, reuse_part, s.failed, s.skipped
                    )
                } else {
                    format!(
                        "下载完成：成功 {}{}，失败 {}，跳过 {}",
                        s.ok, reuse_part, s.failed, s.skipped
                    )
                };
                log(&app2, if s.failed > 0 { "warn" } else { "info" }, msg);

                // 失败逐个列出：统一由后端发 EV_LOG，前端不再重复 pushLog
                for (desc, reason) in &s.failures {
                    let short: String = desc.chars().take(60).collect();
                    log(&app2, "error", format!("失败：{short} —— {reason}"));
                }
                let _ = app2.emit(EV_DOWNLOAD_DONE, s);
            }
            Err(e) => {
                log(&app2, "error", format!("下载异常: {e}"));
                let _ = app2.emit(
                    EV_DOWNLOAD_DONE,
                    DownloadSummary {
                        mode: slug2,
                        ok: 0,
                        skipped,
                        reused: 0,
                        failed: total,
                        stopped: true,
                        failures: Vec::new(),
                    },
                );
            }
        }
    });

    Ok(BusyState {
        busy: true,
        downloading: true,
        fetching: false,
    })
}

#[tauri::command]
pub fn stop_download(app: AppHandle, state: State<'_, AppState>, mode: String) {
    if let Ok(m) = parse_mode(&mode) {
        state.download_flag(m).store(true, Ordering::Relaxed);
        log(&app, "info", "已请求停止下载，正在收尾");
    }
}

/// 供关闭窗口前查询：是否还有任务在跑。
#[tauri::command]
pub fn query_busy(state: State<'_, AppState>) -> BusyState {
    let downloading = state.downloading_count() > 0;
    let fetching = state.any_fetching();
    BusyState {
        busy: downloading || fetching,
        downloading,
        fetching,
    }
}

/// 抓取成功后把该用户记进历史用户表（SQLite，不设数量上限）。
///
/// 规则：
/// - 只记「有主页链接」的抓取（单作品模式抓到的是作者，链接指向作品页，跳过）
/// - 按 `sec_uid` 去重，重复抓取时若昵称变了就地更新
fn remember_user(app: &AppHandle, state: &AppState, profile: &ProfileInfo, url: &str, mode: FetchMode) {
    if mode == FetchMode::Single || url.trim().is_empty() || profile.nickname.is_empty() {
        return;
    }
    let sec = profile.sec_uid.clone();
    if sec.is_empty() {
        return;
    }
    if let Err(e) = state.upsert_history_user(&profile.nickname, &sec) {
        log(app, "warn", format!("保存用户列表失败: {e}"));
    }
}

/// 退出前停止全部任务（前端点「是」时调用）。
#[tauri::command]
pub fn stop_all(state: State<'_, AppState>) {
    state.stop_all();
}

/// 隐藏主窗口到系统托盘（保持进程存活）。
#[tauri::command]
pub fn hide_to_tray(app: AppHandle) {
    crate::tray::hide_to_tray(&app);
}

/// 真正退出进程。置 QUITTING 后窗口的 closeRequested 不再被拦截。
#[tauri::command]
pub fn quit_app(app: AppHandle) {
    crate::tray::quit_app(&app);
}

/// 从托盘恢复主窗口（前端也可主动调用）。
#[tauri::command]
pub fn show_main(app: AppHandle) {
    crate::tray::show_main(&app);
}

// ---------------- 导出 ----------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub path: String,
}

#[tauri::command]
pub fn export_urls(app: AppHandle, state: State<'_, AppState>, mode: String) -> AppResult<ExportResult> {
    let m = parse_mode(&mode)?;
    let settings = state.settings_snapshot();
    // 只取导出需要的两样东西：任务与摘要。整份 ModeState 克隆会连
    // stats 一起复制，几千条时白付一笔内存与时间。
    let (summary, tasks) = state
        .read_mode(m, |st| (st.summary.clone(), st.tasks.clone()))
        .unwrap_or_default();
    if tasks.is_empty() {
        return Err(AppError::msg("没有作品数据可以导出"));
    }
    let folder = crate::config::urls_root(&settings);
    let groups = group_by_owner(&tasks);
    if groups.len() > 1 {
        log(
            &app,
            "info",
            format!("按 {} 个作者分别导出直链", groups.len()),
        );
    }
    let path = crate::export::write_urls_grouped(
        &folder,
        &fallback_base(&summary, m.slug()),
        &groups,
        settings.add_title_when_export_urls,
    )?;
    Ok(ExportResult { path })
}

#[tauri::command]
pub fn export_excel(app: AppHandle, state: State<'_, AppState>, mode: String) -> AppResult<ExportResult> {
    let m = parse_mode(&mode)?;
    let settings = state.settings_snapshot();
    let (summary, tasks, stats) = state
        .read_mode(m, |st| (st.summary.clone(), st.tasks.clone(), st.stats.clone()))
        .unwrap_or_default();
    if tasks.is_empty() {
        return Err(AppError::msg("没有作品数据可以导出"));
    }
    let folder = crate::config::excel_root(&settings);
    // 有统计就用真实互动数据，缺哪条用作品自身信息补齐（互动字段为 0）
    let groups = group_rows_by_owner(&tasks, &stats);
    if groups.len() > 1 {
        log(
            &app,
            "info",
            format!("按 {} 个作者分别导出 Excel", groups.len()),
        );
    }
    let path = crate::export::write_xlsx_grouped(
        &folder,
        &fallback_base(&summary, m.slug()),
        &groups,
    )?;
    Ok(ExportResult { path })
}

/// 兜底文件名：一批数据里只有一个作者时用它，规则与旧版一致。
fn fallback_base(summary: &FetchSummary, mode: &str) -> String {
    crate::config::user_folder_name(
        if summary.nickname.is_empty() {
            "抖音用户"
        } else {
            &summary.nickname
        },
        &summary.unique_id,
        mode,
    )
}

/// 按作品归属的作者分组。
///
/// 批量获取把多个人的作品合并进了同一页，导出时若只按页面 summary（第一个人的
/// 昵称）生成一个文件，其余人的作品会被写进这个人的文件里。这里以作品自带的
/// `owner_*` 分组，每人一份；`owner` 全空的旧数据退回 `fallback_base`。
fn group_by_owner(tasks: &[TaskRow]) -> Vec<crate::export::OwnerGroup<'_>> {
    use std::collections::BTreeMap;
    let mut map: BTreeMap<String, Vec<&TaskRow>> = BTreeMap::new();
    for t in tasks {
        map.entry(owner_key(t)).or_default().push(t);
    }
    map.into_iter()
        .map(|(name, rows)| crate::export::OwnerGroup { name, rows })
        .collect()
}

/// Excel 版本：按 `aweme_id` 把作品与统计行配对，再按作者分组。
///
/// 不能用下标配对：一条图集作品在 `tasks` 里会展开成多条（每张图一条），
/// 而 `stats` 里只有一条，两者长度必然不等。按下标配对会一条都匹配不上，
/// 最终 `groups` 为空、导出报「没有可导出的作品」。
///
/// 同一条作品在 `tasks` 里出现多次时只占一行，避免 Excel 里出现重复条目。
/// 统计行缺失时用作品自身信息补齐（互动字段为 0），不做下标回退——那样
/// 会把别的作品的互动数据套到这条上。
fn group_rows_by_owner(
    tasks: &[TaskRow],
    stats: &[AwemeStat],
) -> Vec<crate::export::ExcelGroup> {
    use std::collections::{BTreeMap, HashMap, HashSet};
    let stat_map: HashMap<&str, &AwemeStat> = stats
        .iter()
        .filter(|s| !s.aweme_id.is_empty())
        .map(|s| (s.aweme_id.as_str(), s))
        .collect();
    let mut emitted: HashSet<&str> = HashSet::new();
    let mut map: BTreeMap<String, Vec<crate::export::ExcelRow>> = BTreeMap::new();
    for t in tasks {
        if !t.aweme_id.is_empty() && !emitted.insert(t.aweme_id.as_str()) {
            continue;
        }
        let row = stat_map
            .get(t.aweme_id.as_str())
            .copied()
            .map(stat_to_row)
            .or_else(|| build_excel_rows(std::slice::from_ref(t)).pop());
        if let Some(r) = row {
            map.entry(owner_key(t)).or_default().push(r);
        }
    }
    map.into_iter()
        .map(|(name, rows)| crate::export::ExcelGroup { name, rows })
        .collect()
}

/// 作者目录名：昵称-unique_id，与下载目录、旧导出一致。缺失时用 sec_uid 兜底。
fn owner_key(t: &TaskRow) -> String {
    if t.owner_nickname.is_empty() && t.owner_unique_id.is_empty() && t.owner_sec_uid.is_empty() {
        return String::new();
    }
    crate::config::user_folder_name(
        if t.owner_nickname.is_empty() {
            "抖音用户"
        } else {
            &t.owner_nickname
        },
        &t.owner_unique_id,
        "",
    )
}

/// 把精简统计转成 Excel 行。
fn stat_to_row(s: &AwemeStat) -> crate::export::ExcelRow {
    let publish_time = chrono::DateTime::from_timestamp(s.create_time, 0)
        .map(|d| {
            use chrono::{Local, TimeZone};
            Local
                .timestamp_opt(d.timestamp(), 0)
                .single()
                .map(|l| l.format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_default()
        })
        .unwrap_or_default();

    let link = if s.aweme_id.is_empty() {
        String::new()
    } else if s.is_album {
        format!("https://www.douyin.com/note/{}", s.aweme_id)
    } else {
        format!("https://www.douyin.com/video/{}", s.aweme_id)
    };

    crate::export::ExcelRow {
        kind: if s.is_album { "图集".into() } else { "视频".into() },
        publish_time,
        desc: s.desc.clone(),
        mix: s.mix.clone(),
        digg: s.digg,
        comment: s.comment,
        collect: s.collect,
        share: s.share,
        recommend: s.recommend,
        duration: crate::export::duration_text(s.duration),
        link,
    }
}

/// 兜底：只有 TaskRow 时导出的行（互动字段为 0）。
///
/// 由 TaskRow 生成 Excel 行（统计字段缺失时的兜底路径）。
fn build_excel_rows(tasks: &[TaskRow]) -> Vec<crate::export::ExcelRow> {
    tasks
        .iter()
        .map(|t| crate::export::ExcelRow {
            kind: match t.kind.as_str() {
                "image" => "图集".to_string(),
                "live" => "实况".to_string(),
                _ => "视频".to_string(),
            },
            publish_time: t.date.clone(),
            desc: t.desc.clone(),
            mix: t.mix.clone(),
            digg: 0,
            comment: 0,
            collect: 0,
            share: 0,
            recommend: 0,
            duration: String::new(),
            link: if t.aweme_id.is_empty() {
                String::new()
            } else if t.is_image {
                format!("https://www.douyin.com/note/{}", t.aweme_id)
            } else {
                format!("https://www.douyin.com/video/{}", t.aweme_id)
            },
        })
        .collect()
}

// ---------------- 杂项 ----------------

#[tauri::command]
pub fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// 打开 path 所在的位置。
///
/// - 传目录：直接打开这个目录
/// - 传文件：打开父目录并**选中该文件**（Windows 上是资源管理器的定位行为）
///
/// 用 `reveal_item_in_dir` 而不是 `open_path(parent)`：后者只会停在目录里，
/// 用户还得自己找刚导出的那个文件。
#[tauri::command]
pub fn reveal_path(app: AppHandle, path: String) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let target = std::path::PathBuf::from(&path);
    if target.is_dir() {
        app.opener()
            .open_path(path, None::<&str>)
            .map_err(|e| AppError::msg(format!("打开目录失败: {e}")))?;
        return Ok(());
    }

    // 文件可能已被用户删掉（导出后又清理了），此时退回打开父目录，不要报错。
    if target.exists() {
        if app.opener().reveal_item_in_dir(&target).is_ok() {
            return Ok(());
        }
    }
    let dir = target
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or(target);
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|e| AppError::msg(format!("打开目录失败: {e}")))?;
    Ok(())
}

#[tauri::command]
pub fn open_path(app: AppHandle, path: String) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| AppError::msg(format!("打开失败: {e}")))?;
    Ok(())
}

/// 扫描下载目录内的所有已下载作品（供侧边栏「已下载」页面展示）。
#[tauri::command]
pub async fn list_downloaded(
    state: State<'_, AppState>,
) -> AppResult<crate::download::library::DownloadedLibrary> {
    let settings = state.settings_snapshot();
    let root = crate::config::download_root(&settings);
    let scan_root = root.clone();
    let mut lib = tokio::task::spawn_blocking(move || crate::download::library::scan_library(&scan_root))
        .await
        .map_err(|e| AppError::msg(format!("扫描已下载目录失败: {e}")))?;

    // 从 SQLite 缓存 + 已登录账号回填用户头像与纯用户名（不显示抖音号）
    let avatars = state.user_avatar_map();
    let nicknames = state.user_nickname_map();
    for a in &mut lib.authors {
        if !a.sec_uid.is_empty() {
            if let Some(url) = avatars.get(&a.sec_uid) {
                a.avatar_url = url.clone();
            }
            if let Some(nick) = nicknames.get(&a.sec_uid) {
                a.display_name = nick.clone();
            }
        }
    }

    let client = state.download_client.clone();
    let proxy = state
        .preview_proxy
        .get_or_try_init(|| async move { crate::net::preview::PreviewProxy::start(client).await })
        .await?;
    proxy.set_library_root(root);
    lib.thumb_base_url = proxy.thumb_base_url();
    Ok(lib)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshAvatarsResult {
    pub avatars: std::collections::HashMap<String, String>,
    pub updated: usize,
    pub failed: usize,
}

/// 批量刷新指定用户的头像与昵称缓存（供「已下载 → 用户列表」右键/批量菜单使用）。
#[tauri::command]
pub async fn refresh_user_avatars(
    state: State<'_, AppState>,
    sec_uids: Vec<String>,
) -> AppResult<RefreshAvatarsResult> {
    let Some(cookie) = state.active_cookie() else {
        return Err(AppError::msg("请先登录获取 Cookie"));
    };
    let mut seen = std::collections::HashSet::new();
    let unique: Vec<String> = sec_uids
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .collect();
    if unique.is_empty() {
        return Err(AppError::msg("所选用户没有可用的身份标记（.sec_uid_*）"));
    }

    let mut avatars = std::collections::HashMap::new();
    let mut updated = 0usize;
    let mut failed = 0usize;
    for (i, sec) in unique.iter().enumerate() {
        match state.douyin.profile_by_sec_uid(sec, &cookie).await {
            Ok(p) => {
                if !p.avatar_url.is_empty() {
                    avatars.insert(sec.clone(), p.avatar_url.clone());
                }
                state.cache_user_profile(sec, &p.nickname, &p.avatar_url);
                updated += 1;
            }
            Err(_) => {
                failed += 1;
            }
        }
        if i + 1 < unique.len() {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
    }
    Ok(RefreshAvatarsResult {
        avatars,
        updated,
        failed,
    })
}

/// 为本地已下载文件生成本机流式预览代理 URL（严格校验路径在下载目录内）。
#[tauri::command]
pub async fn preview_local_file(state: State<'_, AppState>, path: String) -> AppResult<String> {
    let settings = state.settings_snapshot();
    let root = crate::config::download_root(&settings);
    let target = crate::download::library::resolve_inside_root(&root, std::path::Path::new(&path))?;
    let client = state.download_client.clone();
    let proxy = state
        .preview_proxy
        .get_or_try_init(|| async move { crate::net::preview::PreviewProxy::start(client).await })
        .await?;
    Ok(proxy.register_local(target))
}

/// 删除下载目录内选中的本地文件（仅允许删除下载根目录下的文件）。
#[tauri::command]
pub async fn delete_downloaded_files(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> AppResult<u32> {
    let settings = state.settings_snapshot();
    let root = crate::config::download_root(&settings);
    tokio::task::spawn_blocking(move || {
        crate::download::library::delete_files_inside_root(&root, &paths)
    })
    .await
    .map_err(|e| AppError::msg(format!("删除文件失败: {e}")))?
}

/// 为软件内弹窗预览生成本机流式代理 URL（自动补 Referer/UA 并透传 Range）。
#[tauri::command]
pub async fn preview_media_url(state: State<'_, AppState>, url: String) -> AppResult<String> {
    let trimmed = url.trim().to_string();
    let parsed = url::Url::parse(&trimmed)
        .map_err(|e| AppError::msg(format!("链接无效: {e}")))?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err(AppError::msg("只支持 http/https 链接"));
    }
    if !is_douyin_host(&parsed) && !is_media_host(&parsed) {
        return Err(AppError::msg(format!(
            "不是抖音链接: {}",
            parsed.host_str().unwrap_or("")
        )));
    }
    let client = state.download_client.clone();
    let proxy = state
        .preview_proxy
        .get_or_try_init(|| async move { crate::net::preview::PreviewProxy::start(client).await })
        .await?;
    Ok(proxy.register(trimmed))
}

/// 用系统浏览器打开抖音链接（用户主页 / 作品页 / 视频直链）。
///
/// 只接受 http/https 且主机是抖音或已知内容域名的地址：这个命令会被前端用
/// 列表里的数据调用，加一层校验可以避免配置文件里的脏 URL 被直接丢给系统浏览器。
///
/// **抖音自己的地址（含 `/aweme/v1/play/`）一律直接交给浏览器**，不做探测。
/// play 地址是一条 302 链，服务端每次抽到的节点可能不同，浏览器跳完全程能拿到
/// 内容；而程序探测时只能看到第一跳的 302，用它来判断「能不能播」会误判。
///
/// `probe` 只对**裸 CDN 直链**有意义：节点分「可裸开」和「只认站内 Referer」
/// 两类，探不通就换一条，全不通再用 `fallback`（作品页）兜底。
#[tauri::command]
pub async fn open_external(
    app: AppHandle,
    url: String,
    probe: Option<bool>,
    fallback: Option<String>,
) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let trimmed = url.trim().to_string();
    let parsed = url::Url::parse(&trimmed)
        .map_err(|e| AppError::msg(format!("链接无效: {e}")))?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err(AppError::msg("只支持 http/https 链接"));
    }
    let douyin = is_douyin_host(&parsed);
    if !douyin && !is_media_host(&parsed) {
        return Err(AppError::msg(format!(
            "不是抖音链接: {}",
            parsed.host_str().unwrap_or("")
        )));
    }
    let safe_fallback = fallback
        .map(|f| f.trim().to_string())
        .filter(|f| url::Url::parse(f).map(|u| is_douyin_host(&u)).unwrap_or(false));

    let target = if douyin || !probe.unwrap_or(false) {
        // 抖音自己的地址（主页 / 作品页 / play 中转）浏览器能自己走完跳转。
        trimmed
    } else {
        // 裸 CDN 直链：探一次能不能裸开，探不通退回作品页。
        pick_reachable(&trimmed)
            .await
            .or(safe_fallback)
            .unwrap_or(trimmed)
    };

    app.opener()
        .open_url(target, None::<&str>)
        .map_err(|e| AppError::msg(format!("打开链接失败: {e}")))?;
    Ok(())
}

fn is_douyin_host(u: &url::Url) -> bool {
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    host == "douyin.com"
        || host.ends_with(".douyin.com")
        || host == "iesdouyin.com"
        || host.ends_with(".iesdouyin.com")
}

/// 判断一个地址是不是「内容本身」，而不是中转/页面。
///
/// 抖音的 CDN 地址会落在多个域名上：`*.douyinvod.com`、`*.douyinpic.com`
/// 是自己家的；播放时还会跳到第三方 CDN（`*.zjcdn.com`、`*.bdcgslb.com`
/// 等），这些也是同一份视频的实体地址。跳转链中间任何一跳的域名都可能
/// 出现在用户复制出来的链接里，所以这里按「已知内容域名」放行，而不是
/// 只认抖音自家域名——否则用户贴一条 zjcdn 的直链会被当成非法链接拦掉。
fn is_media_host(u: &url::Url) -> bool {
    /// 内容域名：按「等于或点号边界后缀」匹配，避免 `evil.test/x.douyinvod.com`
    /// 这种把域名塞进路径的地址被误放行。
    const MEDIA_DOMAINS: &[&str] = &[
        "douyinvod.com",
        "douyinpic.com",
        "douyinstatic.com",
        "douyincdn.com",
        "zjcdn.com",
        "bdcgslb.com",
        "bytecdn.com",
        "bytecdn.cn",
        "bytedance.com",
        "bytedance.net",
    ];

    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    MEDIA_DOMAINS
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// 探一个候选地址，返回它是否能让系统浏览器裸开拿到内容。
///
/// 关键点：**不跟随跳转**。跟随跳转的探测会「替浏览器走了一步」——探测时
/// 中转地址 302 到某个节点并拿到 200，于是把它交出去；浏览器自己再跳一次，
/// 服务端重新抽签到另一个需要 Referer 的节点就是 403。只有对「内容地址」
/// 本体的 2xx/206 才算通过。
async fn probe_ok(cand: &str) -> bool {
    let Ok(client) = crate::douyin::api::client() else {
        return false;
    };
    if url::Url::parse(cand).map(|u| !is_media_host(&u)).unwrap_or(true) {
        return false;
    }
    // 只要头，不拉整段视频：几 MB 的 body 没必要为了一次探测下载下来。
    match client.get(cand).header("Range", "bytes=0-0").send().await {
        Ok(r) => {
            let code = r.status().as_u16();
            code == 200 || code == 206
        }
        Err(_) => false,
    }
}

/// 从候选 URL 列表里挑一个「系统浏览器裸开能拿到内容」的链接。
///
/// 抖音视频的 `url_list` 是同一个文件在多个 CDN 节点上的地址，节点分两类：
/// 一类允许无 Referer 直接访问（域名里通常带 `-weba`），另一类的防盗链要求
/// 请求必须来自抖音站内，浏览器从地址栏打开会被 403。程序自己发请求时可以
/// 补 Referer，但系统浏览器补不了，所以这里先探一次。
///
/// `/aweme/v1/play/` 这类中转地址**一律不作为候选**：它的 302 目标是服务端
/// 抽签的，探测时抽到 `-weba` 不代表用户打开时也抽到。必须先把 Location
/// 解析出来，再对实体地址（及其 `-weba` 变体）逐个验证。
///
/// 全部不可达返回 None，由调用方决定兜底（通常是作品页）。
async fn pick_reachable(primary: &str) -> Option<String> {
    let parsed = url::Url::parse(primary).ok()?;

    // 先算出「实体地址」列表：中转地址解析出 Location，直链就是它自己。
    let mut media: Vec<String> = Vec::new();
    if is_media_host(&parsed) {
        media.push(primary.to_string());
    } else if let Some(real) = resolve_play_redirect(primary).await {
        media.push(real);
    }

    // 每个实体地址都补一个 `-weba` 变体，并且排在前面：实测同一作品的
    // url_list 里 `-web` 与 `-weba` 的下标是随机的，但 `-weba` 裸开必 206、
    // `-web` 裸开必 403，换出来的那个命中率最高。
    let mut candidates: Vec<String> = Vec::new();
    for m in &media {
        if let Some(alt) = swap_to_weba(m) {
            candidates.push(alt);
        }
    }
    candidates.extend(media);

    for cand in &candidates {
        if probe_ok(cand).await {
            return Some(cand.clone());
        }
    }
    None
}

/// 取 `/aweme/v1/play/` 这类中转地址的 302 目标，不跟随跳转。
async fn resolve_play_redirect(url: &str) -> Option<String> {
    // 这里要的是 Location 头本身，所以必须用一个禁止自动跳转的 client；
    // 共享 client 是跟随跳转的，拿到的会是最终页而不是目标地址。
    let no_follow = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .ok()?;
    let resp = no_follow
        .get(url)
        .header("Range", "bytes=0-0")
        .send()
        .await
        .ok()?;
    if !resp.status().is_redirection() {
        return None;
    }
    let location = resp.headers().get("location")?.to_str().ok()?.to_string();
    // 相对 Location 少见，但拼一下更稳。
    if location.starts_with("http") {
        Some(location)
    } else {
        url::Url::parse(url).ok()?.join(&location).ok().map(|u| u.to_string())
    }
}

/// 把 `v26-web.douyinvod.com` 换成 `v26-weba.douyinvod.com`。
///
/// 只改主机名的第一段：`v26-web` → `v26-weba`。没有这个形式的返回 None。
fn swap_to_weba(raw: &str) -> Option<String> {
    let mut parsed = url::Url::parse(raw).ok()?;
    let host = parsed.host_str()?.to_string();
    let (first, rest) = host.split_once('.')?;
    if !first.ends_with("-web") {
        return None;
    }
    let swapped = format!("{first}a.{rest}");
    parsed.set_host(Some(&swapped)).ok()?;
    Some(parsed.to_string())
}

/// 用户主页链接。
pub fn user_home_url(sec_uid: &str) -> String {
    format!("https://www.douyin.com/user/{sec_uid}")
}

#[tauri::command]
pub fn download_base() -> String {
    crate::config::default_download_base()
        .to_string_lossy()
        .to_string()
}

#[tauri::command]
pub fn open_download_root(app: AppHandle, state: State<'_, AppState>) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let settings = state.settings_snapshot();
    let root = crate::config::download_root(&settings);
    std::fs::create_dir_all(&root)?;
    app.opener()
        .open_path(root.to_string_lossy(), None::<&str>)
        .map_err(|e| AppError::msg(format!("打开目录失败: {e}")))?;
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::{group_rows_by_owner, is_douyin_host, is_media_host, swap_to_weba};

    fn u(s: &str) -> url::Url {
        url::Url::parse(s).expect("测试用的都是合法 URL")
    }

    fn task(id: &str, aweme_id: &str, owner: &str) -> crate::models::TaskRow {
        crate::models::TaskRow {
            id: id.into(),
            aweme_id: aweme_id.into(),
            owner_nickname: owner.into(),
            owner_unique_id: "111".into(),
            owner_sec_uid: format!("sec{owner}"),
            date: "2025-01-01".into(),
            desc: format!("{aweme_id}-{id}"),
            mix: String::new(),
            kind: "image".into(),
            url: String::new(),
            play_url: String::new(),
            preview_url: String::new(),
            cover_url: String::new(),
            live_photo_url: String::new(),
            folders: Vec::new(),
            ext: ".jpg".into(),
            is_image: true,
            url_hash: "abcd1234".into(),
            data_size: 0,
        }
    }

    fn stat(aweme_id: &str) -> crate::models::AwemeStat {
        crate::models::AwemeStat {
            aweme_id: aweme_id.into(),
            desc: format!("{aweme_id}-stat"),
            create_time: 1_700_000_000,
            mix: String::new(),
            is_album: true,
            digg: 9,
            comment: 8,
            collect: 7,
            share: 6,
            recommend: 5,
            duration: 0,
        }
    }

    /// 图集作品在 tasks 里是每张图一条、在 stats 里只有一条，两者长度不等。
    /// 修复前按下标配对，一条都匹配不上 → groups 为空 → 导出报「没有可导出的作品」。
    #[test]
    fn album_expansion_does_not_drop_every_row() {
        let tasks = vec![
            task("a-1", "a", "张三"),
            task("a-2", "a", "张三"),
            task("a-3", "a", "张三"),
            task("b-1", "b", "李四"),
            task("b-2", "b", "李四"),
        ];
        let stats = vec![stat("a"), stat("b")];
        let groups = group_rows_by_owner(&tasks, &stats);

        assert_eq!(groups.len(), 2, "应按两个作者分两组");
        let total: usize = groups.iter().map(|g| g.rows.len()).sum();
        assert_eq!(total, 2, "每个作品只占一行，被展开的图集要折叠");
        // 互动数据必须来自 stats，不能用兜底行把点赞数写成 0
        assert!(groups.iter().all(|g| g.rows.iter().all(|r| r.digg == 9)));
    }

    /// stats 缺某条时只给那条兜底，不能把别的作品的互动数据套上去。
    #[test]
    fn missing_stat_falls_back_per_row() {
        let tasks = vec![task("a-1", "a", "张三"), task("b-1", "b", "张三")];
        let stats = vec![stat("a")]; // 只有 a 有统计
        let groups = group_rows_by_owner(&tasks, &stats);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].rows.len(), 2, "两条作品都要出现");
        let a = groups[0].rows.iter().find(|r| r.desc.starts_with("a")).expect("a 行");
        let b = groups[0].rows.iter().find(|r| r.desc.starts_with("b")).expect("b 行");
        assert_eq!(a.digg, 9, "有统计的用真实点赞数");
        assert_eq!(b.digg, 0, "没统计的只能是 0，不能借用 a 的");
    }

    /// stats 全空时也要能导出，且每个作品仍只占一行。
    #[test]
    fn empty_stats_still_exports_every_aweme_once() {
        let tasks = vec![task("a-1", "a", "张三"), task("a-2", "a", "张三")];
        let groups = group_rows_by_owner(&tasks, &[]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].rows.len(), 1, "同一 aweme_id 仍只占一行");
    }

    #[test]
    fn media_host_accepts_cdn_and_rejects_pages() {
        assert!(is_media_host(&u("https://v26-weba.douyinvod.com/a.mp4")));
        assert!(is_media_host(&u("https://p3-pc.douyinpic.com/img/x.jpeg")));
        // 中转与页面不是内容本体：交给浏览器会再跳一次或直接渲染 HTML。
        assert!(!is_media_host(&u("https://www.douyin.com/aweme/v1/play/?video_id=1")));
        assert!(!is_media_host(&u("https://www.douyin.com/video/7000000000000000000")));
    }

    #[test]
    fn media_host_covers_third_party_cdn_hops() {
        // play 地址的 302 链会经过第三方 CDN：用户复制出来的链接可能落在这些
        // 域名上，拦掉就会报「不是抖音链接」。
        assert!(is_media_host(&u("https://v5-hl-mly-ov.zjcdn.com/x.mp4")));
        assert!(is_media_host(&u("https://1AAAPDVQ.bdcgslb.com/v5-e.douyinvod.com/x.mp4")));
        assert!(is_media_host(&u("https://v5-e.douyinvod.com/x.mp4")));
        // 只是路径里带域名的外部地址仍然要拒绝。
        assert!(!is_media_host(&u("https://evil.test/x.douyinvod.com/a.mp4")));
        assert!(!is_media_host(&u("https://evil.test/?u=https://v5-e.douyinvod.com")));
    }

    #[test]
    fn allowed_host_covers_pages_and_cdn() {
        // 作品页/主页在中转域名上，直链在 CDN 域名上，两类都要放行：
        // 前端传 `row.url` 时就是 CDN 地址，只认 douyin.com 会把它挡掉。
        assert!(is_douyin_host(&u("https://www.douyin.com/user/x")));
        assert!(is_douyin_host(&u("https://www.douyin.com/aweme/v1/play/?video_id=1")));
        assert!(is_media_host(&u("https://v26-weba.douyinvod.com/a.mp4")));
        assert!(!is_douyin_host(&u("https://v26-weba.douyinvod.com/a.mp4")));
        assert!(!is_douyin_host(&u("https://notdouyin.com/x")));
        assert!(!is_douyin_host(&u("https://douyin.com.evil.test/x")));
        assert!(!is_media_host(&u("https://evil.test/v26-weba.douyinvod.com/a.mp4")));
    }

    #[test]
    fn weba_swap_flips_only_the_first_label() {
        let raw = "https://v26-web.douyinvod.com/abc/def/video/tos/cn/x.mp4?br=579&bt=579";
        let got = swap_to_weba(raw).expect("应能换出 -weba 变体");
        assert_eq!(
            got,
            "https://v26-weba.douyinvod.com/abc/def/video/tos/cn/x.mp4?br=579&bt=579"
        );
    }

    #[test]
    fn weba_swap_keeps_port_and_other_labels() {
        let got = swap_to_weba("https://v11-web.douyinvod.com:8443/p?x=1").expect("应能换");
        assert!(got.starts_with("https://v11-weba.douyinvod.com:8443/"), "got={got}");
    }

    #[test]
    fn weba_swap_rejects_non_matching_hosts() {
        // 已经是 -weba 的不再叠加，普通域名不动，非 http 地址不动。
        assert!(swap_to_weba("https://v26-weba.douyinvod.com/x.mp4").is_none());
        assert!(swap_to_weba("https://www.douyin.com/aweme/v1/play/?video_id=1").is_none());
        assert!(swap_to_weba("not a url").is_none());
        assert!(swap_to_weba("https://localhost/x").is_none());
    }
}
