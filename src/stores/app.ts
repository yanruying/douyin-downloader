// 全局状态。
//
// 两条铁律：
//   1. 页面切换不能丢任务 —— 列表/进度以**后端**为准，前端只是投影。
//   2. 每个取数模式各有一份独立状态 —— 主页/点赞/收藏/单作品互不影响。

import { computed, ref } from 'vue'
import type {
  AccountView,
  CookieStatus,
  DownloadItemsEvent,
  DownloadSummary,
  FetchMode,
  ModeState,
  ProfileInfo,
  Settings,
  TaskRow,
  UserEntry,
} from '@/types/models'
import { emptyModeState } from '@/types/models'

// ---------- 每个模式的状态 ----------
export const modes = ref<Record<FetchMode, ModeState>>({
  single: emptyModeState('single'),
  post: emptyModeState('post'),
  favorite: emptyModeState('favorite'),
  collect: emptyModeState('collect'),
})

export function modeState(m: FetchMode): ModeState {
  return modes.value[m]
}

/** 把后端快照合并进来（保留前端正在用的字段时不覆盖运行标志以外的输入） */
export function applyRuntime(list: ModeState[]) {
  for (const st of list) {
    const m = st.mode as FetchMode
    if (modes.value[m]) {
      modes.value[m] = {
        ...modes.value[m],
        ...st,
        downloadItems: st.downloadItems ?? modes.value[m].downloadItems ?? [],
      }
      resetIdCache(m)
      resetDownloadItemIdx(m)
    }
  }
}

export function patchMode(m: FetchMode, patch: Partial<ModeState>) {
  modes.value[m] = { ...modes.value[m], ...patch }
}

/**
 * 增量追加某模式的作品（按 id 去重，保持到达顺序）。
 *
 * 去重集合按模式缓存，不要每页重建——抓几千条时
 * `new Set(tasks.map(...))` 是 O(n²)，会让界面在最后几页直接卡住。
 */
const idCache: Partial<Record<FetchMode, Set<string>>> = {}

function idsOf(m: FetchMode): Set<string> {
  let s = idCache[m]
  if (!s) {
    s = new Set(modes.value[m].tasks.map((t) => t.id))
    idCache[m] = s
  }
  return s
}

/** 列表被整体替换（抓取开始 / 清空 / 恢复快照）后必须重置缓存 */
export function resetIdCache(m: FetchMode) {
  idCache[m] = undefined
}

export function appendTasks(m: FetchMode, rows: TaskRow[]) {
  const cur = modes.value[m]
  if (!rows.length) return
  const known = idsOf(m)
  const fresh: TaskRow[] = []
  for (const t of rows) {
    if (known.has(t.id)) continue
    known.add(t.id)
    fresh.push(t)
  }
  if (fresh.length) {
    // 原地 push：Vue 3 的响应式数组能精确追踪追加，
    // 换成 `{...cur, tasks: concat(...)}` 会让表格整表重渲染。
    cur.tasks.push(...fresh)
  }
}

/** 批量回填「全部收藏」模式下每个作品所属的收藏夹名称 */
export function applyCollectFolders(m: FetchMode, map: Record<string, string[]>) {
  const cur = modes.value[m]
  if (!cur || !cur.tasks.length) return
  for (const t of cur.tasks) {
    const fs = map[t.awemeId]
    if (fs && fs.length) {
      t.folders = fs.slice()
    }
  }
}

// ---------- 全局（跨页面共享） ----------
export const globalSpeed = ref(0)
export const cookieStatus = ref<CookieStatus>('empty')
export const profile = ref<ProfileInfo>({
  nickname: '',
  uniqueId: '',
  avatarUrl: '',
  secUid: '',
})
export const settings = ref<Settings | null>(null)
export const appDir = ref('')
export const downloadBase = ref('')

/**
 * 已登录账号列表（后端是唯一权威）。
 *
 * 每一项都不带 cookie：cookie 只在 Rust 进程内流转，
 * 前端只负责展示头像、昵称与状态。
 */
export const accounts = ref<AccountView[]>([])

export function applyAccounts(list: AccountView[]) {
  accounts.value = list
}

export const activeAccount = computed<AccountView | null>(
  () => accounts.value.find((a) => a.active) ?? null,
)

/**
 * 当前账号的关注列表缓存。
 *
 * 后端按 accountId 分开存，这里只投影当前账号那一份：
 * 切账号时缓存自然跟着变，不需要额外请求。
 */
export const followingUsers = computed<UserEntry[]>(() => {
  const id = activeAccount.value?.id
  if (!id) return []
  const g = settings.value?.following?.find((x) => x.accountId === id)
  return g?.users ?? []
})

/** 关注列表最近一次更新时间，空串表示没更新过 */
export const followingUpdatedAt = computed<string>(() => {
  const id = activeAccount.value?.id
  if (!id) return ''
  return settings.value?.following?.find((x) => x.accountId === id)?.updatedAt ?? ''
})

/** 登录且没有可用账号时，抓取会失败；界面据此给提示 */
export const usableAccountCount = computed(
  () => accounts.value.filter((a) => a.status === 'ok').length,
)

/** 任一页面在下载 → 用来禁路由切换与获取按钮 */
export const anyDownloading = computed(() =>
  Object.values(modes.value).some((m) => m.downloading),
)
export const anyFetching = computed(() =>
  Object.values(modes.value).some((m) => m.fetching),
)
export const downloadingMode = computed<FetchMode | null>(() => {
  const found = Object.entries(modes.value).find(([, m]) => m.downloading)
  return found ? (found[0] as FetchMode) : null
})

export const speedText = computed(() => {
  const v = globalSpeed.value
  if (v < 1024) return `${v} B/s`
  if (v < 1024 * 1024) return `${(v / 1024).toFixed(1)} KB/s`
  return `${(v / 1024 / 1024).toFixed(2)} MB/s`
})

/**
 * 是否有可用账号。
 *
 * 判据是「账号列表里有一条状态为 ok」，不是「当前那条的头像非空」：
 * 多账号下当前账号可能刚好过期，但其它账号还能用，侧栏不该退回登录按钮。
 */
export const isLoggedIn = computed(() =>
  accounts.value.some((a) => a.status === 'ok'),
)

export const displayName = computed(
  () => activeAccount.value?.nickname || profile.value.nickname,
)

/** 单作品下载进度的 id -> 下标索引，避免大批次增量更新退化为 O(n²) */
const downloadItemIdx: Partial<Record<FetchMode, Map<string, number>>> = {}

function resetDownloadItemIdx(m: FetchMode) {
  downloadItemIdx[m] = undefined
}

function itemIndexOf(m: FetchMode): Map<string, number> {
  let map = downloadItemIdx[m]
  if (!map) {
    map = new Map<string, number>()
    const list = modes.value[m].downloadItems
    for (let i = 0; i < list.length; i++) {
      map.set(list[i].id, i)
    }
    downloadItemIdx[m] = map
  }
  return map
}

export function applyDownloadItems(ev: DownloadItemsEvent) {
  const m = (ev.mode || 'post') as FetchMode
  const cur = modes.value[m]
  if (!cur) return
  if (ev.reset) {
    cur.downloadItems = ev.items.slice()
    resetDownloadItemIdx(m)
    return
  }
  if (!ev.items.length) return
  const map = itemIndexOf(m)
  for (const item of ev.items) {
    const idx = map.get(item.id)
    if (idx !== undefined && cur.downloadItems[idx]) {
      cur.downloadItems[idx] = item
    } else {
      map.set(item.id, cur.downloadItems.length)
      cur.downloadItems.push(item)
    }
  }
}

export function resetMode(m: FetchMode) {
  const url = modes.value[m].url
  modes.value[m] = { ...emptyModeState(m), url }
  resetIdCache(m)
  resetDownloadItemIdx(m)
}

export function progressPercent(st: ModeState): number {
  const { completed, total } = st.progress
  if (total <= 0) return 0
  return Math.min(100, Math.max(0, Math.round((completed / total) * 100)))
}

export function progressLabel(st: ModeState): string {
  const { completed, total } = st.progress
  const d: DownloadSummary | null = st.lastDownload
  if (st.downloading) {
    return `${completed} / ${total} (${progressPercent(st)}%)`
  }
  if (!d) return `${completed} / ${total}`
  const parts = [d.reused ? `成功 ${d.ok}（复用 ${d.reused}）` : `成功 ${d.ok}`]
  if (d.skipped) parts.push(`跳过 ${d.skipped}`)
  if (d.failed) parts.push(`失败 ${d.failed}`)
  return (d.stopped ? '已停止 · ' : '已完成 · ') + parts.join(' · ')
}

/** 该页面是否应显示底部进度条：正在下载、刚下完或有下载明细时 */
export function showProgress(st: ModeState): boolean {
  return (
    st.downloading ||
    (st.progress.total > 0 && !!st.lastDownload) ||
    (!!st.lastDownload && st.downloadItems.length > 0)
  )
}
