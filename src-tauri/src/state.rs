//! 全局状态。所有跨命令共享的东西都在这里，命令层只读不构造。
//!
//! 两个关键设计：
//!
//! 1. **任务与进度都在 Rust 进程内**，不放 Vue 组件。组件卸载/路由切换不影响后端。
//! 2. **每个取数模式各有一份独立状态**（`ModeState`）：主页/点赞/收藏/单作品
//!    四页的列表、进度、运行标志互不干扰，切换页面看到的是各自的列表。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use crate::douyin::DouyinClient;
use crate::models::{Account, CookieStatus, FetchMode, ModeState, ProfileInfo, Settings};

pub struct AppState {
    pub douyin: DouyinClient,
    /// 下载专用 HTTP Client：无全局总超时，改用 connect/read 空闲超时，避免大文件被 12s 接口超时掐断。
    pub download_client: reqwest::Client,
    /// 软件内预览用的本机流式媒体代理（首次预览时懒启动）。
    pub preview_proxy: tokio::sync::OnceCell<crate::net::preview::PreviewProxy>,
    pub settings: RwLock<Settings>,
    /// 嵌入式 SQLite 数据库（历史用户不限条数、关注列表、增量抓取断点）。
    pub db: Option<crate::db::DataDb>,
    pub app_dir: PathBuf,
    /// 每个模式一份状态（唯一数据源，前端表格只是它的投影）
    pub modes: RwLock<HashMap<String, ModeState>>,
    /// 抓取/下载各自的停止标志，按模式分开
    pub fetch_stop: RwLock<HashMap<String, Arc<AtomicBool>>>,
    pub download_stop: RwLock<HashMap<String, Arc<AtomicBool>>>,
    /// 当前账号的快照。与 `settings.accounts` 里 active 那条保持同步，
    /// 但单独放一份是为了让「读头像/昵称」不必clone整个账号列表。
    pub profile: RwLock<ProfileInfo>,
    /// 是否正在加账号（登录窗同一时刻只允许一个，新加账号要串行）
    pub account_login_busy: Arc<AtomicBool>,
    pub login_stop: Arc<AtomicBool>,
    pub following_stop: Arc<AtomicBool>,
    pub speed_stop: Arc<AtomicBool>,
}

impl AppState {
    pub fn new(app_dir: PathBuf) -> Self {
        let mut settings = crate::config::load(&app_dir);
        // 旧配置只有单份 cookie：启动时补一条账号出来，用户升级后不必重登。
        // 迁移后立刻落盘，避免「内存里有一条账号、磁盘上还是旧格式」这种
        // 半迁移状态——那样下次启动会再迁移一遍，且外部读 settings.json 看不到账号。
        if migrate_legacy_account(&mut settings) {
            if let Err(e) = crate::config::save(&app_dir, &settings) {
                eprintln!("迁移旧账号配置失败：{e}");
            }
        }
        // 初始化 SQLite 并无感导入旧 settings.json 里的历史用户与关注列表
        let db = match crate::db::DataDb::open(&app_dir) {
            Ok(d) => {
                if let Err(e) = d.migrate_from_settings_if_needed(&settings) {
                    eprintln!("迁移历史数据到 SQLite 失败：{e}");
                }
                Some(d)
            }
            Err(e) => {
                eprintln!("打开 data.db 失败，将回退到 settings.json：{e}");
                None
            }
        };
        let profile = active_profile(&settings);

        let mut modes = HashMap::new();
        let mut fetch_stop = HashMap::new();
        let mut download_stop = HashMap::new();
        for m in FetchMode::all() {
            let slug = m.slug().to_string();
            modes.insert(slug.clone(), ModeState::new(m));
            fetch_stop.insert(slug.clone(), Arc::new(AtomicBool::new(false)));
            download_stop.insert(slug, Arc::new(AtomicBool::new(false)));
        }

        let douyin = DouyinClient::new().expect("build douyin client");
        douyin.set_safe_pace(settings.fetch_pace == "safe");
        Self {
            douyin,
            download_client: crate::download::download_client().expect("build download client"),
            preview_proxy: tokio::sync::OnceCell::new(),
            settings: RwLock::new(settings),
            db,
            app_dir,
            modes: RwLock::new(modes),
            fetch_stop: RwLock::new(fetch_stop),
            download_stop: RwLock::new(download_stop),
            profile: RwLock::new(profile),
            account_login_busy: Arc::new(AtomicBool::new(false)),
            login_stop: Arc::new(AtomicBool::new(false)),
            following_stop: Arc::new(AtomicBool::new(false)),
            speed_stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn settings_snapshot(&self) -> Settings {
        let mut s = self.settings.read().expect("settings poisoned").clone();
        if let Some(db) = &self.db {
            if let Ok(users) = db.list_history_users() {
                s.users = users;
            }
            if let Ok(following) = db.list_following_groups() {
                s.following = following;
            }
        }
        s
    }

    /// 仅读写 `settings.json` 中的轻量配置（不覆盖 `users`/`following`）。
    pub fn raw_settings_snapshot(&self) -> Settings {
        self.settings.read().expect("settings poisoned").clone()
    }

    pub fn save_settings(&self, s: Settings) -> crate::error::AppResult<()> {
        crate::config::save(&self.app_dir, &s)?;
        self.douyin.set_safe_pace(s.fetch_pace == "safe");
        *self.settings.write().expect("settings poisoned") = s;
        Ok(())
    }

    /// 历史用户列表（来自 SQLite，无数量上限；DB 不可用时退回 settings.json）。
    pub fn history_users(&self) -> Vec<crate::models::UserEntry> {
        if let Some(db) = &self.db {
            if let Ok(list) = db.list_history_users() {
                return list;
            }
        }
        self.raw_settings_snapshot().users
    }

    /// 新增或更新单个历史用户（不设上限）。
    pub fn upsert_history_user(&self, username: &str, sec_uid: &str) -> crate::error::AppResult<()> {
        if let Some(db) = &self.db {
            return db.upsert_history_user(username, sec_uid);
        }
        let mut s = self.raw_settings_snapshot();
        if let Some(u) = s.users.iter_mut().find(|u| u.sec_uid == sec_uid) {
            if !username.is_empty() && u.username != username {
                u.username = username.to_string();
                self.save_settings(s)?;
            }
            return Ok(());
        }
        s.users.push(crate::models::UserEntry {
            username: username.to_string(),
            sec_uid: sec_uid.to_string(),
        });
        self.save_settings(s)
    }

    /// 整体替换历史用户列表（供前端编辑/删除/刷新昵称）。
    pub fn replace_history_users(
        &self,
        users: &[crate::models::UserEntry],
    ) -> crate::error::AppResult<()> {
        if let Some(db) = &self.db {
            return db.replace_history_users(users);
        }
        let mut s = self.raw_settings_snapshot();
        s.users = users.to_vec();
        self.save_settings(s)
    }

    /// 读取增量抓取断点。
    pub fn get_checkpoint(
        &self,
        mode: &str,
        sec_uid: &str,
    ) -> Option<crate::db::FetchCheckpoint> {
        self.db
            .as_ref()
            .and_then(|db| db.get_checkpoint(mode, sec_uid).ok().flatten())
    }

    /// 合并更新增量抓取断点。
    pub fn update_checkpoint(
        &self,
        mode: &str,
        sec_uid: &str,
        latest_create_time: i64,
        new_ids: &[String],
    ) {
        if let Some(db) = &self.db {
            let _ = db.update_checkpoint(mode, sec_uid, latest_create_time, new_ids);
        }
    }

    /// 缓存单个用户的头像与昵称（供「已下载 → 用户列表」展示头像）。
    pub fn cache_user_profile(&self, sec_uid: &str, nickname: &str, avatar_url: &str) {
        if let Some(db) = &self.db {
            let _ = db.upsert_user_profile(sec_uid, nickname, avatar_url);
        }
    }

    /// 批量缓存用户头像（如更新关注列表后）。
    pub fn cache_user_profiles_batch(&self, items: &[(String, String, String)]) {
        if let Some(db) = &self.db {
            let _ = db.upsert_user_profiles_batch(items);
        }
    }

    /// 读取全部已缓存的用户头像映射（`sec_uid -> avatar_url`），并用已登录账号最新头像覆盖。
    pub fn user_avatar_map(&self) -> std::collections::HashMap<String, String> {
        let mut map = self
            .db
            .as_ref()
            .and_then(|db| db.list_user_avatars().ok())
            .unwrap_or_default();
        for a in self.accounts() {
            if !a.sec_uid.is_empty() && !a.avatar_url.is_empty() {
                map.insert(a.sec_uid, a.avatar_url);
            }
        }
        map
    }

    /// 读取全部已缓存的用户昵称映射（`sec_uid -> nickname`），用于「已下载 → 用户列表」仅显示用户名。
    pub fn user_nickname_map(&self) -> std::collections::HashMap<String, String> {
        let mut map = self
            .db
            .as_ref()
            .and_then(|db| db.list_user_nicknames().ok())
            .unwrap_or_default();
        for a in self.accounts() {
            if !a.sec_uid.is_empty() && !a.nickname.is_empty() {
                map.insert(a.sec_uid, a.nickname);
            }
        }
        map
    }

    /// 获取 SQLite 数据库统计信息 `(path, size_bytes, history_count, checkpoint_count)`。
    pub fn storage_stats(&self) -> (String, u64, usize, usize) {
        if let Some(db) = &self.db {
            return db.storage_stats(&self.app_dir);
        }
        let p = self.app_dir.join("data.db");
        (p.to_string_lossy().to_string(), 0, self.history_users().len(), 0)
    }

    /// 清空全部增量抓取断点。
    pub fn clear_checkpoints(&self) -> crate::error::AppResult<usize> {
        if let Some(db) = &self.db {
            return db.clear_checkpoints();
        }
        Ok(0)
    }

    /// 某个账号缓存的关注列表。
    pub fn following_of(&self, account_id: &str) -> crate::models::FollowingGroup {
        if let Some(db) = &self.db {
            if let Ok(g) = db.get_following_group(account_id) {
                return g;
            }
        }
        let s = self.raw_settings_snapshot();
        s.following
            .iter()
            .find(|g| g.account_id == account_id)
            .cloned()
            .unwrap_or_else(|| crate::models::FollowingGroup {
                account_id: account_id.to_string(),
                ..Default::default()
            })
    }

    /// 覆盖某个账号的关注列表缓存。
    ///
    /// 「更新列表」的语义是**以后端返回为准整体替换**，而不是合并：
    /// 用户取消关注的人必须从本地消失，否则批量获取会一直抓到已经取关的号。
    pub fn set_following(
        &self,
        group: crate::models::FollowingGroup,
    ) -> crate::error::AppResult<()> {
        if let Some(db) = &self.db {
            return db.set_following_group(&group);
        }
        let mut s = self.raw_settings_snapshot();
        match s.following.iter_mut().find(|g| g.account_id == group.account_id) {
            Some(slot) => *slot = group,
            None => s.following.push(group),
        }
        self.save_settings(s)
    }

    /// 某个模式的快照。
    pub fn mode(&self, mode: FetchMode) -> ModeState {
        self.modes
            .read()
            .expect("modes poisoned")
            .get(mode.slug())
            .cloned()
            .unwrap_or_else(|| ModeState::new(mode))
    }

    pub fn all_modes(&self) -> Vec<ModeState> {
        let g = self.modes.read().expect("modes poisoned");
        FetchMode::all()
            .iter()
            .filter_map(|m| g.get(m.slug()).cloned())
            .collect()
    }

    /// 修改某模式的状态。
    pub fn with_mode<R>(&self, mode: FetchMode, f: impl FnOnce(&mut ModeState) -> R) -> R {
        let mut g = self.modes.write().expect("modes poisoned");
        let st = g
            .entry(mode.slug().to_string())
            .or_insert_with(|| ModeState::new(mode));
        f(st)
    }

    /// 清空某模式的列表与进度（不动其它模式）。
    pub fn reset_mode(&self, mode: FetchMode) {
        self.with_mode(mode, |st| {
            st.tasks.clear();
            st.summary = Default::default();
            st.progress.mode = mode.slug().to_string();
            st.progress.completed = 0;
            st.progress.total = 0;
            st.fetching = false;
            st.download_items.clear();
        });
        self.fetch_flag(mode).store(false, Ordering::Relaxed);
    }

    pub fn fetch_flag(&self, mode: FetchMode) -> Arc<AtomicBool> {
        self.fetch_stop
            .read()
            .expect("fetch_stop poisoned")
            .get(mode.slug())
            .cloned()
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)))
    }

    pub fn download_flag(&self, mode: FetchMode) -> Arc<AtomicBool> {
        self.download_stop
            .read()
            .expect("download_stop poisoned")
            .get(mode.slug())
            .cloned()
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)))
    }

    /// 是否有任意模式正在抓取或下载（关闭窗口/退出前要检查）。
    pub fn any_busy(&self) -> bool {
        self.modes
            .read()
            .expect("modes poisoned")
            .values()
            .any(|m| m.fetching || m.downloading)
    }

    pub fn downloading_count(&self) -> usize {
        self.modes
            .read()
            .expect("modes poisoned")
            .values()
            .filter(|m| m.downloading)
            .count()
    }

    /// 停止所有模式的任务（退出前调用）。
    pub fn stop_all(&self) {
        for m in FetchMode::all() {
            self.fetch_flag(m).store(true, Ordering::Relaxed);
            self.download_flag(m).store(true, Ordering::Relaxed);
        }
    }

    pub fn profile_snapshot(&self) -> ProfileInfo {
        self.profile.read().expect("profile poisoned").clone()
    }

    /// 缓存登录用户信息到内存与配置。
    ///
    /// 多账号下这份信息同时是该账号在 `accounts` 里的投影：昵称/头像更新后
    /// 侧栏与账号列表必须一致，所以两边一起写。
    pub fn set_profile(&self, p: ProfileInfo) {
        *self.profile.write().expect("profile poisoned") = p.clone();
        let mut s = self.raw_settings_snapshot();
        s.nickname = p.nickname.clone();
        s.unique_id = p.unique_id.clone();
        s.avatar_url = p.avatar_url.clone();
        s.sec_uid = p.sec_uid.clone();
        if let Some(a) = s.accounts.iter_mut().find(|a| a.id == s.active_account) {
            a.nickname = p.nickname;
            a.unique_id = p.unique_id;
            a.avatar_url = p.avatar_url;
            a.sec_uid = p.sec_uid;
        }
        let _ = crate::config::save(&self.app_dir, &s);
        *self.settings.write().expect("settings poisoned") = s;
    }

    pub fn clear_profile(&self) {
        self.set_profile(ProfileInfo::default());
    }

    /// 全部账号（含当前账号），按登录顺序。
    pub fn accounts(&self) -> Vec<Account> {
        self.settings.read().expect("settings poisoned").accounts.clone()
    }

    /// 当前选中账号的 id。
    pub fn active_account_id(&self) -> String {
        self.settings
            .read()
            .expect("settings poisoned")
            .active_account
            .clone()
    }

    /// 当前账号。没登录过任何账号时返回 None。
    pub fn active_account(&self) -> Option<Account> {
        let s = self.settings.read().expect("settings poisoned");
        s.accounts.iter().find(|a| a.id == s.active_account).cloned()
    }

    /// 可用（cookie 有效且非空）的账号集合。多账号抓取按它决定几路并行。
    pub fn usable_accounts(&self) -> Vec<Account> {
        self.settings
            .read()
            .expect("settings poisoned")
            .accounts
            .iter()
            .filter(|a| a.usable())
            .cloned()
            .collect()
    }

    /// 当前账号的 cookie；当前账号不可用时退到第一个可用账号。
    ///
    /// 界面上「当前账号」可能因为过期而失效，但这不代表用户完全没法操作：
    /// 其它账号还能用，就该让它顶上，而不是直接报错说没登录。
    pub fn active_cookie(&self) -> Option<String> {
        let s = self.settings.read().expect("settings poisoned");
        if let Some(a) = s.accounts.iter().find(|a| a.id == s.active_account) {
            if a.usable() {
                return Some(a.cookie.clone());
            }
        }
        s.accounts
            .iter()
            .find(|a| a.usable())
            .map(|a| a.cookie.clone())
    }

    /// 把某个账号设为当前账号，并把 cookie/资料同步成它的。
    pub fn set_active_account(&self, id: &str) -> crate::error::AppResult<()> {
        let mut s = self.raw_settings_snapshot();
        let Some(a) = s.accounts.iter().find(|a| a.id == id).cloned() else {
            return Err(crate::error::AppError::msg("账号不存在"));
        };
        s.active_account = a.id.clone();
        s.cookie = a.cookie.clone();
        s.nickname = a.nickname.clone();
        s.unique_id = a.unique_id.clone();
        s.avatar_url = a.avatar_url.clone();
        s.sec_uid = a.sec_uid.clone();
        crate::config::save(&self.app_dir, &s)?;
        *self.settings.write().expect("settings poisoned") = s;
        *self.profile.write().expect("profile poisoned") = a.profile();
        Ok(())
    }

    /// 插入或更新一个账号（同 id 视为同一账号，登录结果覆盖旧 cookie）。
    /// 新账号自动设为当前账号。
    pub fn upsert_account(&self, account: Account) -> crate::error::AppResult<()> {
        let mut s = self.raw_settings_snapshot();
        match s.accounts.iter_mut().find(|a| a.id == account.id) {
            Some(existing) => *existing = account.clone(),
            None => s.accounts.push(account.clone()),
        }
        s.active_account = account.id.clone();
        s.cookie = account.cookie.clone();
        s.nickname = account.nickname.clone();
        s.unique_id = account.unique_id.clone();
        s.avatar_url = account.avatar_url.clone();
        s.sec_uid = account.sec_uid.clone();
        crate::config::save(&self.app_dir, &s)?;
        *self.settings.write().expect("settings poisoned") = s;
        *self.profile.write().expect("profile poisoned") = account.profile();
        Ok(())
    }

    /// 删掉一个账号。删的若是当前账号，自动切到剩下的第一个。
    pub fn remove_account(&self, id: &str) -> crate::error::AppResult<()> {
        let mut s = self.raw_settings_snapshot();
        let before = s.accounts.len();
        s.accounts.retain(|a| a.id != id);
        if s.accounts.len() == before {
            return Err(crate::error::AppError::msg("账号不存在"));
        }
        let next_profile;
        if s.active_account == id {
            match s.accounts.first().cloned() {
                Some(a) => {
                    s.active_account = a.id.clone();
                    s.cookie = a.cookie.clone();
                    s.nickname = a.nickname.clone();
                    s.unique_id = a.unique_id.clone();
                    s.avatar_url = a.avatar_url.clone();
                    s.sec_uid = a.sec_uid.clone();
                    next_profile = a.profile();
                }
                None => {
                    s.active_account.clear();
                    s.cookie.clear();
                    s.nickname.clear();
                    s.unique_id.clear();
                    s.avatar_url.clear();
                    s.sec_uid.clear();
                    next_profile = ProfileInfo::default();
                }
            }
        } else {
            next_profile = self.profile_snapshot();
        }
        crate::config::save(&self.app_dir, &s)?;
        *self.settings.write().expect("settings poisoned") = s;
        *self.profile.write().expect("profile poisoned") = next_profile;
        Ok(())
    }

    /// 更新已存在账号的资料（不动当前账号选择）。
    /// 用于「cookie 有效但本地没缓存头像」时补拉资料，不该顺手切换账号。
    pub fn upsert_existing_account(&self, account: Account) -> crate::error::AppResult<()> {
        let mut s = self.raw_settings_snapshot();
        let Some(existing) = s.accounts.iter_mut().find(|a| a.id == account.id) else {
            return Err(crate::error::AppError::msg("账号不存在"));
        };
        *existing = account.clone();
        if s.active_account == account.id {
            s.cookie = account.cookie.clone();
            s.nickname = account.nickname.clone();
            s.unique_id = account.unique_id.clone();
            s.avatar_url = account.avatar_url.clone();
            s.sec_uid = account.sec_uid.clone();
            *self.profile.write().expect("profile poisoned") = account.profile();
        }
        crate::config::save(&self.app_dir, &s)?;
        *self.settings.write().expect("settings poisoned") = s;
        Ok(())
    }

    /// 更新某账号的 cookie 状态（定时复查或登录校验后写回）。
    pub fn set_account_status(&self, id: &str, status: CookieStatus) {
        let mut s = self.settings_snapshot();
        let mut changed = false;
        if let Some(a) = s.accounts.iter_mut().find(|a| a.id == id) {
            if a.status != status {
                a.status = status;
                changed = true;
            }
        }
        if !changed {
            return;
        }
        let _ = crate::config::save(&self.app_dir, &s);
        *self.settings.write().expect("settings poisoned") = s;
    }

    /// 按 id 子集取某模式的任务（前端勾选后下载）。
    ///
    /// 直接拿读锁过滤，不先整份克隆：几千条任务时克隆一次的代价
    /// 和「勾选后立刻开始下载」的响应速度直接相关。
    pub fn tasks_by_ids(&self, mode: FetchMode, ids: &[String]) -> Vec<crate::models::TaskRow> {
        let g = self.modes.read().expect("modes poisoned");
        let Some(st) = g.get(mode.slug()) else {
            return Vec::new();
        };
        if ids.is_empty() {
            return st.tasks.clone();
        }
        let set: std::collections::HashSet<&str> = ids.iter().map(|s| s.as_str()).collect();
        st.tasks
            .iter()
            .filter(|t| set.contains(t.id.as_str()))
            .cloned()
            .collect()
    }

    /// 只取某模式的摘要（不含任务列表）。
    ///
    /// 命令层大量需要 summary 而完全不需要 tasks；
    /// 走 `mode()` 会把几千条任务一并克隆，纯属浪费。
    pub fn summary_of(&self, mode: FetchMode) -> crate::models::FetchSummary {
        self.read_mode(mode, |st| st.summary.clone())
            .unwrap_or_default()
    }

    /// 只读访问某模式，闭包内不要做耗时操作（持读锁）。
    pub fn read_mode<R>(&self, mode: FetchMode, f: impl FnOnce(&ModeState) -> R) -> Option<R> {
        let g = self.modes.read().expect("modes poisoned");
        g.get(mode.slug()).map(f)
    }

    /// 任意模式是否正在抓取。
    pub fn any_fetching(&self) -> bool {
        self.modes
            .read()
            .expect("modes poisoned")
            .values()
            .any(|m| m.fetching)
    }
}

/// 旧版配置只有一份 cookie 与一份 profile：启动时补成一条账号记录。
///
/// 只在 `accounts` 为空且 cookie 非空时补，重复启动不会重复插入。
/// 返回是否真的插入了一条（调用方据此决定要不要立刻落盘）。
fn migrate_legacy_account(s: &mut Settings) -> bool {
    if !s.accounts.is_empty() || s.cookie.is_empty() {
        return false;
    }
    let p = ProfileInfo {
        nickname: s.nickname.clone(),
        unique_id: s.unique_id.clone(),
        avatar_url: s.avatar_url.clone(),
        sec_uid: s.sec_uid.clone(),
    };
    let a = Account::from_profile(&p, s.cookie.clone(), CookieStatus::Ok);
    s.active_account = a.id.clone();
    s.accounts.push(a);
    true
}

/// 当前账号的资料快照；账号列表为空时退回 settings 上那份。
fn active_profile(s: &Settings) -> ProfileInfo {
    s.accounts
        .iter()
        .find(|a| a.id == s.active_account)
        .map(|a| a.profile())
        .unwrap_or_else(|| ProfileInfo {
            nickname: s.nickname.clone(),
            unique_id: s.unique_id.clone(),
            avatar_url: s.avatar_url.clone(),
            sec_uid: s.sec_uid.clone(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_with_cookie(cookie: &str) -> Settings {
        let mut s = Settings::default();
        s.cookie = cookie.to_string();
        s.nickname = "示例账号".into();
        s.unique_id = "example_id".into();
        s.sec_uid = "MS4wLjABAAAAself".into();
        s
    }

    #[test]
    fn legacy_cookie_becomes_one_account() {
        let mut s = settings_with_cookie("sessionid=abc");
        migrate_legacy_account(&mut s);
        assert_eq!(s.accounts.len(), 1);
        assert_eq!(s.accounts[0].nickname, "示例账号");
        assert_eq!(s.active_account, s.accounts[0].id);
        // 幂等：再跑一次不会多出一条
        migrate_legacy_account(&mut s);
        assert_eq!(s.accounts.len(), 1);
    }

    #[test]
    fn migration_is_skipped_without_cookie() {
        let mut s = Settings::default();
        migrate_legacy_account(&mut s);
        assert!(s.accounts.is_empty());
        assert!(s.active_account.is_empty());
    }

    #[test]
    fn account_id_prefers_sec_uid_then_unique_id_then_cookie() {
        let p = ProfileInfo {
            nickname: "n".into(),
            unique_id: "u".into(),
            avatar_url: String::new(),
            sec_uid: "MS4wself".into(),
        };
        assert_eq!(Account::from_profile(&p, "c".into(), CookieStatus::Ok).id, "MS4wself");

        let p2 = ProfileInfo {
            sec_uid: String::new(),
            ..p.clone()
        };
        assert_eq!(Account::from_profile(&p2, "c".into(), CookieStatus::Ok).id, "uid:u");

        let p3 = ProfileInfo {
            unique_id: String::new(),
            ..p2
        };
        let a = Account::from_profile(&p3, "c".into(), CookieStatus::Ok);
        assert!(a.id.starts_with("cookie:"));
    }

    #[test]
    fn usable_requires_ok_status_and_cookie() {
        let mut a = Account::from_profile(&ProfileInfo::default(), "c".into(), CookieStatus::Ok);
        assert!(a.usable());
        a.status = CookieStatus::Expired;
        assert!(!a.usable());
        a.status = CookieStatus::Ok;
        a.cookie.clear();
        assert!(!a.usable());
    }

    /// 用临时目录起一个真实 AppState，验证账号列表的读写行为。
    fn temp_state(tag: &str) -> AppState {
        let dir = std::env::temp_dir().join(format!("dy-state-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        AppState::new(dir)
    }

    fn account(id: &str, nick: &str, cookie: &str) -> Account {
        Account {
            id: id.into(),
            nickname: nick.into(),
            unique_id: format!("{id}_uid"),
            avatar_url: String::new(),
            sec_uid: id.into(),
            cookie: cookie.into(),
            status: CookieStatus::Ok,
        }
    }

    #[test]
    fn active_cookie_falls_back_to_another_usable_account() {
        let st = temp_state("fallback");
        st.upsert_account(account("a1", "甲", "sessionid=1")).unwrap();
        st.upsert_account(account("a2", "乙", "sessionid=2")).unwrap();
        // 当前是 a2
        assert_eq!(st.active_cookie().as_deref(), Some("sessionid=2"));

        // a2 过期后应该退到 a1，而不是报「请先登录」
        st.set_account_status("a2", CookieStatus::Expired);
        assert_eq!(st.active_cookie().as_deref(), Some("sessionid=1"));

        // 全过期时才是 None
        st.set_account_status("a1", CookieStatus::Expired);
        assert_eq!(st.active_cookie(), None);
    }

    #[test]
    fn removing_active_account_switches_to_the_next_one() {
        let st = temp_state("remove");
        st.upsert_account(account("a1", "甲", "sessionid=1")).unwrap();
        st.upsert_account(account("a2", "乙", "sessionid=2")).unwrap();
        assert_eq!(st.active_account_id(), "a2");

        st.remove_account("a2").unwrap();
        assert_eq!(st.active_account_id(), "a1");
        assert_eq!(st.profile_snapshot().nickname, "甲");

        // 删掉最后一个，资料与 cookie 都要清干净
        st.remove_account("a1").unwrap();
        assert!(st.accounts().is_empty());
        assert_eq!(st.active_cookie(), None);
        assert!(st.profile_snapshot().nickname.is_empty());
    }

    #[test]
    fn upsert_existing_account_keeps_the_current_selection() {
        let st = temp_state("upsert");
        st.upsert_account(account("a1", "甲", "sessionid=1")).unwrap();
        st.upsert_account(account("a2", "乙", "sessionid=2")).unwrap();

        // 补拉 a1 的头像不应把当前账号改成 a1
        let mut a1 = account("a1", "甲", "sessionid=1");
        a1.avatar_url = "https://example.test/a1.jpg".into();
        st.upsert_existing_account(a1).unwrap();

        assert_eq!(st.active_account_id(), "a2");
        let a1_now = st.accounts().into_iter().find(|a| a.id == "a1").unwrap();
        assert_eq!(a1_now.avatar_url, "https://example.test/a1.jpg");
    }
}
