// invoke 薄封装：一个命令一个函数，不做业务判断。

import { invoke } from '@tauri-apps/api/core'
import type {
  AccountView,
  AppError,
  CollectFolder,
  ProfileInfo,
  BusyState,
  CookieState,
  DownloadedLibrary,
  DownloadSummary,
  ExportResult,
  FetchMode,
  FollowingGroup,
  InitPayload,
  LoginResult,
  ModeState,
  RefreshAvatarsResult,
  Settings,
  StartAck,
  StorageStats,
  TaskRow,
} from '@/types/models'

export class IpcError extends Error {
  code: string
  constructor(e: unknown) {
    const err = e as Partial<AppError>
    super(err?.message ?? String(e))
    this.code = err?.code ?? 'UNKNOWN'
    this.name = 'IpcError'
  }
}

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(cmd, args)
  } catch (e) {
    throw new IpcError(e)
  }
}

export const api = {
  initApp: () => call<InitPayload>('init_app'),

  getSettings: () => call<Settings>('get_settings'),
  saveSettings: (settings: Settings) => call<void>('save_settings', { settings }),

  openLogin: () => call<void>('open_login'),
  waitLogin: () => call<LoginResult | null>('wait_login'),
  cancelLogin: () => call<void>('cancel_login'),
  checkCookie: () => call<CookieState>('check_cookie'),
  setCookie: (cookie: string) => call<CookieState>('set_cookie', { cookie }),
  logout: () => call<void>('logout'),
  listAccounts: () => call<AccountView[]>('list_accounts'),
  switchAccount: (id: string) => call<AccountView[]>('switch_account', { id }),
  removeAccount: (id: string) => call<AccountView[]>('remove_account', { id }),
  lookupProfile: (secUid: string) => call<ProfileInfo>('lookup_profile', { secUid }),

  /** 读当前账号缓存的关注列表 */
  getFollowing: () => call<FollowingGroup>('get_following'),
  /** 抓当前账号自己的关注列表（默认完整刷新；incremental=true 时快速增量同步） */
  refreshFollowing: (incremental = false) =>
    call<FollowingGroup>('refresh_following', { incremental }),
  /** 停止正在进行的关注列表更新 */
  stopFollowing: () => call<void>('stop_following'),
  /** 读取 SQLite 存储统计 */
  getStorageStats: () => call<StorageStats>('get_storage_stats'),
  /** 清理全部增量抓取断点 */
  clearCheckpoints: () => call<number>('clear_checkpoints'),
  /** 读取当前登录账号创建的收藏夹列表 */
  listCollectFolders: () => call<CollectFolder[]>('list_collect_folders'),

  startFetch: (
    url: string,
    mode: FetchMode,
    opts?: { onlyUpdates?: boolean; collectsId?: string; collectsName?: string },
  ) =>
    call<StartAck>('start_fetch', {
      req: {
        url,
        mode,
        onlyUpdates: !!opts?.onlyUpdates,
        collectsId: opts?.collectsId ?? '',
        collectsName: opts?.collectsName ?? '',
      },
    }),
  batchFetch: (urls: string[], mode: FetchMode, remember = true, onlyUpdates = false) =>
    call<StartAck>('batch_fetch', { req: { urls, mode, remember, onlyUpdates } }),
  stopFetch: (mode: FetchMode) => call<void>('stop_fetch', { mode }),

  startDownload: (mode: FetchMode, ids: string[]) =>
    call<BusyState>('start_download', { req: { mode, ids } }),
  stopDownload: (mode: FetchMode) => call<void>('stop_download', { mode }),

  queryBusy: () => call<BusyState>('query_busy'),
  stopAll: () => call<void>('stop_all'),

  getRuntime: () => call<ModeState[]>('get_runtime'),
  getTasks: (mode: FetchMode) => call<TaskRow[]>('get_tasks', { mode }),
  clearTasks: (mode: FetchMode) => call<void>('clear_tasks', { mode }),

  exportUrls: (mode: FetchMode) => call<ExportResult>('export_urls', { mode }),
  exportExcel: (mode: FetchMode) => call<ExportResult>('export_excel', { mode }),

  appVersion: () => call<string>('app_version'),
  downloadBase: () => call<string>('download_base'),
  openDownloadRoot: () => call<void>('open_download_root'),
  revealPath: (path: string) => call<void>('reveal_path', { path }),
  openPath: (path: string) => call<void>('open_path', { path }),
  /** 用系统浏览器打开抖音链接（会校验域名） */
  openExternal: (url: string, probe = false, fallback = '') =>
    call<void>('open_external', { url, probe, fallback: fallback || null }),
  /** 为软件内弹窗预览生成本机流式代理 URL（自动补 Referer 并透传 Range） */
  previewMediaUrl: (url: string) => call<string>('preview_media_url', { url }),
  /** 扫描下载目录内的全部已下载作品 */
  listDownloaded: () => call<DownloadedLibrary>('list_downloaded'),
  /** 批量刷新用户头像与昵称缓存 */
  refreshUserAvatars: (secUids: string[]) =>
    call<RefreshAvatarsResult>('refresh_user_avatars', { secUids }),
  /** 为本地已下载文件生成本机流式预览 URL */
  previewLocalFile: (path: string) => call<string>('preview_local_file', { path }),
  /** 安全删除下载目录内选中的本地文件 */
  deleteDownloadedFiles: (paths: string[]) =>
    call<number>('delete_downloaded_files', { paths }),
}

export type { DownloadSummary }
