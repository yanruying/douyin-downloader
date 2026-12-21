<script setup lang="ts">
// 已下载作品管理页：扫描保存位置内的全部已下载媒体。
//
// 布局与性能设计：
// - 第一行标题栏：页面标题 + 动态数量/体积统计（左侧），删除/刷新/打开目录（右侧）
// - 第二行固定筛选栏：搜索框、类型筛选、排序靠左固定，全选与列表/大图标视图切换靠右固定
// - 左侧作者目录树：按作者（含主页 / 点赞 / 收藏标记）聚合统计，点击即时筛选，悬停直达文件夹
// - 右侧「列表」与「大图标」采用懒挂载 + v-show 瞬时切换与独立分页上限，
//   大图标封面直连后端 Windows Shell 原生缩略图 HTTP 缓存接口（支持 H.264/H.265 与图片），
//   并内置完整 Windows 风格 Shift/Ctrl 多选与右键菜单。

import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { ElMessage, ElMessageBox } from 'element-plus'
import { api } from '@/api/ipc'
import { patchMode, resetMode } from '@/stores/app'
import type { DownloadedAuthor, DownloadedFile, DownloadedLibrary, FetchMode, TaskKind } from '@/types/models'
import { KIND_LABEL } from '@/types/models'
import { formatBytes } from '@/utils/downloadQueue'
import { computeMarqueeBox, type Bounds, type RectBox } from '@/utils/filter'
import { inTextScope } from '@/utils/contextmenu'
import { matchesQuery } from '@/utils/pinyin'
import { applyCheckboxClick, applyRowClick } from '@/utils/selection'
import PreviewDialog, { type PreviewEntry } from '@/components/PreviewDialog.vue'
import DownloadedContextMenu from '@/components/DownloadedContextMenu.vue'

type KindFilter = 'all' | TaskKind
type SortKey = 'newest' | 'size' | 'name'
type ViewMode = 'list' | 'grid'

const VIEW_MODE_KEY = 'dy.downloaded.viewMode'
const AUTHOR_COLLAPSED_KEY = 'dy.downloaded.authorCollapsed'
const LIST_STEP = 60
const GRID_STEP = 36

function loadSavedViewMode(): ViewMode {
  try {
    return localStorage.getItem(VIEW_MODE_KEY) === 'grid' ? 'grid' : 'list'
  } catch {
    return 'list'
  }
}

function loadAuthorCollapsed(): boolean {
  try {
    return localStorage.getItem(AUTHOR_COLLAPSED_KEY) === '1'
  } catch {
    return false
  }
}

const initialMode = loadSavedViewMode()

const router = useRouter()
const loading = ref(false)
const deleting = ref(false)
const updatingAvatars = ref(false)
const library = ref<DownloadedLibrary | null>(null)
const selectedAuthor = ref<string>('__all__')
const authorSearch = ref('')
const checkedAuthors = ref<Set<string>>(new Set())
const highlightedLikeNames = ref<Set<string>>(new Set())
let highlightTimer = 0
let lastAuthorCheckIdx: number | null = null
const authorListRef = ref<HTMLElement>()
const authorCollapsed = ref<boolean>(loadAuthorCollapsed())

// 用户列表右键菜单状态
const userCtxVisible = ref(false)
const userCtxX = ref(0)
const userCtxY = ref(0)
const userCtxTarget = ref<DownloadedAuthor | null>(null)
const searchQuery = ref('')
const kindFilter = ref<KindFilter>('all')
const sortBy = ref<SortKey>('newest')
const viewMode = ref<ViewMode>(initialMode)

// 懒挂载标记：首次进入哪种视图只挂载哪一种，切换后再用 v-show 毫秒级显隐，避免销毁重建 el-table 导致卡顿
const listMounted = ref(initialMode === 'list')
const gridMounted = ref(initialMode === 'grid')

const selected = ref<Set<string>>(new Set())
let anchorIndex: number | null = null
let checkboxShiftDown = false

const listLimit = ref(LIST_STEP)
const gridLimit = ref(GRID_STEP)

const tableRef = ref<{ doLayout?: () => void }>()
const tableWrapRef = ref<HTMLElement>()
const gridWrapRef = ref<HTMLElement>()
const gridScrollRef = ref<HTMLElement>()
let boundTableScroll: HTMLElement | null = null

// ---------------- 鼠标框选（列表与大图标双模式，带可视选框与边缘自动滚动） ----------------
const DRAG_THRESHOLD = 4
const AUTO_SCROLL_EDGE = 28
const AUTO_SCROLL_SPEED = 14

const dragging = ref(false)
const didDrag = ref(false)
const dragMode = ref<ViewMode>('list')
const marqueeBox = ref<RectBox | null>(null)

let startClientX = 0
let startClientY = 0
let startContentY = 0
let lastClientX = 0
let lastClientY = 0
let lastDragEndAt = 0
let autoScrollRaf = 0
let dragBase = new Set<string>()
let downHitIdx = -1
let downCtrl = false
let downShift = false

const previewVisible = ref(false)
const previewIndex = ref(0)

// 缩略图 / 用户头像加载失败标记
const thumbBroken = ref<Record<string, boolean>>({})
const avatarBroken = ref<Record<string, boolean>>({})

const AVATAR_COLORS = ['#409eff', '#67c23a', '#e6a23c', '#f56c6c', '#909399', '#7b61ff']
function avatarColor(name: string): string {
  let h = 0
  for (let i = 0; i < name.length; i++) h = (h * 31 + name.charCodeAt(i)) >>> 0
  return AVATAR_COLORS[h % AVATAR_COLORS.length]
}

// 右键菜单状态
const ctxVisible = ref(false)
const ctxX = ref(0)
const ctxY = ref(0)
const ctxRow = ref<DownloadedFile | null>(null)

const CATEGORY_LABEL: Record<string, string> = {
  like: '点赞',
  collect: '收藏',
}

const visibleAuthors = computed<DownloadedAuthor[]>(() => {
  const all = library.value?.authors ?? []
  const q = authorSearch.value.trim()
  if (!q) return all
  return all.filter((a) => matchesQuery(a.displayName, q) || matchesQuery(a.name, q))
})

const checkedAuthorList = computed<DownloadedAuthor[]>(() =>
  (library.value?.authors ?? []).filter((a) => checkedAuthors.value.has(a.name)),
)

const allAuthorsChecked = computed(() => {
  const n = visibleAuthors.value.length
  if (!n) return false
  return visibleAuthors.value.every((a) => checkedAuthors.value.has(a.name))
})

const someAuthorsChecked = computed(
  () => !allAuthorsChecked.value && visibleAuthors.value.some((a) => checkedAuthors.value.has(a.name)),
)

const hasLikeAndPostConflict = computed(() => {
  const cats = new Set<string>()
  for (const a of checkedAuthorList.value) {
    cats.add(a.category || 'post')
  }
  return cats.size > 1
})

function toggleAllAuthors() {
  const next = new Set(checkedAuthors.value)
  if (allAuthorsChecked.value) {
    for (const a of visibleAuthors.value) next.delete(a.name)
  } else {
    for (const a of visibleAuthors.value) next.add(a.name)
  }
  checkedAuthors.value = next
}

function onAuthorCheckClick(a: DownloadedAuthor, idx: number, e: MouseEvent) {
  const ids = visibleAuthors.value.map((x) => x.name)
  const nextChecked = !checkedAuthors.value.has(a.name)
  const res = applyCheckboxClick(ids, checkedAuthors.value, lastAuthorCheckIdx, idx, nextChecked, e.shiftKey)
  lastAuthorCheckIdx = res.anchor
  checkedAuthors.value = res.selected
}

function triggerCategoryConflictHighlight(targets: DownloadedAuthor[], msg: string) {
  const special = targets.filter((a) => a.category === 'like' || a.category === 'collect')
  const highlightTargets = special.length ? special : targets
  const names = new Set(highlightTargets.map((a) => a.name))
  highlightedLikeNames.value = names
  if (highlightTimer) window.clearTimeout(highlightTimer)
  highlightTimer = window.setTimeout(() => {
    highlightedLikeNames.value = new Set()
  }, 2600)
  ElMessage.warning(msg)
  void nextTick(() => {
    const first = highlightTargets[0]
    if (!first || !authorListRef.value) return
    const els = authorListRef.value.querySelectorAll<HTMLElement>('[data-author-name]')
    for (const el of els) {
      if (el.dataset.authorName === first.name) {
        el.scrollIntoView({ behavior: 'smooth', block: 'center' })
        break
      }
    }
  })
}

async function runUpdateAvatars(targets: DownloadedAuthor[]) {
  const secUids = [...new Set(targets.map((a) => a.secUid || '').filter(Boolean))]
  const missing = targets.filter((a) => !a.secUid).length
  if (!secUids.length) {
    ElMessage.warning('所选用户缺少身份标记（.sec_uid_*），无法更新头像')
    return
  }
  updatingAvatars.value = true
  try {
    const res = await api.refreshUserAvatars(secUids)
    if (library.value) {
      for (const a of library.value.authors) {
        if (a.secUid && res.avatars[a.secUid]) {
          a.avatarUrl = res.avatars[a.secUid]
          delete avatarBroken.value[a.name]
        }
      }
    }
    const parts = [`已更新 ${res.updated} 个头像`]
    if (res.failed) parts.push(`${res.failed} 个失败`)
    if (missing) parts.push(`${missing} 个无标记跳过`)
    ElMessage.success(parts.join('，'))
  } catch (e) {
    ElMessage.error((e as Error).message || '更新头像失败')
  } finally {
    updatingAvatars.value = false
  }
}

async function runUpdateWorks(targets: DownloadedAuthor[]) {
  if (!targets.length) return
  const hasLike = targets.some((a) => a.category === 'like')
  const hasPost = targets.some((a) => a.category === 'post')
  const hasCollect = targets.some((a) => a.category === 'collect')

  if (hasPost && (hasLike || hasCollect)) {
    const bad: string[] = []
    if (hasLike) bad.push('点赞作品')
    if (hasCollect) bad.push('收藏作品')
    triggerCategoryConflictHighlight(targets, `请取消勾选${bad.join('、')}用户`)
    return
  }
  if (hasLike && hasCollect) {
    triggerCategoryConflictHighlight(targets, '点赞作品与收藏作品不能同时更新，请分开勾选')
    return
  }

  const withSec = targets.filter((a) => !!a.secUid)
  if (!withSec.length) {
    ElMessage.warning('所选用户缺少身份标记（.sec_uid_*），无法更新作品')
    return
  }

  const mode: FetchMode = hasLike ? 'favorite' : hasCollect ? 'collect' : 'post'
  const urls = withSec.map((a) => `https://www.douyin.com/user/${a.secUid}`)
  try {
    await api.batchFetch(urls, mode, true, true)
    resetMode(mode)
    patchMode(mode, { fetching: true })
    ElMessage.success(`已开始按顺序更新 ${urls.length} 个用户的作品（仅获取更新）`)
    await router.push({ path: '/', query: { mode, onlyUpdates: '1' } })
  } catch (e) {
    ElMessage.error((e as Error).message || '启动更新作品失败')
  }
}

function openUserContextMenu(e: MouseEvent, a: DownloadedAuthor) {
  e.preventDefault()
  e.stopPropagation()
  userCtxTarget.value = a
  const menuW = 148
  const menuH = 114
  userCtxX.value = Math.min(e.clientX, window.innerWidth - menuW - 4)
  userCtxY.value = Math.min(e.clientY, window.innerHeight - menuH - 4)
  userCtxVisible.value = true
}

function closeUserCtx() {
  userCtxVisible.value = false
}

function userMenuTargets(): DownloadedAuthor[] {
  const t = userCtxTarget.value
  if (!t) return []
  if (checkedAuthors.value.has(t.name) && checkedAuthors.value.size > 1) {
    return checkedAuthorList.value
  }
  return [t]
}

const userMenuConflict = computed(() => {
  const ts = userMenuTargets()
  const cats = new Set<string>()
  for (const a of ts) cats.add(a.category || 'post')
  return cats.size > 1
})

function onUserCtxAction(act: 'avatar' | 'works' | 'open') {
  const target = userCtxTarget.value
  const targets = userMenuTargets()
  closeUserCtx()
  if (!target) return
  if (act === 'open') openAuthorDir(target.path)
  else if (act === 'avatar') void runUpdateAvatars(targets)
  else void runUpdateWorks(targets)
}

const selectedAuthorLabel = computed(() => {
  if (selectedAuthor.value === '__all__') return '全部作品'
  return (
    library.value?.authors.find((a) => a.name === selectedAuthor.value)?.displayName ||
    selectedAuthor.value
  )
})

function toggleAuthorPane() {
  authorCollapsed.value = !authorCollapsed.value
  try {
    localStorage.setItem(AUTHOR_COLLAPSED_KEY, authorCollapsed.value ? '1' : '0')
  } catch {
    /* ignore */
  }
  void nextTick(() => {
    if (viewMode.value === 'list') tableRef.value?.doLayout?.()
  })
}

watch(viewMode, (mode) => {
  ctxVisible.value = false
  if (mode === 'list') listMounted.value = true
  else gridMounted.value = true

  try {
    localStorage.setItem(VIEW_MODE_KEY, mode)
  } catch {
    /* ignore */
  }
  void nextTick(() => {
    if (mode === 'list') {
      bindTableScrollListener()
      tableRef.value?.doLayout?.()
    }
  })
})

async function refresh() {
  loading.value = true
  try {
    const lib = await api.listDownloaded()
    library.value = lib
    thumbBroken.value = {}
    avatarBroken.value = {}
    if (
      selectedAuthor.value !== '__all__' &&
      !lib.authors.some((a) => a.name === selectedAuthor.value)
    ) {
      selectedAuthor.value = '__all__'
    }
    if (checkedAuthors.value.size) {
      const alive = new Set(lib.authors.map((a) => a.name))
      checkedAuthors.value = new Set([...checkedAuthors.value].filter((n) => alive.has(n)))
    }
    if (selected.value.size) {
      const alive = new Set(lib.files.map((f) => f.path))
      selected.value = new Set([...selected.value].filter((p) => alive.has(p)))
    }
  } catch (e) {
    ElMessage.error((e as Error).message || '扫描已下载目录失败')
  } finally {
    loading.value = false
  }
}

const filteredFiles = computed<DownloadedFile[]>(() => {
  const all = library.value?.files ?? []
  const author = selectedAuthor.value
  const kind = kindFilter.value
  const tokens = searchQuery.value
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)

  const list = all.filter((f) => {
    if (author !== '__all__' && f.author !== author) return false
    if (kind !== 'all' && f.kind !== kind) return false
    if (tokens.length) {
      const hay = `${f.title}\0${f.fileName}\0${f.authorDisplay}\0${f.mix}\0${f.date}`.toLowerCase()
      if (!tokens.every((tk) => hay.includes(tk))) return false
    }
    return true
  })

  if (sortBy.value === 'size') {
    return list.slice().sort((a, b) => b.size - a.size || b.modifiedMs - a.modifiedMs)
  }
  if (sortBy.value === 'name') {
    return list.slice().sort((a, b) => a.fileName.localeCompare(b.fileName, 'zh-CN'))
  }
  return list
})

const renderedListFiles = computed(() => filteredFiles.value.slice(0, listLimit.value))
const renderedGridFiles = computed(() => filteredFiles.value.slice(0, gridLimit.value))

const filteredBytes = computed(() =>
  filteredFiles.value.reduce((acc, f) => acc + f.size, 0),
)

const previewEntries = computed<PreviewEntry[]>(() =>
  filteredFiles.value.map((f) => ({
    id: f.path,
    desc: f.title,
    kind: f.kind,
    date: f.date,
    mix: f.mix,
    localPath: f.path,
    size: f.size,
    author: f.authorDisplay,
  })),
)

const allSelected = computed(() => {
  const n = filteredFiles.value.length
  if (n === 0 || selected.value.size < n) return false
  return filteredFiles.value.every((f) => selected.value.has(f.path))
})
const someSelected = computed(() => !allSelected.value && selected.value.size > 0)

watch([selectedAuthor, searchQuery, kindFilter, sortBy], () => {
  listLimit.value = LIST_STEP
  gridLimit.value = GRID_STEP
  anchorIndex = null
  ctxVisible.value = false
  if (selected.value.size) {
    const keep = new Set(filteredFiles.value.map((f) => f.path))
    selected.value = new Set([...selected.value].filter((p) => keep.has(p)))
  }
  if (boundTableScroll) boundTableScroll.scrollTop = 0
  if (gridScrollRef.value) gridScrollRef.value.scrollTop = 0
})

function thumbSrc(row: DownloadedFile): string {
  const base = library.value?.thumbBaseUrl
  if (!base || !row.relPath) return ''
  return `${base}?p=${encodeURIComponent(row.relPath)}&v=${row.modifiedMs}`
}

function onThumbError(path: string) {
  thumbBroken.value[path] = true
}

function onCheckboxPointerDown(e: MouseEvent) {
  checkboxShiftDown = e.shiftKey
  if (e.shiftKey) e.preventDefault()
}

function toggleFile(path: string, on: boolean) {
  const idx = filteredFiles.value.findIndex((f) => f.path === path)
  const useShift = checkboxShiftDown
  checkboxShiftDown = false
  if (idx < 0) return
  const ids = filteredFiles.value.map((f) => f.path)
  const res = applyCheckboxClick(ids, selected.value, anchorIndex, idx, on, useShift)
  anchorIndex = res.anchor
  selected.value = res.selected
}

function toggleAll() {
  anchorIndex = null
  if (allSelected.value) {
    selected.value = new Set()
    return
  }
  selected.value = new Set(filteredFiles.value.map((f) => f.path))
}

function selectAllFiles() {
  anchorIndex = null
  selected.value = new Set(filteredFiles.value.map((f) => f.path))
}

function invertSelection() {
  anchorIndex = null
  const next = new Set<string>()
  for (const f of filteredFiles.value) {
    if (!selected.value.has(f.path)) next.add(f.path)
  }
  selected.value = next
}

let lastClickAt = 0
let lastClickPath = ''

function onRowClick(row: DownloadedFile, _col?: unknown, e?: MouseEvent) {
  if (Date.now() - lastDragEndAt < 120 || dragging.value) return
  const idx = filteredFiles.value.findIndex((f) => f.path === row.path)
  const shift = !!e?.shiftKey
  const ctrl = !!(e?.ctrlKey || e?.metaKey)

  if (shift || ctrl) {
    if (shift && e) e.preventDefault()
    if (idx >= 0) {
      const ids = filteredFiles.value.map((f) => f.path)
      const res = applyRowClick(ids, selected.value, anchorIndex, idx, { shift, ctrl })
      anchorIndex = res.anchor
      selected.value = res.selected
    }
    return
  }

  const now = Date.now()
  const same = row.path === lastClickPath && now - lastClickAt < 400
  lastClickAt = now
  lastClickPath = row.path
  if (same) {
    lastClickPath = ''
    openPreview(row)
    return
  }

  if (idx >= 0) {
    const ids = filteredFiles.value.map((f) => f.path)
    const res = applyRowClick(ids, selected.value, anchorIndex, idx, { shift: false, ctrl: false })
    anchorIndex = res.anchor
    selected.value = res.selected
  }
}

function onGridBackgroundClick(e: MouseEvent) {
  if (Date.now() - lastDragEndAt < 120) return
  if (e.shiftKey || e.ctrlKey || e.metaKey) return
  if ((e.target as HTMLElement | null)?.closest('.grid-card')) return
  selected.value = new Set()
  anchorIndex = null
}

function getActiveDragRefs(mode: ViewMode): {
  wrap: HTMLElement | null
  scroll: HTMLElement | null
} {
  if (mode === 'list') {
    const wrap = tableWrapRef.value ?? null
    const scroll = wrap?.querySelector<HTMLElement>('.el-scrollbar__wrap') ?? null
    return { wrap, scroll }
  }
  return {
    wrap: gridWrapRef.value ?? null,
    scroll: gridScrollRef.value ?? null,
  }
}

function getDragBodyBounds(mode: ViewMode): Bounds | null {
  const { scroll } = getActiveDragRefs(mode)
  if (!scroll) return null
  const r = scroll.getBoundingClientRect()
  return {
    left: r.left,
    top: r.top,
    right: r.left + scroll.clientWidth,
    bottom: r.top + scroll.clientHeight,
  }
}

function hitIndexAt(mode: ViewMode, clientX: number, clientY: number): number {
  if (mode === 'list') {
    const rows = tableWrapRef.value?.querySelectorAll<HTMLElement>('tbody tr')
    if (!rows?.length) return -1
    for (let i = 0; i < rows.length; i++) {
      const r = rows[i].getBoundingClientRect()
      if (clientY >= r.top && clientY <= r.bottom) return i
    }
    return -1
  }
  const cards = gridScrollRef.value?.querySelectorAll<HTMLElement>('.grid-card')
  if (!cards?.length) return -1
  for (let i = 0; i < cards.length; i++) {
    const r = cards[i].getBoundingClientRect()
    if (clientX >= r.left && clientX <= r.right && clientY >= r.top && clientY <= r.bottom) {
      return i
    }
  }
  return -1
}

function updateDragSelection() {
  const mode = dragMode.value
  const { wrap, scroll } = getActiveDragRefs(mode)
  const body = getDragBodyBounds(mode)
  if (!wrap || !scroll || !body) return

  const anchorScreenY = startContentY - scroll.scrollTop + body.top
  const wrapRect = wrap.getBoundingClientRect()

  if (didDrag.value) {
    marqueeBox.value = computeMarqueeBox(
      startClientX,
      anchorScreenY,
      lastClientX,
      lastClientY,
      wrapRect,
      body,
    )
  }

  const next = new Set(dragBase)
  if (mode === 'list') {
    const lo = Math.min(anchorScreenY, lastClientY)
    const hi = Math.max(anchorScreenY, lastClientY)
    const rows = tableWrapRef.value?.querySelectorAll<HTMLElement>('tbody tr')
    if (rows?.length) {
      for (let i = 0; i < rows.length; i++) {
        const r = rows[i].getBoundingClientRect()
        if (r.bottom >= lo && r.top <= hi) {
          const file = renderedListFiles.value[i]
          if (file) next.add(file.path)
        }
      }
    }
  } else {
    const left = Math.min(startClientX, lastClientX)
    const right = Math.max(startClientX, lastClientX)
    const top = Math.min(anchorScreenY, lastClientY)
    const bottom = Math.max(anchorScreenY, lastClientY)
    const cards = gridScrollRef.value?.querySelectorAll<HTMLElement>('.grid-card')
    if (cards?.length) {
      for (let i = 0; i < cards.length; i++) {
        const r = cards[i].getBoundingClientRect()
        if (r.right >= left && r.left <= right && r.bottom >= top && r.top <= bottom) {
          const file = renderedGridFiles.value[i]
          if (file) next.add(file.path)
        }
      }
    }
  }
  selected.value = next
}

function stopAutoScroll() {
  if (autoScrollRaf) {
    window.cancelAnimationFrame(autoScrollRaf)
    autoScrollRaf = 0
  }
}

function stepAutoScroll() {
  autoScrollRaf = 0
  if (!dragging.value || !didDrag.value) return
  const mode = dragMode.value
  const { scroll } = getActiveDragRefs(mode)
  const body = getDragBodyBounds(mode)
  if (!scroll || !body) return

  let delta = 0
  if (lastClientY < body.top + AUTO_SCROLL_EDGE) {
    delta = -AUTO_SCROLL_SPEED
  } else if (lastClientY > body.bottom - AUTO_SCROLL_EDGE) {
    delta = AUTO_SCROLL_SPEED
  }
  if (delta === 0) return

  const prev = scroll.scrollTop
  scroll.scrollTop += delta
  if (scroll.scrollTop !== prev) {
    updateDragSelection()
    autoScrollRaf = window.requestAnimationFrame(stepAutoScroll)
  }
}

function ensureAutoScroll() {
  if (autoScrollRaf || !didDrag.value) return
  const body = getDragBodyBounds(dragMode.value)
  if (!body) return
  if (
    lastClientY < body.top + AUTO_SCROLL_EDGE ||
    lastClientY > body.bottom - AUTO_SCROLL_EDGE
  ) {
    autoScrollRaf = window.requestAnimationFrame(stepAutoScroll)
  }
}

function onPaneMouseDown(mode: ViewMode, e: MouseEvent) {
  if (e.button !== 0 || !filteredFiles.value.length) return
  const target = e.target as HTMLElement
  if (
    target.closest('.el-checkbox') ||
    target.closest('th') ||
    target.closest('.el-table__header') ||
    target.closest('.el-scrollbar__bar') ||
    target.closest('button')
  ) {
    return
  }
  const { scroll } = getActiveDragRefs(mode)
  const body = getDragBodyBounds(mode)
  if (!scroll || !body) return
  if (
    e.clientX < body.left ||
    e.clientX > body.right ||
    e.clientY < body.top ||
    e.clientY > body.bottom
  ) {
    return
  }

  const ctrl = e.ctrlKey || e.metaKey
  const shift = e.shiftKey
  const hitIdx = hitIndexAt(mode, e.clientX, e.clientY)
  // Shift+点击交由 onRowClick 按 Windows 区间规则处理，不进入框选态
  if (shift && hitIdx >= 0) return

  dragMode.value = mode
  dragging.value = true
  didDrag.value = false
  marqueeBox.value = null
  startClientX = e.clientX
  startClientY = e.clientY
  lastClientX = e.clientX
  lastClientY = e.clientY
  startContentY = e.clientY - body.top + scroll.scrollTop
  downHitIdx = hitIdx
  downCtrl = ctrl
  downShift = shift
  dragBase = ctrl ? new Set(selected.value) : new Set()
  document.body.style.userSelect = 'none'
}

function onWindowMouseMove(e: MouseEvent) {
  if (!dragging.value) return
  e.preventDefault()
  lastClientX = e.clientX
  lastClientY = e.clientY
  if (
    !didDrag.value &&
    Math.hypot(e.clientX - startClientX, e.clientY - startClientY) >= DRAG_THRESHOLD
  ) {
    didDrag.value = true
  }
  if (didDrag.value) {
    updateDragSelection()
    ensureAutoScroll()
  }
}

function finishDrag() {
  if (!dragging.value) return
  if (didDrag.value) {
    lastDragEndAt = Date.now()
    if (downHitIdx >= 0) anchorIndex = downHitIdx
  } else if (downHitIdx < 0 && !downCtrl && !downShift) {
    anchorIndex = null
    selected.value = new Set()
  }
  stopAutoScroll()
  dragging.value = false
  didDrag.value = false
  marqueeBox.value = null
  downHitIdx = -1
  downCtrl = false
  downShift = false
  document.body.style.userSelect = ''
}

/** 统一打开右键菜单：若右键命中未选中的项，按 Windows 习惯将其设为当前选中项 */
function openContextMenu(e: MouseEvent, row: DownloadedFile | null) {
  if (inTextScope(e.target as HTMLElement | null)) return
  e.preventDefault()
  e.stopPropagation()
  if (row && !selected.value.has(row.path)) {
    const idx = filteredFiles.value.findIndex((f) => f.path === row.path)
    anchorIndex = idx >= 0 ? idx : null
    selected.value = new Set([row.path])
  }
  ctxRow.value = row
  ctxX.value = e.clientX
  ctxY.value = e.clientY
  ctxVisible.value = true
}

function onTableRowContextMenu(row: DownloadedFile, _col: unknown, e: MouseEvent) {
  openContextMenu(e, row)
}

function onTableAreaContextMenu(e: MouseEvent) {
  if ((e.target as HTMLElement | null)?.closest('tbody tr')) return
  openContextMenu(e, null)
}

function onGridAreaContextMenu(e: MouseEvent) {
  if ((e.target as HTMLElement | null)?.closest('.grid-card')) return
  openContextMenu(e, null)
}

function openPreview(row: DownloadedFile) {
  const idx = filteredFiles.value.findIndex((f) => f.path === row.path)
  if (idx < 0) return
  previewIndex.value = idx
  previewVisible.value = true
}

function openSystemPlayer(row: DownloadedFile) {
  void api.openPath(row.path).catch((e) => ElMessage.error((e as Error).message))
}

function revealFile(path: string) {
  void api.revealPath(path).catch((e) => ElMessage.error((e as Error).message))
}

function openAuthorDir(path: string) {
  void api.openPath(path).catch((e) => ElMessage.error((e as Error).message))
}

async function copyFileName(row: DownloadedFile) {
  try {
    await navigator.clipboard.writeText(row.fileName)
    ElMessage.success('已复制文件名')
  } catch {
    ElMessage.warning('复制失败，请手动复制')
  }
}

async function deleteSelected() {
  const paths = [...selected.value]
  if (!paths.length) return
  try {
    await ElMessageBox.confirm(
      `确定永久删除选中的 ${paths.length} 个本地文件吗？删除后无法恢复。`,
      '删除已下载作品',
      {
        type: 'warning',
        confirmButtonText: '删除',
        cancelButtonText: '取消',
        confirmButtonClass: 'el-button--danger',
      },
    )
  } catch {
    return
  }

  deleting.value = true
  try {
    const removed = await api.deleteDownloadedFiles(paths)
    selected.value = new Set()
    anchorIndex = null
    ElMessage.success(`已删除 ${removed} 个文件`)
    await refresh()
  } catch (e) {
    ElMessage.error((e as Error).message || '删除失败')
  } finally {
    deleting.value = false
  }
}

function onListScroll(e: Event) {
  const el = e.target as HTMLElement | null
  if (!el) return
  if (el.scrollTop + el.clientHeight < el.scrollHeight - 280) return
  if (listLimit.value >= filteredFiles.value.length) return
  listLimit.value = Math.min(filteredFiles.value.length, listLimit.value + LIST_STEP)
}

function onGridScroll(e: Event) {
  const el = e.target as HTMLElement | null
  if (!el) return
  if (el.scrollTop + el.clientHeight < el.scrollHeight - 360) return
  if (gridLimit.value >= filteredFiles.value.length) return
  gridLimit.value = Math.min(filteredFiles.value.length, gridLimit.value + GRID_STEP)
}

function bindTableScrollListener() {
  const body = tableWrapRef.value?.querySelector<HTMLElement>('.el-scrollbar__wrap') ?? null
  if (body === boundTableScroll) return
  if (boundTableScroll) {
    boundTableScroll.removeEventListener('scroll', onListScroll)
    boundTableScroll = null
  }
  if (body) {
    body.addEventListener('scroll', onListScroll, { passive: true })
    boundTableScroll = body
  }
}

function onKeydown(e: KeyboardEvent) {
  if (previewVisible.value) return
  if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== 'a') return
  const el = e.target as HTMLElement | null
  const tag = el?.tagName?.toLowerCase()
  if (tag === 'input' || tag === 'textarea' || el?.isContentEditable) return
  if (!filteredFiles.value.length) return
  e.preventDefault()
  selectAllFiles()
}

const kindTag = (k: TaskKind) =>
  ({ video: 'primary', image: 'success', live: 'warning' })[k] as
    | 'primary'
    | 'success'
    | 'warning'

onMounted(async () => {
  await refresh()
  window.addEventListener('keydown', onKeydown)
  window.addEventListener('mousemove', onWindowMouseMove)
  window.addEventListener('mouseup', finishDrag)
  window.addEventListener('blur', finishDrag)
  await nextTick()
  if (listMounted.value) {
    bindTableScrollListener()
  }
})

onUnmounted(() => {
  stopAutoScroll()
  window.removeEventListener('keydown', onKeydown)
  window.removeEventListener('mousemove', onWindowMouseMove)
  window.removeEventListener('mouseup', finishDrag)
  window.removeEventListener('blur', finishDrag)
  document.body.style.userSelect = ''
  if (boundTableScroll) {
    boundTableScroll.removeEventListener('scroll', onListScroll)
    boundTableScroll = null
  }
})
</script>

<template>
  <div class="downloaded-view">
    <!-- 第一行：标题统计 + 操作按钮（动态数量变化只影响本行，绝不挤动下方筛选栏） -->
    <div class="header-bar">
      <div class="title-group">
        <span class="page-title">已下载</span>
        <span v-if="library" class="stats mono">
          <template v-if="filteredFiles.length !== library.totalFiles">
            筛选 {{ filteredFiles.length }} / 共 {{ library.totalFiles }} 个 · {{ formatBytes(filteredBytes) }}
          </template>
          <template v-else>
            共 {{ library.totalFiles }} 个 · {{ formatBytes(library.totalBytes) }}
          </template>
        </span>
      </div>

      <div class="header-actions">
        <el-button
          v-if="selected.size > 0"
          type="danger"
          plain
          size="small"
          :loading="deleting"
          @click="deleteSelected"
        >
          <el-icon><Delete /></el-icon>
          删除 ({{ selected.size }})
        </el-button>
        <el-button size="small" :loading="loading" @click="refresh">
          <el-icon><Refresh /></el-icon>
          刷新
        </el-button>
        <el-button size="small" @click="api.openDownloadRoot()">
          <el-icon><FolderOpened /></el-icon>
          打开目录
        </el-button>
      </div>
    </div>

    <!-- 第二行：固定位置筛选栏（筛选/排序靠左对齐，视图模式靠右对齐，位置恒定不变） -->
    <div class="filter-bar">
      <el-input
        v-model="searchQuery"
        class="search-input"
        size="small"
        placeholder="搜索标题 / 作者 / 合集 / 日期"
        clearable
      >
        <template #prefix>
          <el-icon><Search /></el-icon>
        </template>
      </el-input>

      <el-radio-group v-model="kindFilter" size="small" class="kind-tabs">
        <el-radio-button value="all">全部</el-radio-button>
        <el-radio-button value="video">视频</el-radio-button>
        <el-radio-button value="image">图片</el-radio-button>
        <el-radio-button value="live">实况</el-radio-button>
      </el-radio-group>

      <el-select v-model="sortBy" size="small" class="sort-select">
        <el-option label="最近下载" value="newest" />
        <el-option label="按大小" value="size" />
        <el-option label="按名称" value="name" />
      </el-select>

      <div class="spacer" />

      <el-checkbox
        v-if="viewMode === 'grid'"
        class="grid-select-all"
        :model-value="allSelected"
        :indeterminate="someSelected"
        :disabled="filteredFiles.length === 0"
        @change="toggleAll"
      >
        全选
      </el-checkbox>

      <el-radio-group v-model="viewMode" size="small" class="view-switch">
        <el-radio-button value="list" title="列表视图">
          <span class="view-opt">
            <el-icon><List /></el-icon>
            列表
          </span>
        </el-radio-button>
        <el-radio-button value="grid" title="大图标视图">
          <span class="view-opt">
            <el-icon><Grid /></el-icon>
            大图标
          </span>
        </el-radio-button>
      </el-radio-group>
    </div>

    <!-- 主体：左侧作者目录（可折叠） + 右侧列表/大图标内容区 -->
    <div v-loading="loading && !library" class="main-split">
      <aside v-if="authorCollapsed" class="author-rail">
        <el-tooltip
          :content="`展开用户列表（当前：${selectedAuthorLabel}）`"
          placement="right"
        >
          <button type="button" class="rail-btn" @click="toggleAuthorPane">
            <el-icon :size="14"><DArrowRight /></el-icon>
            <span class="rail-label">用户</span>
          </button>
        </el-tooltip>
      </aside>

      <aside v-else class="author-pane">
        <div class="pane-head">
          <span>用户列表</span>
          <div class="pane-head-right">
            <span class="mono muted">{{ library?.authors.length ?? 0 }}</span>
            <button
              type="button"
              class="collapse-btn"
              title="收起用户列表"
              @click="toggleAuthorPane"
            >
              <el-icon :size="14"><DArrowLeft /></el-icon>
            </button>
          </div>
        </div>

        <div class="user-search-box">
          <el-input
            v-model="authorSearch"
            size="small"
            placeholder="搜索用户 / 拼音首字母"
            clearable
          />
        </div>

        <div class="user-batch-bar">
          <el-checkbox
            :model-value="allAuthorsChecked"
            :indeterminate="someAuthorsChecked"
            :disabled="!visibleAuthors.length"
            size="small"
            @change="toggleAllAuthors"
          >
            {{ checkedAuthors.size ? `已选 ${checkedAuthors.size}` : '全选' }}
          </el-checkbox>
          <div v-if="checkedAuthors.size" class="batch-btns">
            <el-button
              link
              type="primary"
              size="small"
              :loading="updatingAvatars"
              @click="runUpdateAvatars(checkedAuthorList)"
            >
              更新头像
            </el-button>
            <button
              type="button"
              class="batch-works-btn"
              :class="{ 'is-disabled': hasLikeAndPostConflict }"
              @click="runUpdateWorks(checkedAuthorList)"
            >
              更新作品
            </button>
          </div>
        </div>

        <div ref="authorListRef" class="author-list">
          <div
            class="author-item"
            :class="{ active: selectedAuthor === '__all__' }"
            @click="selectedAuthor = '__all__'"
          >
            <div class="author-top">
              <span class="author-name">全部作品</span>
            </div>
            <div class="author-sub mono">
              {{ library?.totalFiles ?? 0 }} 个 · {{ formatBytes(library?.totalBytes ?? 0) }}
            </div>
          </div>

          <div
            v-for="(a, aIdx) in visibleAuthors"
            :key="a.name"
            :data-author-name="a.name"
            class="author-item"
            :class="{
              active: selectedAuthor === a.name,
              'highlight-like': highlightedLikeNames.has(a.name),
            }"
            @click="selectedAuthor = a.name"
            @contextmenu="openUserContextMenu($event, a)"
          >
            <div class="author-row">
              <button
                type="button"
                class="author-check"
                :class="{ checked: checkedAuthors.has(a.name) }"
                :title="checkedAuthors.has(a.name) ? '取消勾选' : '勾选'"
                @click.stop="onAuthorCheckClick(a, aIdx, $event)"
              >
                <span v-if="checkedAuthors.has(a.name)">✓</span>
              </button>
              <img
                v-if="a.avatarUrl && !avatarBroken[a.name]"
                :src="a.avatarUrl"
                class="user-avatar"
                loading="lazy"
                referrerpolicy="no-referrer"
                alt=""
                @error="avatarBroken[a.name] = true"
              />
              <span
                v-else
                class="user-avatar placeholder"
                :style="{ background: avatarColor(a.displayName) }"
              >
                {{ (a.displayName || '?').slice(0, 1) }}
              </span>
              <div class="author-info">
                <div class="author-top">
                  <span class="author-name" :title="a.name">{{ a.displayName }}</span>
                  <el-tag
                    v-if="CATEGORY_LABEL[a.category]"
                    size="small"
                    effect="plain"
                    :type="a.category === 'like' ? 'danger' : 'warning'"
                    class="cat-tag"
                  >
                    {{ CATEGORY_LABEL[a.category] }}
                  </el-tag>
                  <button
                    class="dir-btn"
                    title="打开该目录"
                    @click.stop="openAuthorDir(a.path)"
                  >
                    <el-icon :size="13"><FolderOpened /></el-icon>
                  </button>
                </div>
                <div class="author-sub mono">
                  {{ a.count }} 个 · {{ formatBytes(a.bytes) }}
                </div>
              </div>
            </div>
          </div>
        </div>
      </aside>

      <!-- 列表模式：首次访问后常驻并用 v-show 瞬切，避免作品多时重建表格卡顿 -->
      <section
        v-if="listMounted"
        v-show="viewMode === 'list'"
        ref="tableWrapRef"
        class="file-pane table-wrap"
        @mousedown="onPaneMouseDown('list', $event)"
        @contextmenu="onTableAreaContextMenu"
      >
        <el-table
          ref="tableRef"
          :data="renderedListFiles"
          height="100%"
          size="small"
          border
          stripe
          row-key="path"
          class="file-table"
          :empty-text="library?.totalFiles ? '当前筛选下没有已下载作品' : '下载目录里还没有作品'"
          @row-click="onRowClick"
          @row-contextmenu="onTableRowContextMenu"
        >
          <el-table-column width="50" align="center">
            <template #header>
              <el-checkbox
                :model-value="allSelected"
                :indeterminate="someSelected"
                @change="toggleAll"
              />
            </template>
            <template #default="{ row }">
              <el-checkbox
                :model-value="selected.has(row.path)"
                @mousedown.capture="onCheckboxPointerDown"
                @change="(v: any) => toggleFile(row.path, !!v)"
              />
            </template>
          </el-table-column>

          <el-table-column label="#" type="index" width="48" align="center" />

          <el-table-column label="作品" min-width="240">
            <template #default="{ row }">
              <div class="cell-title" :title="row.fileName">{{ row.title }}</div>
            </template>
          </el-table-column>

          <el-table-column label="作者 / 合集" width="168" show-overflow-tooltip>
            <template #default="{ row }">
              <div class="owner-cell">
                <span class="owner-name">{{ row.authorDisplay }}</span>
                <span v-if="row.mix" class="mix-text">· {{ row.mix }}</span>
              </div>
            </template>
          </el-table-column>

          <el-table-column prop="date" label="日期" width="96" align="center" />

          <el-table-column label="大小" width="84" align="right">
            <template #default="{ row }">
              <span class="mono size-text">{{ formatBytes(row.size) }}</span>
            </template>
          </el-table-column>

          <el-table-column label="类型" width="66" align="center">
            <template #default="{ row }">
              <el-tag :type="kindTag(row.kind as TaskKind)" size="small" effect="light">
                {{ KIND_LABEL[row.kind as TaskKind] }}
              </el-tag>
            </template>
          </el-table-column>

          <el-table-column label="操作" width="96" align="center">
            <template #default="{ row }">
              <div class="op-btns" @click.stop>
                <el-button link type="primary" size="small" @click="openPreview(row)">
                  预览
                </el-button>
                <el-button link type="info" size="small" @click="revealFile(row.path)">
                  定位
                </el-button>
              </div>
            </template>
          </el-table-column>
        </el-table>

        <div
          v-if="marqueeBox && dragMode === 'list'"
          class="marquee-box"
          :style="{
            left: `${marqueeBox.left}px`,
            top: `${marqueeBox.top}px`,
            width: `${marqueeBox.width}px`,
            height: `${marqueeBox.height}px`,
          }"
        />
      </section>

      <!-- 大图标模式：原生 Shell 缩略图直连 + 轻量纯 HTML 卡片 + 2D 鼠标框选 -->
      <section
        v-if="gridMounted"
        v-show="viewMode === 'grid'"
        ref="gridWrapRef"
        class="file-pane grid-wrap"
        @mousedown="onPaneMouseDown('grid', $event)"
      >
        <div
          ref="gridScrollRef"
          class="grid-scroll"
          @scroll.passive="onGridScroll"
          @click="onGridBackgroundClick"
          @contextmenu="onGridAreaContextMenu"
        >
          <div v-if="renderedGridFiles.length === 0" class="grid-empty">
            {{ library?.totalFiles ? '当前筛选下没有已下载作品' : '下载目录里还没有作品' }}
          </div>

          <div v-else class="icon-grid">
            <div
              v-for="row in renderedGridFiles"
              :key="row.path"
              class="grid-card"
              :class="{ selected: selected.has(row.path) }"
              @click="onRowClick(row, null, $event)"
              @contextmenu="openContextMenu($event, row)"
            >
              <div class="thumb-box">
                <img
                  v-if="thumbSrc(row) && !thumbBroken[row.path]"
                  :src="thumbSrc(row)"
                  class="thumb-img"
                  loading="lazy"
                  decoding="async"
                  draggable="false"
                  :alt="row.title"
                  @error="onThumbError(row.path)"
                />
                <div v-else class="thumb-placeholder">
                  <el-icon :size="36">
                    <Picture v-if="row.kind === 'image'" />
                    <VideoPlay v-else />
                  </el-icon>
                  <span class="thumb-ext mono">{{ row.ext.replace(/^\./, '').toUpperCase() }}</span>
                </div>

                <!-- 悬停播放按钮（视频 / 实况） -->
                <button
                  v-if="row.kind !== 'image'"
                  type="button"
                  class="card-play-btn"
                  title="预览播放"
                  @click.stop="openPreview(row)"
                >
                  <el-icon :size="22"><CaretRight /></el-icon>
                </button>

                <!-- 文件大小角标 -->
                <span class="card-size mono">{{ formatBytes(row.size) }}</span>
              </div>

              <div class="card-body">
                <div class="card-title" :title="row.fileName">{{ row.title }}</div>
                <div class="card-meta">
                  <span class="card-kind-pill" :class="`kind-${row.kind}`">
                    {{ KIND_LABEL[row.kind as TaskKind] }}
                  </span>
                  <span class="card-author" :title="row.mix ? `${row.authorDisplay} · ${row.mix}` : row.authorDisplay">
                    {{ row.authorDisplay }}<template v-if="row.mix"> · {{ row.mix }}</template>
                  </span>
                  <span class="card-date mono">{{ row.date }}</span>
                  <button
                    type="button"
                    class="card-reveal"
                    title="在文件夹中定位"
                    @click.stop="revealFile(row.path)"
                  >
                    <el-icon :size="13"><FolderOpened /></el-icon>
                  </button>
                </div>
              </div>
            </div>
          </div>
        </div>

        <div
          v-if="marqueeBox && dragMode === 'grid'"
          class="marquee-box"
          :style="{
            left: `${marqueeBox.left}px`,
            top: `${marqueeBox.top}px`,
            width: `${marqueeBox.width}px`,
            height: `${marqueeBox.height}px`,
          }"
        />
      </section>
    </div>

    <DownloadedContextMenu
      :visible="ctxVisible"
      :x="ctxX"
      :y="ctxY"
      :row="ctxRow"
      :selected-count="selected.size"
      :has-files="filteredFiles.length > 0"
      :view-mode="viewMode"
      @close="ctxVisible = false"
      @preview="openPreview"
      @open-system="openSystemPlayer"
      @reveal="(r) => revealFile(r.path)"
      @copy-name="copyFileName"
      @select-all="selectAllFiles"
      @invert="invertSelection"
      @delete-selected="deleteSelected"
      @toggle-view="viewMode = viewMode === 'list' ? 'grid' : 'list'"
      @refresh="refresh"
      @open-root="api.openDownloadRoot()"
    />

    <PreviewDialog
      v-model:visible="previewVisible"
      v-model:index="previewIndex"
      :rows="previewEntries"
    />

    <!-- 用户列表右键菜单 -->
    <teleport to="body">
      <div
        v-if="userCtxVisible"
        class="user-ctx-backdrop"
        @mousedown="closeUserCtx"
        @contextmenu.prevent="closeUserCtx"
      >
        <div
          class="user-ctx-menu"
          :style="{ left: `${userCtxX}px`, top: `${userCtxY}px` }"
          @mousedown.stop
        >
          <button type="button" class="user-ctx-item" @click="onUserCtxAction('avatar')">
            <el-icon :size="14"><Refresh /></el-icon>
            {{ userMenuTargets().length > 1 ? `更新头像 (${userMenuTargets().length})` : '更新头像' }}
          </button>
          <button
            type="button"
            class="user-ctx-item"
            :class="{ 'is-disabled': userMenuConflict }"
            @click="onUserCtxAction('works')"
          >
            <el-icon :size="14"><Download /></el-icon>
            {{ userMenuTargets().length > 1 ? `更新作品 (${userMenuTargets().length})` : '更新作品' }}
          </button>
          <div class="user-ctx-sep" />
          <button type="button" class="user-ctx-item" @click="onUserCtxAction('open')">
            <el-icon :size="14"><FolderOpened /></el-icon>
            打开文件夹
          </button>
        </div>
      </div>
    </teleport>
  </div>
</template>

<style scoped>
.downloaded-view {
  display: flex;
  flex-direction: column;
  gap: 8px;
  height: 100%;
  min-height: 0;
}

.header-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex: 0 0 auto;
  min-height: 28px;
}

.header-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: 0 0 auto;
}

.header-actions :deep(.el-button + .el-button) {
  margin-left: 0;
}

.title-group {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
}

.page-title {
  font-size: 15px;
  font-weight: 600;
  color: #303133;
  flex: 0 0 auto;
}

.stats {
  font-size: 12px;
  color: #909399;
  white-space: nowrap;
}

.filter-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: 0 0 auto;
  padding: 6px 10px;
  background: #fff;
  border: 1px solid #e4e7ed;
  border-radius: 6px;
}

.search-input {
  width: 240px;
  flex: 0 0 240px;
}

.kind-tabs {
  flex: 0 0 auto;
}

.sort-select {
  width: 102px;
  flex: 0 0 102px;
}

.spacer {
  flex: 1;
  min-width: 8px;
}

.grid-select-all {
  flex: 0 0 auto;
  margin-right: 4px;
}

.view-switch {
  flex: 0 0 auto;
}

.view-opt {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.main-split {
  display: flex;
  gap: 10px;
  flex: 1;
  min-height: 0;
}

.author-pane {
  width: 236px;
  flex: 0 0 236px;
  display: flex;
  flex-direction: column;
  background: #fff;
  border: 1px solid #e4e7ed;
  border-radius: 6px;
  overflow: hidden;
}

.user-search-box {
  padding: 6px 8px 4px;
}

.user-batch-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding: 2px 8px 6px;
  border-bottom: 1px solid #f0f2f5;
  min-height: 26px;
}

.batch-btns {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.batch-btns :deep(.el-button + .el-button) {
  margin-left: 0;
}

.batch-works-btn {
  padding: 0 2px;
  border: none;
  background: transparent;
  color: #409eff;
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
}

.batch-works-btn:hover:not(.is-disabled) {
  color: #66b1ff;
}

.batch-works-btn.is-disabled {
  color: #c0c4cc;
  cursor: not-allowed;
}

.author-check {
  width: 15px;
  height: 15px;
  flex: 0 0 15px;
  padding: 0;
  border: 1px solid #dcdfe6;
  border-radius: 3px;
  background: #fff;
  color: #fff;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 10px;
  line-height: 1;
  cursor: pointer;
  opacity: 0.55;
  transition: opacity 0.12s, background 0.12s, border-color 0.12s;
}

.author-item:hover .author-check,
.author-check.checked {
  opacity: 1;
}

.author-check.checked {
  background: #409eff;
  border-color: #409eff;
}

.author-item.highlight-like {
  animation: like-pulse 0.7s ease-in-out 3;
  background: #fef0f0 !important;
  box-shadow: inset 0 0 0 1.5px #f56c6c;
}

@keyframes like-pulse {
  0%, 100% {
    box-shadow: inset 0 0 0 1.5px #f56c6c;
    background: #fef0f0;
  }
  50% {
    box-shadow: inset 0 0 0 2px #e6a23c;
    background: #fdf6ec;
  }
}

:global(.user-ctx-backdrop) {
  position: fixed;
  inset: 0;
  z-index: 3000;
}

:global(.user-ctx-menu) {
  position: fixed;
  min-width: 148px;
  padding: 4px;
  background: #fff;
  border: 1px solid #e4e7ed;
  border-radius: 6px;
  box-shadow: 0 6px 20px rgba(0, 0, 0, 0.12);
  user-select: none;
}

:global(.user-ctx-sep) {
  height: 1px;
  margin: 4px 6px;
  background: #ebeef5;
}

:global(.user-ctx-item) {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 7px 10px;
  border: none;
  border-radius: 4px;
  background: none;
  color: #303133;
  font-size: 13px;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
}

:global(.user-ctx-item:hover:not(.is-disabled)) {
  background: #ecf5ff;
  color: #409eff;
}

:global(.user-ctx-item.is-disabled) {
  color: #c0c4cc;
  cursor: not-allowed;
}

.author-rail {
  width: 32px;
  flex: 0 0 32px;
  display: flex;
  flex-direction: column;
  background: #fff;
  border: 1px solid #e4e7ed;
  border-radius: 6px;
  overflow: hidden;
}

.rail-btn {
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: flex-start;
  gap: 8px;
  padding: 10px 0;
  border: none;
  background: transparent;
  color: #606266;
  cursor: pointer;
  font-family: inherit;
  transition: background 0.12s, color 0.12s;
}

.rail-btn:hover {
  background: #f5f7fa;
  color: #409eff;
}

.rail-label {
  writing-mode: vertical-rl;
  font-size: 12px;
  letter-spacing: 3px;
}

.pane-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 8px 8px 12px;
  font-size: 12px;
  font-weight: 600;
  color: #606266;
  border-bottom: 1px solid #f0f2f5;
}

.pane-head-right {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.collapse-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  padding: 0;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: #909399;
  cursor: pointer;
  transition: background 0.12s, color 0.12s;
}

.collapse-btn:hover {
  background: #ecf5ff;
  color: #409eff;
}

.muted {
  color: #909399;
  font-weight: 400;
}

.author-list {
  flex: 1;
  overflow-y: auto;
  padding: 6px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.author-item {
  padding: 7px 9px;
  border-radius: 5px;
  cursor: pointer;
  transition: background 0.12s ease;
}

.author-item:hover {
  background: #f5f7fa;
}

.author-item.active {
  background: #ecf5ff;
}

.author-item.active .author-name {
  color: #409eff;
  font-weight: 600;
}

.author-row {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.user-avatar {
  width: 28px;
  height: 28px;
  flex: 0 0 28px;
  border-radius: 50%;
  object-fit: cover;
  background: #f0f2f5;
}

.user-avatar.placeholder {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 12px;
  font-weight: 600;
  color: #fff;
}

.author-info {
  flex: 1;
  min-width: 0;
}

.author-top {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}

.author-name {
  flex: 1;
  min-width: 0;
  font-size: 13px;
  color: #303133;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cat-tag {
  flex: 0 0 auto;
  height: 18px;
  padding: 0 4px;
  font-size: 10px;
}

.dir-btn {
  flex: 0 0 auto;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  padding: 0;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: #909399;
  opacity: 0;
  cursor: pointer;
  transition: opacity 0.12s ease, color 0.12s ease, background 0.12s ease;
}

.author-item:hover .dir-btn {
  opacity: 1;
}

.dir-btn:hover {
  background: #e6f0ff;
  color: #409eff;
}

.author-sub {
  margin-top: 2px;
  font-size: 11px;
  color: #909399;
}

.file-pane {
  position: relative;
  flex: 1;
  min-width: 0;
  min-height: 0;
  background: #fff;
  border-radius: 6px;
  overflow: hidden;
  user-select: none;
}

.marquee-box {
  position: absolute;
  pointer-events: none;
  z-index: 20;
  border: 1px solid #409eff;
  background: rgba(64, 158, 255, 0.14);
  border-radius: 2px;
  box-sizing: border-box;
}

.file-table :deep(.el-table__body tr) {
  cursor: pointer;
}

.cell-title {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: #303133;
}

.owner-cell {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12px;
}

.owner-name {
  color: #303133;
}

.mix-text {
  color: #909399;
  margin-left: 3px;
}

.size-text {
  font-size: 12px;
  color: #606266;
}

.op-btns {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

/* 大图标网格视图（大尺寸 4:3 缩略图 + content-visibility 渲染优化） */
.grid-wrap {
  border: 1px solid #e4e7ed;
}

.grid-scroll {
  width: 100%;
  height: 100%;
  overflow-y: auto;
}

.grid-empty {
  display: flex;
  align-items: center;
  justify-content: center;
  height: 100%;
  font-size: 13px;
  color: #909399;
}

.icon-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(172px, 1fr));
  gap: 10px;
  padding: 10px;
}

.grid-card {
  display: flex;
  flex-direction: column;
  border: 1px solid #e4e7ed;
  border-radius: 6px;
  background: #fff;
  overflow: hidden;
  cursor: pointer;
  content-visibility: auto;
  contain-intrinsic-size: 256px;
  transition: border-color 0.12s ease, box-shadow 0.12s ease, background 0.12s ease;
}

.grid-card:hover {
  border-color: #c6e2ff;
  box-shadow: 0 2px 8px rgba(64, 158, 255, 0.12);
}

.grid-card.selected {
  border-color: #409eff;
  background: #ecf5ff;
  box-shadow: 0 0 0 2px #409eff, 0 4px 12px rgba(64, 158, 255, 0.16);
}

.thumb-box {
  position: relative;
  width: 100%;
  aspect-ratio: 3 / 4;
  background: #f5f7fa;
  overflow: hidden;
  display: flex;
  align-items: center;
  justify-content: center;
}

.thumb-img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}

.thumb-placeholder {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
  color: #8c939d;
}

.thumb-ext {
  font-size: 11px;
  letter-spacing: 0.6px;
  opacity: 0.82;
}

.card-kind-pill {
  flex: 0 0 auto;
  padding: 1px 5px;
  border-radius: 3px;
  font-size: 10px;
  line-height: 1.3;
  color: #fff;
  background: #409eff;
}

.card-kind-pill.kind-image {
  background: #67c23a;
}

.card-kind-pill.kind-live {
  background: #e6a23c;
}

.card-play-btn {
  position: absolute;
  z-index: 2;
  width: 44px;
  height: 44px;
  border: none;
  border-radius: 50%;
  background: rgba(16, 18, 22, 0.64);
  color: #fff;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  opacity: 0;
  cursor: pointer;
  transition: opacity 0.14s ease, transform 0.14s ease, background 0.14s ease;
}

.grid-card:hover .card-play-btn {
  opacity: 1;
}

.card-play-btn:hover {
  background: rgba(64, 158, 255, 0.92);
  transform: scale(1.06);
}

.card-size {
  position: absolute;
  right: 8px;
  bottom: 8px;
  z-index: 2;
  padding: 2px 6px;
  border-radius: 4px;
  font-size: 11px;
  color: #f0f2f5;
  background: rgba(16, 18, 22, 0.72);
}

.card-body {
  padding: 7px 8px;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.card-title {
  font-size: 12px;
  font-weight: 400;
  color: #303133;
  line-height: 1.35;
  height: 2.7em;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  word-break: break-word;
}

.card-meta {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 11px;
  color: #909399;
  min-width: 0;
}

.card-author {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.card-date {
  flex: 0 0 auto;
  font-size: 11px;
}

.card-reveal {
  flex: 0 0 auto;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  padding: 0;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: #909399;
  opacity: 0;
  cursor: pointer;
  transition: opacity 0.12s ease, color 0.12s ease, background 0.12s ease;
}

.grid-card:hover .card-reveal {
  opacity: 1;
}

.card-reveal:hover {
  background: #e6f0ff;
  color: #409eff;
}
</style>
