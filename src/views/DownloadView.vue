<script setup lang="ts">
// 下载页：四种模式共用，靠路由 query.mode 区分。
// 列表、进度、运行标志都取自该模式独立的那一份 store 状态。

import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { ElMessage, ElMessageBox } from 'element-plus'
import { api } from '@/api/ipc'
import {
  onDownloadDone,
  onFetchDone,
  onFetchPage,
  onFetchProfile,
  onLog,
  onWindowFocused,
} from '@/api/events'
import {
  activeAccount,
  anyDownloading,
  modeState,
  modes,
  patchMode,
  resetMode,
  settings,
} from '@/stores/app'
import type { CollectFolder, FetchMode, LogEvent, TaskRow, UserEntry } from '@/types/models'
import {
  MODE_ALLOW_SELF,
  MODE_HINT,
  MODE_INPUT_READONLY,
  MODE_LABEL,
  MODE_SHOW_USERLIST,
} from '@/types/models'
import UrlBar from '@/components/UrlBar.vue'
import ActionBar from '@/components/ActionBar.vue'
import TaskTable from '@/components/TaskTable.vue'
import ProgressBar from '@/components/ProgressBar.vue'
import DownloadDrawer from '@/components/DownloadDrawer.vue'
import PreviewDialog from '@/components/PreviewDialog.vue'
import ContextMenu from '@/components/ContextMenu.vue'
import UserListDrawer from '@/components/UserListDrawer.vue'

const route = useRoute()

const selectedIds = ref<string[]>([])
const searchQuery = ref('')
const onlyUpdates = ref(false)
const VIEW_MODE_KEY = 'dy.tasks.viewMode'
const viewMode = ref<'list' | 'grid'>((() => {
  try {
    return localStorage.getItem(VIEW_MODE_KEY) === 'grid' ? 'grid' : 'list'
  } catch {
    return 'list'
  }
})())
watch(viewMode, (v) => {
  try {
    localStorage.setItem(VIEW_MODE_KEY, v)
  } catch {
    /* ignore */
  }
})
const collectFolders = ref<CollectFolder[]>([])
const foldersLoading = ref(false)
const selectedFolderId = ref('')
const visibleCount = ref(0)
const usersVisible = ref(false)
const detailVisible = ref(false)
const previewVisible = ref(false)
const previewRows = ref<TaskRow[]>([])
const previewIndex = ref(0)
const contextRow = ref<TaskRow | null>(null)
const stopping = ref(false)
const logs = ref<{ level: string; text: string; at: string }[]>([])
const logVisible = ref(false)
const tableRef = ref<InstanceType<typeof TaskTable>>()
const unlisteners: Array<() => void> = []

const mode = computed<FetchMode>(() => {
  const q = route.query.mode as FetchMode | undefined
  return q && MODE_LABEL[q] ? q : 'post'
})

const st = computed(() => modeState(mode.value))
const fetching = computed(() => st.value.fetching)
const downloading = computed(() => st.value.downloading)
const tasks = computed(() => st.value.tasks)
const summary = computed(() => st.value.summary)
const hasTasks = computed(() => tasks.value.length > 0)
const showUserList = computed(() => MODE_SHOW_USERLIST[mode.value])
/** 任一页面正在下载时，本页的操作一并锁住 */
const locked = computed(() => anyDownloading.value)

const url = computed({
  get: () => st.value.url,
  set: (v: string) => patchMode(mode.value, { url: v }),
})

// 下载结束后复位「正在停止」按钮状态
watch(downloading, (v) => {
  if (!v) stopping.value = false
})

async function loadCollectFolders(silent = false) {
  if (!activeAccount.value) {
    collectFolders.value = []
    selectedFolderId.value = ''
    return
  }
  foldersLoading.value = true
  try {
    const list = await api.listCollectFolders()
    collectFolders.value = list
    if (selectedFolderId.value && !list.some((f) => f.id === selectedFolderId.value)) {
      selectedFolderId.value = ''
    }
    if (!silent) {
      ElMessage.success(list.length ? `已刷新 ${list.length} 个收藏夹` : '当前账号没有自建收藏夹')
    }
  } catch (e) {
    if (!silent) ElMessage.error((e as Error).message || '获取收藏夹列表失败')
  } finally {
    foldersLoading.value = false
  }
}

// 切账号后重新拉收藏夹列表
watch(
  () => activeAccount.value?.id,
  () => {
    collectFolders.value = []
    selectedFolderId.value = ''
    if (mode.value === 'collect' && activeAccount.value) {
      void loadCollectFolders(true)
    }
  },
)

// 换模式时重置选择、筛选与日志（各页面互不干扰）
watch(
  mode,
  (m) => {
    selectedIds.value = []
    searchQuery.value = ''
    detailVisible.value = false
    previewVisible.value = false
    contextRow.value = null
    logs.value = []
    if (route.query.onlyUpdates === '1') {
      onlyUpdates.value = true
    }
    if (m === 'collect' && activeAccount.value && !collectFolders.value.length) {
      void loadCollectFolders(true)
    }
  },
  { immediate: true },
)

function pushLog(e: LogEvent) {
  const at = new Date().toLocaleTimeString('zh-CN', { hour12: false })
  logs.value.push({ level: e.level, text: e.text, at })
  if (logs.value.length > 800) logs.value.splice(0, logs.value.length - 800)
}

onMounted(async () => {
  // 注意：fetch:page / progress / download:done 这几个事件已经在 App.vue
  // 全局订阅并写进 store，这里不再重复订阅——重复订阅会让同一页作品
  // 被 appendTasks 处理两次、日志被推两遍，抓几千条时是纯浪费。
  // 本页只订阅「需要在界面上给反馈」的事件。
  unlisteners.push(await onLog((e) => pushLog(e)))

  // 抓取开始就拿到用户名 → 立刻写进该页 summary，状态栏右下角立即显示
  unlisteners.push(
    await onFetchProfile((p) => {
      const m = p.mode
      patchMode(m, {
        summary: {
          nickname: p.nickname,
          uniqueId: p.uniqueId,
          secUid: modes.value[m]?.summary.secUid ?? '',
          count: modes.value[m]?.summary.count ?? 0,
          mode: m,
        },
      })
    }),
  )

  // 每页到达：App.vue 已经把数据写进 store，这里只记日志（按真实作品数计数）
  unlisteners.push(
    await onFetchPage((p) => {
      const m = p.mode as FetchMode
      if (m === mode.value) {
        const works = p.addedWorks ?? p.added
        const suffix = works !== p.added ? `（${p.added} 个文件）` : ''
        pushLog({ level: 'info', text: `第 ${p.page} 页：+${works} 个作品${suffix}` })
      }
    }),
  )

  unlisteners.push(
    await onFetchDone((r) => {
      const m = (r.mode ?? mode.value) as FetchMode
      patchMode(m, { fetching: false })
      const err = (r as { error?: string }).error
      const stopped = (r as { stopped?: boolean }).stopped
      if (m !== mode.value) return
      if (err && !stopped) {
        ElMessage.error(err)
      } else if (typeof r.count === 'number' && !err) {
        const works = r.workCount ?? r.count
        const suffix = works !== r.count ? `（${r.count} 个文件）` : ''
        ElMessage.success(`${MODE_LABEL[m]}获取完成：获取到 ${works} 个作品${suffix}`)
        refreshUsers()
        if (settings.value?.autoSelectAfterFetch) {
          setTimeout(() => tableRef.value?.selectAll(), 60)
        }
      }
    }),
  )

  unlisteners.push(
    await onDownloadDone((d) => {
      const m = (d.mode || mode.value) as FetchMode
      patchMode(m, { downloading: false, lastDownload: d })
      if (m !== mode.value) return
      const reusePart = d.reused ? `（复用 ${d.reused}）` : ''
      if (d.stopped) {
        ElMessage.info(`已停止：成功 ${d.ok}${reusePart}，跳过 ${d.skipped}，失败 ${d.failed}`)
      } else if (d.failed > 0) {
        ElMessage.warning(`完成：成功 ${d.ok}${reusePart}，跳过 ${d.skipped}，失败 ${d.failed}`)
      } else {
        ElMessage.success(`下载完成：成功 ${d.ok}${reusePart}，跳过 ${d.skipped}`)
      }
      if (!d.stopped && d.ok > 0 && settings.value?.openFolderOnDone) {
        void api.openDownloadRoot().catch(() => {})
      }
    }),
  )

  // 恢复后端状态（切页回来 / 热重载）
  const resync = async () => {
    const snap = await api.getRuntime().catch(() => null)
    if (snap) {
      const { applyRuntime } = await import('@/stores/app')
      applyRuntime(snap)
    }
  }
  await resync()

  // 从托盘恢复时再同步一次：隐藏期间 WebView 可能被节流，
  // 事件未必全部到达，恢复后要以后端状态为准。
  unlisteners.push(await onWindowFocused(() => void resync()))
})

onUnmounted(() => {
  unlisteners.forEach((fn) => fn())
})

async function doFetch() {
  if (MODE_INPUT_READONLY[mode.value]) patchMode(mode.value, { url: '' })
  const u = st.value.url.trim()
  if (!u && !MODE_ALLOW_SELF[mode.value]) {
    ElMessage.warning(MODE_HINT[mode.value])
    return
  }
  logs.value = []
  searchQuery.value = ''
  resetMode(mode.value)
  selectedIds.value = []
  const pickedFolder =
    mode.value === 'collect' && selectedFolderId.value
      ? collectFolders.value.find((f) => f.id === selectedFolderId.value)
      : undefined
  try {
    await api.startFetch(u, mode.value, {
      onlyUpdates: onlyUpdates.value && !pickedFolder,
      collectsId: pickedFolder?.id ?? '',
      collectsName: pickedFolder?.name ?? '',
    })
    patchMode(mode.value, { fetching: true, url: u })
  } catch (e) {
    ElMessage.error((e as Error).message)
  }
}

async function doStopFetch() {
  await api.stopFetch(mode.value).catch(() => {})
  ElMessage.info('已请求停止获取')
}

async function doDownload() {
  try {
    const res = await api.startDownload(mode.value, selectedIds.value)
    if (res.downloading) {
      patchMode(mode.value, {
        downloading: true,
        lastDownload: null,
        progress: {
          mode: mode.value,
          completed: 0,
          total: selectedIds.value.length,
        },
      })
      ElMessage.info('已开始下载，下载期间无法切换页面')
    }
  } catch (e) {
    ElMessage.error((e as Error).message)
  }
}

async function doRetryDownload(ids: string[]) {
  if (!ids.length || downloading.value || fetching.value) return
  try {
    const res = await api.startDownload(mode.value, ids)
    if (res.downloading) {
      patchMode(mode.value, {
        downloading: true,
        lastDownload: null,
        progress: {
          mode: mode.value,
          completed: 0,
          total: ids.length,
        },
      })
      ElMessage.info(`已开始重试 ${ids.length} 个作品`)
    }
  } catch (e) {
    ElMessage.error((e as Error).message)
  }
}

async function doStopDownload() {
  if (stopping.value) return
  stopping.value = true
  await api.stopDownload(mode.value).catch(() => {})
  ElMessage.info('正在停止下载…')
}

/**
 * 导出后的提示框。
 *
 * 两个导出都是「写一个文件」，所以按钮统一是「打开文件夹」：打开文件所在目录
 * （能选中文件时一并选中），而不是直接打开文件。Excel 直接打开会拉起
 * Excel/WPS 进程，直链文本直接打开会弹出「选择打开方式」，都不是用户想要的。
 */
function alertExported(title: string, path: string) {
  ElMessageBox.alert(path, title, {
    confirmButtonText: '打开文件夹',
    callback: () => api.revealPath(path).catch(() => {}),
  })
}

async function doExportUrls() {
  try {
    const r = await api.exportUrls(mode.value)
    alertExported('直链已导出', r.path)
  } catch (e) {
    ElMessage.error((e as Error).message)
  }
}

async function doExportExcel() {
  try {
    const r = await api.exportExcel(mode.value)
    alertExported('Excel 已导出', r.path)
  } catch (e) {
    ElMessage.error((e as Error).message)
  }
}

/**
 * 双击作品：在浏览器里打开作品页。
 *
 * 为什么不直接打开视频直链：url_list 里那三条是**同一个文件**的三个 CDN 节点
 * （路径、码率都相同，只是域名不同），并不构成「分辨率不同」。而 CDN 节点带
 * 防盗链——不开 Referer 直接打开会被 403，其中 `v26-web.douyinvod.com` 与
 * `/aweme/v1/play/`（它会 302 到 v26-web）在浏览器里裸开都是 403。程序没法
 * 替系统浏览器加 Referer，所以预览走作品页：恒 200，且带播放器、评论、合集。
 * 直链仍然用于下载与导出，那两处是自己发请求，可以带 Referer。
 */
/**
 * 双击作品：用系统浏览器直接播放视频。
 *
 * 优先用 `row.playUrl`（`/aweme/v1/play/?video_id=…&file_id=…` 形态）。
 * 这个地址会 302 到带签名的 CDN 地址，跳转后的目标允许无 Referer 访问，
 * 浏览器从地址栏打开就能播；而 url_list 里的裸 CDN 地址是另一套节点，
 * 其中 `-web` 那类有 Referer 防盗链，浏览器裸开必然 403。
 *
 * `row.url` 作为后备（部分作品没有 play 形态）；图集两者都没有，退回作品页。
 * 带 `probe` 让后端在打开前验一次可达性，异常时可以自动换节点。
 */
/**
 * 双击或右键「预览作品」：在软件内居中弹窗直接播放/查看，不跳外部浏览器。
 * 列表顺序与当前表格筛选结果保持一致，方便按左右键连续切换。
 */
function doPreview(row: TaskRow) {
  const list = tableRef.value?.getVisibleRows() ?? tasks.value
  const idx = list.findIndex((r) => r.id === row.id)
  if (idx >= 0) {
    previewRows.value = list
    previewIndex.value = idx
  } else {
    previewRows.value = [row]
    previewIndex.value = 0
  }
  previewVisible.value = true
}

/** 兜底动作：在系统浏览器打开（弹窗右上角与右键菜单均提供）。 */
async function doOpenInBrowser(row: TaskRow) {
  const page = row.awemeId ? `https://www.douyin.com/video/${row.awemeId}` : ''
  const link = row.playUrl || row.url || page
  if (!link) {
    ElMessage.warning('这条作品没有可用的链接')
    return
  }
  try {
    await api.openExternal(link, !row.playUrl && !!row.url, page)
  } catch (e) {
    ElMessage.error((e as Error).message)
  }
}

async function doClear() {
  try {
    await ElMessageBox.confirm('确定清空当前列表？', '确认', { type: 'warning' })
    await api.clearTasks(mode.value)
    searchQuery.value = ''
    resetMode(mode.value)
    selectedIds.value = []
  } catch {
    /* 取消 */
  }
}

/** 用户列表增删后立刻持久化，并同步到全局设置 */
async function onUsersChanged(list: UserEntry[]) {
  if (!settings.value) return
  settings.value = { ...settings.value, users: list }
  await api.saveSettings(settings.value).catch((e) =>
    ElMessage.error(`保存用户列表失败：${(e as Error).message}`),
  )
}

/**
 * 后端抓取成功后会把它自己记进用户列表并落盘，
 * 这里在抓取结束时重新拉一次设置，让抽屉立刻看到新用户。
 */
/**
 * 批量获取启动后同步前端状态：
 * 清空列表并置 fetching=true，使「停止获取」按钮可用。
 */
async function onBatchStarted() {
  searchQuery.value = ''
  resetMode(mode.value)
  selectedIds.value = []
  logs.value = []
  patchMode(mode.value, { fetching: true })
  refreshUsers()
}

/** 从用户列表里单个获取：把链接填进输入框再走正常流程 */
async function onFetchOneUser(link: string) {
  url.value = link
  await doFetch()
  usersVisible.value = false
}

async function refreshUsers() {
  const s = await api.getSettings().catch(() => null)
  if (s) settings.value = s
}

/** 打开用户列表抽屉。单作品模式没有用户列表，提示而不是静默无反应。 */
function openUsers() {
  if (!showUserList.value) {
    ElMessage.info('单作品模式不需要用户列表，请粘贴作品链接')
    return
  }
  usersVisible.value = true
}

const lastLog = computed(() => logs.value[logs.value.length - 1])

/**
 * 右下角显示的用户名。
 * 抓取一开始后端就把昵称推过来了，所以这里在 fetching 期间也有值；
 * 若还没拿到（极短的请求），退回显示上次的结果昵称。
 */
const userLabel = computed(() => summary.value.nickname || '')
/** 按唯一 awemeId 计算真实作品数（图集多图算 1 个作品） */
const totalWorkCount = computed(() => {
  if (!tasks.value.length) return summary.value.workCount || summary.value.count || 0
  const s = new Set<string>()
  for (const r of tasks.value) s.add(r.awemeId || r.id)
  return s.size
})
const countLabel = computed(() => {
  const total = totalWorkCount.value
  if (!total) return ''
  if (tasks.value.length > 0 && visibleCount.value < tasks.value.length) {
    return `筛选 ${visibleCount.value} 个文件 / 共 ${total} 个作品`
  }
  if (tasks.value.length > total) {
    return `共 ${total} 个作品（${tasks.value.length} 个文件）`
  }
  return `共 ${total} 个作品`
})
</script>

<template>
  <div class="download-view">
    <UrlBar
      v-model:url="url"
      v-model:only-updates="onlyUpdates"
      v-model:folder-id="selectedFolderId"
      :mode="mode"
      :fetching="fetching"
      :locked="locked"
      :folders="collectFolders"
      :folders-loading="foldersLoading"
      @fetch="doFetch"
      @stop="doStopFetch"
      @open-users="openUsers"
      @refresh-folders="loadCollectFolders(false)"
    />

    <ActionBar
      v-model:search="searchQuery"
      v-model:view-mode="viewMode"
      :has-tasks="hasTasks"
      :downloading="downloading"
      :stopping="stopping"
      :fetching="fetching"
      :selected-count="selectedIds.length"
      :locked="locked && !downloading"
      @select-all="tableRef?.selectAll()"
      @invert="tableRef?.invert()"
      @clear="doClear"
      @export-urls="doExportUrls"
      @export-excel="doExportExcel"
      @download="doDownload"
      @stop="doStopDownload"
    />

    <TaskTable
      ref="tableRef"
      :rows="tasks"
      :mode="mode"
      :view-mode="viewMode"
      :search="searchQuery"
      :disabled="downloading"
      @update:selected="(ids) => (selectedIds = ids)"
      @update:visible-count="(n) => (visibleCount = n)"
      @preview="doPreview"
      @row-contextmenu="(row) => (contextRow = row)"
    />

    <!-- 状态行：抓取中显示进度，空闲时显示最后一条日志 -->
    <div class="status-strip" @click="logVisible = true">
      <template v-if="fetching">
        <el-icon class="is-loading"><Loading /></el-icon>
        <span>正在获取{{ MODE_LABEL[mode] }}… 已获取 {{ totalWorkCount }} 个作品</span>
      </template>
      <template v-else>
        <el-icon><Document /></el-icon>
        <span class="log-text">{{ lastLog ? lastLog.text : '日志' }}</span>
      </template>
      <div class="spacer" />
      <!-- 右下角：当前用户名 + 数量。抓取中也显示（昵称在分页前就到了） -->
      <span v-if="userLabel" class="user-label">
        <el-icon :size="13"><User /></el-icon>
        {{ userLabel }}
      </span>
      <span v-if="countLabel" class="text-muted">{{ countLabel }}</span>
      <span v-else-if="fetching && tasks.length" class="text-muted">
        已取 {{ tasks.length }} 个
      </span>
    </div>

    <ProgressBar :state="st" @open-detail="detailVisible = true" />

    <DownloadDrawer
      v-model:visible="detailVisible"
      :state="st"
      :downloading="downloading"
      @retry="doRetryDownload"
    />

    <PreviewDialog
      v-model:visible="previewVisible"
      v-model:index="previewIndex"
      :rows="previewRows"
      @open-browser="doOpenInBrowser"
    />

    <!-- 作品列表页专属右键菜单；其它页面由组件内部判断后不替换默认行为 -->
    <ContextMenu
      :enabled="true"
      :disabled="!hasTasks || downloading"
      :row="contextRow"
      @preview="doPreview"
      @open-browser="doOpenInBrowser"
      @clear="doClear"
      @select-all="tableRef?.selectAll()"
      @invert="tableRef?.invert()"
    />

    <UserListDrawer
      ref="userDrawerRef"
      v-model:visible="usersVisible"
      :users="settings?.users ?? []"
      :fetching="fetching"
      :mode="mode"
      @update:users="onUsersChanged"
      @fetched="onBatchStarted"
      @fetch-one="onFetchOneUser"
    />

    <el-drawer v-model="logVisible" title="运行日志" size="460px">
      <div class="log-list">
        <div v-for="(l, i) in logs" :key="i" class="log-item" :class="l.level">
          <span class="mono log-time">{{ l.at }}</span>
          <span class="selectable">{{ l.text }}</span>
        </div>
        <el-empty v-if="!logs.length" description="暂无日志" :image-size="60" />
      </div>
    </el-drawer>
  </div>
</template>

<style scoped>
.download-view {
  display: flex;
  flex-direction: column;
  gap: 10px;
  height: 100%;
  min-height: 0;
}

.status-strip {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: #606266;
  cursor: pointer;
  flex: 0 0 auto;
  padding: 0 2px;
  min-height: 18px;
}

.status-strip:hover {
  color: #409eff;
}

.log-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 42%;
}

.spacer {
  flex: 1;
}

.user-label {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  color: #303133;
  font-weight: 500;
  max-width: 180px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.log-list {
  font-size: 12px;
}

.log-item {
  display: flex;
  gap: 8px;
  padding: 3px 0;
  border-bottom: 1px solid #f2f6fc;
  line-height: 1.5;
}

.log-item.error {
  color: #f56c6c;
}

.log-item.warn {
  color: #e6a23c;
}

.log-time {
  color: #c0c4cc;
  flex: 0 0 auto;
}
</style>
