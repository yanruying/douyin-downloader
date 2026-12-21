use serde::{Deserialize, Serialize};

/// 单个作品行，前端 el-table 直接消费的扁平结构。
/// 抖音原始 JSON 不出 `douyin` 模块。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRow {
    pub id: String,
    pub aweme_id: String,
    /// 所属账号：批量获取多个用户时，必须按作品归属分目录，
    /// 否则所有用户的作品会堆进同一个文件夹。
    #[serde(default)]
    pub owner_nickname: String,
    #[serde(default)]
    pub owner_unique_id: String,
    #[serde(default)]
    pub owner_sec_uid: String,
    pub date: String,
    pub desc: String,
    pub mix: String,
    /// "video" | "image" | "live"
    pub kind: String,
    /// 实际下载地址（CDN 直链，url_list[0]）
    pub url: String,
    /// 导出直链用的简短形态（url_list 里带 video_id/file_id 的那条，
    /// 通常是最后一个）。与 `url` 分开存：下载要 CDN 直链，导出要可复用的 play 链接。
    #[serde(default)]
    pub play_url: String,
    /// 软件内弹窗预览优先使用的地址（视频/实况优先选 H.264 档位，避免无 HEVC 扩展时黑屏；
    /// 实际下载仍走 `url` 的最高码率）。
    #[serde(default)]
    pub preview_url: String,
    /// 大图标视图用的轻量静态封面图地址（来自接口 `video.cover` 或图集首图）。
    #[serde(default)]
    pub cover_url: String,
    /// 实况图的静态封面图 URL（用于合成 Android 通用 Motion Photo 动态图）。
    #[serde(default)]
    pub live_photo_url: String,
    /// 收藏模式下的所属收藏夹名称列表（一条作品可同时属于多个收藏夹）。
    #[serde(default)]
    pub folders: Vec<String>,
    pub ext: String,
    pub is_image: bool,
    pub url_hash: String,
    /// 服务端返回的精确文件字节数（视频/实况图来自 `play_addr.data_size`，图片为 0）。
    /// 用于本地大小复用（免发 HEAD）、同名不同作品碰撞检测及落盘完整性校验。
    #[serde(default)]
    pub data_size: u64,
}

/// 四种取数模式。`Single` 走 aweme/detail，另外三种走列表接口分页。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum FetchMode {
    Single,
    Post,
    Favorite,
    Collect,
}

impl FetchMode {
    pub fn label(self) -> &'static str {
        match self {
            FetchMode::Single => "单作品",
            FetchMode::Post => "主页作品",
            FetchMode::Favorite => "点赞作品",
            FetchMode::Collect => "收藏作品",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            FetchMode::Single => "single",
            FetchMode::Post => "post",
            FetchMode::Favorite => "favorite",
            FetchMode::Collect => "collect",
        }
    }

    pub fn from_slug(s: &str) -> Option<Self> {
        match s {
            "single" => Some(FetchMode::Single),
            "post" => Some(FetchMode::Post),
            "favorite" => Some(FetchMode::Favorite),
            "collect" => Some(FetchMode::Collect),
            _ => None,
        }
    }

    pub fn all() -> [FetchMode; 4] {
        [
            FetchMode::Single,
            FetchMode::Post,
            FetchMode::Favorite,
            FetchMode::Collect,
        ]
    }

    /// 点赞/收藏的目录名要带后缀，避免同一个用户三种列表互相覆盖。
    pub fn folder_suffix(self) -> &'static str {
        match self {
            FetchMode::Favorite => "-like",
            FetchMode::Collect => "-collect",
            _ => "",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectFolder {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserEntry {
    pub username: String,
    /// 只存 sec_uid，链接在需要时拼出来，避免脏 URL 进配置
    #[serde(default)]
    pub sec_uid: String,
}

/// 一个账号的关注列表。
///
/// 以 `account_id` 分组：换账号后看到的必须是那个账号自己关注的人，
/// 混在一起会让人以为列表出了错。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowingGroup {
    /// 对应 `Account.id`
    pub account_id: String,
    /// 抓取时的账号昵称，仅用于界面提示；账号被删掉后仍能显示来源
    #[serde(default)]
    pub account_nickname: String,
    /// 上次更新的时间（本地时间字符串）
    #[serde(default)]
    pub updated_at: String,
    /// 服务端报的关注总数；含隐私不可见的人，仅作提示
    #[serde(default)]
    pub total: i64,
    pub users: Vec<UserEntry>,
}

/// 一个已登录的抖音账号。
///
/// 账号的可用性（cookie 是否还有效）与账号本身一起存，切换账号不重新校验，
/// 避免每次点切换都要发一次请求。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    /// 稳定标识。优先用 sec_uid：同一个账号重复登录只会更新这一条。
    pub id: String,
    pub nickname: String,
    pub unique_id: String,
    pub avatar_url: String,
    pub sec_uid: String,
    pub cookie: String,
    #[serde(default)]
    pub status: CookieStatus,
}

impl Account {
    pub fn from_profile(p: &ProfileInfo, cookie: String, status: CookieStatus) -> Self {
        let id = if !p.sec_uid.is_empty() {
            p.sec_uid.clone()
        } else if !p.unique_id.is_empty() {
            format!("uid:{}", p.unique_id)
        } else {
            // 拿不到任何稳定标识时退化到 cookie 指纹，保证仍能区分不同账号
            format!("cookie:{:x}", fnv1a(&cookie))
        };
        Self {
            id,
            nickname: p.nickname.clone(),
            unique_id: p.unique_id.clone(),
            avatar_url: p.avatar_url.clone(),
            sec_uid: p.sec_uid.clone(),
            cookie,
            status,
        }
    }

    pub fn profile(&self) -> ProfileInfo {
        ProfileInfo {
            nickname: self.nickname.clone(),
            unique_id: self.unique_id.clone(),
            avatar_url: self.avatar_url.clone(),
            sec_uid: self.sec_uid.clone(),
        }
    }

    pub fn usable(&self) -> bool {
        self.status == CookieStatus::Ok && !self.cookie.is_empty()
    }

    /// 侧栏展示名：昵称优先，退到抖音号
    pub fn display(&self) -> String {
        if !self.nickname.is_empty() {
            self.nickname.clone()
        } else if !self.unique_id.is_empty() {
            self.unique_id.clone()
        } else {
            "未命名账号".to_string()
        }
    }
}

fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub path: String,
    /// 当前账号的 cookie。多账号下它是 `accounts[active]` 的镜像，
    /// 保留是为了让旧配置与旧前端继续可用。
    pub cookie: String,
    /// 所有已登录账号。空 + cookie 非空时由 state 迁移出一条。
    #[serde(default)]
    pub accounts: Vec<Account>,
    /// 当前账号的 id（对应 accounts[].id）
    #[serde(default)]
    pub active_account: String,
    pub use_mix_folder: bool,
    pub include_date_in_filename: bool,
    pub auto_select_after_fetch: bool,
    pub add_title_when_export_urls: bool,
    pub threads: u32,
    pub users: Vec<UserEntry>,
    /// 关注列表缓存，按登录账号分别保存。
    ///
    /// 关注列表只能取当前登录账号自己的，各账号之间互不相干；
    /// 存在本地是为了「更新列表」之后能立刻显示，不必每次打开抽屉都请求接口。
    #[serde(default)]
    pub following: Vec<FollowingGroup>,
    /// 登录用户缓存，用于侧栏头像与昵称，避免每次启动都请求接口。
    pub nickname: String,
    pub unique_id: String,
    pub avatar_url: String,
    pub sec_uid: String,
    /// 关闭窗口时最小化到托盘（勾选后不再弹确认框）
    pub close_to_tray: bool,
    /// 实况图保存方式："mp4"（默认，仅保存视频） | "motion_photo"（合成为通用动态图 JPG） | "both"（同时保存 JPG + MP4）
    #[serde(default = "default_live_photo_mode")]
    pub live_photo_mode: String,
    /// 默认启动页："post" | "favorite" | "collect" | "downloaded"
    #[serde(default = "default_start_page")]
    pub default_start_page: String,
    /// 抓取节奏："normal"（默认） | "safe"（保守，适当拉大翻页间隔降低风控）
    #[serde(default = "default_fetch_pace")]
    pub fetch_pace: String,
    /// 下载完成后自动打开保存目录
    #[serde(default)]
    pub open_folder_on_done: bool,
}

fn default_live_photo_mode() -> String {
    "mp4".to_string()
}

fn default_start_page() -> String {
    "post".to_string()
}

fn default_fetch_pace() -> String {
    "normal".to_string()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            path: String::new(),
            cookie: String::new(),
            accounts: Vec::new(),
            active_account: String::new(),
            use_mix_folder: true,
            include_date_in_filename: true,
            auto_select_after_fetch: true,
            add_title_when_export_urls: false,
            threads: 4,
            users: Vec::new(),
            following: Vec::new(),
            nickname: String::new(),
            unique_id: String::new(),
            avatar_url: String::new(),
            sec_uid: String::new(),
            close_to_tray: false,
            live_photo_mode: default_live_photo_mode(),
            default_start_page: default_start_page(),
            fetch_pace: default_fetch_pace(),
            open_folder_on_done: false,
        }
    }
}

/// 一次抓取的元信息，供后续下载目录名与导出使用。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchSummary {
    pub nickname: String,
    pub unique_id: String,
    /// 作品所属账号的 sec_user_id。下载时用它写身份标记文件，
    /// 保证「谁的目录里就该有谁的标记」。
    #[serde(default)]
    pub sec_uid: String,
    pub count: usize,
    /// 真实作品数（按唯一 `aweme_id` 去重，区别于文件行数 `count`）
    #[serde(default)]
    pub work_count: usize,
    pub mode: String,
}

/// 单页增量事件：带上本页解析好的行，前端可以边抓边显示。
/// `mode` 让前端知道该追加到哪个页面。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchPageEvent {
    pub mode: String,
    pub page: u32,
    pub added: u32,
    /// 本页新增作品数（按唯一 `aweme_id` 去重，区别于展开后的图片/视频文件数 `added`）
    #[serde(default)]
    pub added_works: u32,
    /// 累计已解析条数
    pub total: u32,
    pub tasks: Vec<TaskRow>,
}

/// 进度事件按模式区分：每个页面有自己的进度条。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEvent {
    pub mode: String,
    pub completed: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedEvent {
    pub bytes_per_sec: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEvent {
    pub level: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSummary {
    pub mode: String,
    pub ok: u32,
    pub skipped: u32,
    /// 通过同大小复用（移动/改名）完成的条数，包含在 `ok` 中，用于区分真实下载与本地复用。
    #[serde(default)]
    pub reused: u32,
    pub failed: u32,
    pub stopped: bool,
    /// 失败明细：(作品描述, 失败原因)。成功/跳过不记，避免日志刷屏。
    #[serde(default)]
    pub failures: Vec<(String, String)>,
}

/// 单个作品的下载进度快照（供底部下载详情抽屉展示）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadItemProgress {
    pub id: String,
    pub desc: String,
    pub kind: String,
    /// "pending" | "downloading" | "done" | "reused" | "skipped" | "failed" | "stopped"
    pub status: String,
    pub downloaded: u64,
    pub total: u64,
    #[serde(default)]
    pub error: String,
    /// 已落盘（或已跳过/复用）的本地文件路径，供进度抽屉一键定位/预览
    #[serde(default)]
    pub save_path: String,
}

/// 单作品下载进度批量推送事件（按 200ms 节流合并，避免高频 IPC）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadItemsEvent {
    pub mode: String,
    /// true = 新批次开始，前端整体替换；false = 增量按 id 合并更新
    pub reset: bool,
    pub items: Vec<DownloadItemProgress>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CookieStatus {
    Empty,
    Ok,
    Expired,
}

impl Default for CookieStatus {
    fn default() -> Self {
        Self::Empty
    }
}

/// 登录用户信息（昵称 / unique_id / 头像），侧栏头像用。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileInfo {
    pub nickname: String,
    pub unique_id: String,
    pub avatar_url: String,
    /// 自己的 sec_uid：不填链接时用它抓取本人作品
    pub sec_uid: String,
}

/// Excel 导出需要的统计字段。
///
/// 不保留完整 aweme JSON（几十 MB），只抽这 7 个数字/字符串。
/// 单条约 80 字节，435 条约 35KB —— 相对完整 JSON 可以忽略不计。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AwemeStat {
    pub aweme_id: String,
    pub desc: String,
    pub create_time: i64,
    pub mix: String,
    /// 是否图集（决定链接用 /note/ 还是 /video/）
    pub is_album: bool,
    pub digg: i64,
    pub comment: i64,
    pub collect: i64,
    pub share: i64,
    pub recommend: i64,
    /// 视频时长（毫秒）
    pub duration: i64,
}

/// 单个页面的完整状态（每个 mode 一份，互不干扰）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeState {
    pub mode: String,
    pub tasks: Vec<TaskRow>,
    pub summary: FetchSummary,
    pub fetching: bool,
    pub downloading: bool,
    pub progress: ProgressEvent,
    pub last_download: Option<DownloadSummary>,
    pub url: String,
    /// 供 Excel 导出用的精简统计（与 tasks 等长、一一对应）
    #[serde(default)]
    pub stats: Vec<AwemeStat>,
    /// 本次（或最近一次）下载每个作品的进度快照，供底部抽屉展示
    #[serde(default)]
    pub download_items: Vec<DownloadItemProgress>,
}

impl ModeState {
    pub fn new(mode: FetchMode) -> Self {
        Self {
            mode: mode.slug().to_string(),
            progress: ProgressEvent {
                mode: mode.slug().to_string(),
                completed: 0,
                total: 0,
            },
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_slug_roundtrip() {
        for m in FetchMode::all() {
            assert_eq!(FetchMode::from_slug(m.slug()), Some(m));
        }
        assert_eq!(FetchMode::from_slug("bogus"), None);
    }

    #[test]
    fn folder_suffixes_are_distinct() {
        // 三种列表必须各自独立目录，否则同名文件互相覆盖
        let mut s: Vec<&str> = [FetchMode::Post, FetchMode::Favorite, FetchMode::Collect]
            .iter()
            .map(|m| m.folder_suffix())
            .collect();
        let n = s.len();
        s.sort();
        s.dedup();
        assert_eq!(s.len(), n);
    }

    #[test]
    fn mode_state_defaults_to_own_mode() {
        let st = ModeState::new(FetchMode::Favorite);
        assert_eq!(st.mode, "favorite");
        assert_eq!(st.progress.mode, "favorite");
        assert!(st.tasks.is_empty());
        assert!(!st.fetching);
    }
}
