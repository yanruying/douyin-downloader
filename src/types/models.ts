// 与 Rust 侧 serde 结构一一对应的类型定义。
// 改这里必须同步改 src-tauri/src/models.rs。

/** 四种取数模式，与 Rust 的 FetchMode 对应 */
export type FetchMode = 'single' | 'post' | 'favorite' | 'collect'
export type CookieStatus = 'empty' | 'ok' | 'expired'
export type TaskKind = 'video' | 'image' | 'live'

export interface TaskRow {
  id: string
  awemeId: string
  /** 所属作者：批量获取时按它分目录，也用于界面提示 */
  ownerNickname: string
  ownerUniqueId: string
  ownerSecUid: string
  date: string
  desc: string
  mix: string
  kind: TaskKind
  url: string
  /** 可复用的作品页链接（带 video_id/file_id），导出直链用 */
  playUrl: string
  /** 软件内弹窗预览优先使用的地址（优先 H.264，防止无 HEVC 扩展时黑屏） */
  previewUrl?: string
  /** 大图标视图用的轻量静态封面图地址 */
  coverUrl?: string
  /** 实况图对应的静态封面图地址（合成 Motion Photo JPG 用） */
  livePhotoUrl?: string
  /** 收藏模式下的所属收藏夹名称列表 */
  folders?: string[]
  ext: string
  isImage: boolean
  urlHash: string
  dataSize?: number
}

export interface CollectFolder {
  id: string
  name: string
  total: number
}

export interface CollectFoldersEvent {
  mode: string
  map: Record<string, string[]>
}

/**
 * 用户列表条目。
 * 只存昵称与 sec_uid：拼链接的规则是固定的，存整条 URL 反而会随
 * 粘贴内容（带 query、带分享文案）变脏。
 */
export interface UserEntry {
  username: string
  secUid: string
}

/**
 * 一个账号缓存的关注列表（后端 FollowingGroup）。
 * 按 accountId 分开存：换账号后必须看到那个账号自己关注的人。
 */
export interface FollowingGroup {
  accountId: string
  /** 抓取时的账号昵称，账号被删掉后仍能显示来源 */
  accountNickname: string
  /** 上次更新的本地时间，空串表示没更新过 */
  updatedAt: string
  /** 服务端报的关注总数（含隐私不可见的人，仅作提示） */
  total: number
  users: UserEntry[]
}

export interface Settings {
  path: string
  /** 当前账号的 cookie 镜像。前端不再需要它，留着是为了与后端结构对齐。 */
  cookie: string
  useMixFolder: boolean
  includeDateInFilename: boolean
  autoSelectAfterFetch: boolean
  addTitleWhenExportUrls: boolean
  threads: number
  users: UserEntry[]
  /** 各账号关注列表缓存，按 accountId 分组 */
  following: FollowingGroup[]
  nickname: string
  uniqueId: string
  avatarUrl: string
  secUid: string
  closeToTray: boolean
  livePhotoMode?: 'mp4' | 'motion_photo' | 'both' | string
  defaultStartPage?: 'post' | 'favorite' | 'collect' | 'downloaded' | string
  fetchPace?: 'normal' | 'safe' | string
  openFolderOnDone?: boolean
}

export interface StorageStats {
  dbPath: string
  dbBytes: number
  historyCount: number
  checkpointCount: number
}

export interface RefreshAvatarsResult {
  avatars: Record<string, string>
  updated: number
  failed: number
}

export interface FollowingProgressEvent {
  loaded: number
  total: number
}

/**
 * 一个已登录账号（后端 AccountView，**不含 cookie**）。
 * cookie 全程只在 Rust 进程内流转，前端只拿到展示需要的字段。
 */
export interface AccountView {
  id: string
  nickname: string
  uniqueId: string
  avatarUrl: string
  secUid: string
  status: CookieStatus
  active: boolean
}

export interface ProfileInfo {
  nickname: string
  uniqueId: string
  avatarUrl: string
  secUid: string
}

export interface FetchSummary {
  nickname: string
  uniqueId: string
  /** 作品所属账号的 sec_user_id（用于目录身份标记） */
  secUid: string
  count: number
  /** 真实作品数（按唯一 awemeId 去重） */
  workCount?: number
  mode: string
}

export interface ProgressEvent {
  mode: string
  completed: number
  total: number
}

export interface SpeedEvent {
  bytesPerSec: number
}

export interface FetchPageEvent {
  mode: string
  page: number
  added: number
  /** 本页新增作品数（按唯一 awemeId 去重） */
  addedWorks?: number
  total: number
  tasks: TaskRow[]
}

export interface LogEvent {
  level: 'info' | 'warn' | 'error'
  text: string
}

export interface DownloadSummary {
  mode: string
  ok: number
  skipped: number
  reused?: number
  failed: number
  stopped: boolean
  /** 失败明细：[作品描述, 失败原因] */
  failures: [string, string][]
}

export type DownloadItemStatus =
  | 'pending'
  | 'downloading'
  | 'done'
  | 'reused'
  | 'skipped'
  | 'failed'
  | 'stopped'

export interface DownloadItemProgress {
  id: string
  desc: string
  kind: TaskKind
  status: DownloadItemStatus
  downloaded: number
  total: number
  error: string
  savePath?: string
}

export interface DownloadItemsEvent {
  mode: string
  reset: boolean
  items: DownloadItemProgress[]
}

/** 抓取开始后、分页之前推送的用户名 */
export interface FetchingProfile {
  mode: FetchMode
  nickname: string
  uniqueId: string
}

export interface ExportResult {
  path: string
}

export type DownloadedCategory = 'post' | 'like' | 'collect'

export interface DownloadedAuthor {
  name: string
  displayName: string
  category: DownloadedCategory
  count: number
  bytes: number
  path: string
  latestMs: number
  secUid?: string
  avatarUrl?: string
}

export interface DownloadedFile {
  path: string
  relPath: string
  title: string
  fileName: string
  author: string
  authorDisplay: string
  category: DownloadedCategory
  mix: string
  date: string
  kind: TaskKind
  ext: string
  size: number
  modifiedMs: number
}

export interface DownloadedLibrary {
  root: string
  thumbBaseUrl: string
  totalFiles: number
  totalBytes: number
  authors: DownloadedAuthor[]
  files: DownloadedFile[]
}

export interface CookieState {
  status: CookieStatus
  profile: ProfileInfo
  accounts: AccountView[]
}

export interface LoginResult {
  cookie: string
  status: CookieStatus
  profile: ProfileInfo
}

/** Excel 导出用的精简统计（由后端解析 aweme 得到） */
export interface AwemeStat {
  awemeId: string
  desc: string
  createTime: number
  mix: string
  isAlbum: boolean
  digg: number
  comment: number
  collect: number
  share: number
  recommend: number
  duration: number
}

/** 单个页面的完整状态 */
export interface ModeState {
  mode: string
  tasks: TaskRow[]
  summary: FetchSummary
  fetching: boolean
  downloading: boolean
  progress: ProgressEvent
  lastDownload: DownloadSummary | null
  url: string
  stats: AwemeStat[]
  downloadItems: DownloadItemProgress[]
}

export interface InitPayload {
  settings: Settings
  appDir: string
  downloadBase: string
  legacyImported: boolean
  cookieStatus: CookieStatus
  profile: ProfileInfo
  modes: ModeState[]
  accounts: AccountView[]
}

export interface StartAck {
  started: boolean
}

export interface BusyState {
  busy: boolean
  downloading: boolean
  fetching: boolean
}

export interface CloseRequest {
  busy: boolean
  downloading: boolean
}

export interface AppError {
  code: string
  message: string
}

export const KIND_LABEL: Record<TaskKind, string> = {
  video: '视频',
  image: '图片',
  live: '实况',
}

export const MODE_LABEL: Record<FetchMode, string> = {
  single: '单作品',
  post: '主页作品',
  favorite: '点赞作品',
  collect: '收藏作品',
}

/** 每个模式的输入提示 */
export const MODE_HINT: Record<FetchMode, string> = {
  single: '粘贴作品链接（支持 v.douyin.com 短链、/video/、/note/）',
  post: '粘贴主页链接；留空则获取当前账号的主页作品',
  favorite: '粘贴主页链接；留空则获取当前账号点赞的作品',
  collect: '抓取当前账号的收藏作品',
}

/** 该模式是否支持「留空即抓自己」 */
export const MODE_ALLOW_SELF: Record<FetchMode, boolean> = {
  single: false,
  post: true,
  favorite: true,
  collect: true,
}

/**
 * 该模式的链接输入框是否替换为只读提示。
 * 收藏接口只接受本人 sec_uid，填别人的链接必然失败。
 */
export const MODE_INPUT_READONLY: Record<FetchMode, boolean> = {
  single: false,
  post: false,
  favorite: false,
  collect: true,
}

/** 该模式是否展示「用户列表」入口 */
export const MODE_SHOW_USERLIST: Record<FetchMode, boolean> = {
  single: false,
  post: true,
  favorite: true,
  collect: false,
}

/** 获取按钮文案：主页/点赞固定「获取作品」，其余按是否留空变化 */
export const MODE_FETCH_LABEL: Record<FetchMode, string> = {
  single: '获取作品',
  post: '获取作品',
  favorite: '获取作品',
  collect: '获取我的收藏',
}

export function emptyModeState(mode: FetchMode): ModeState {
  return {
    mode,
    tasks: [],
    summary: { nickname: '', uniqueId: '', secUid: '', count: 0, mode },
    fetching: false,
    downloading: false,
    progress: { mode, completed: 0, total: 0 },
    lastDownload: null,
    url: '',
    stats: [],
    downloadItems: [],
  }
}
