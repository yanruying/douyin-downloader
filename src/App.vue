<script setup lang="ts">
// 应用外壳：侧栏 + 内容 + 关闭流程。
//
// 窗口关闭流程：
//   Rust 拦截 closeRequested 后 emit `window:close-request`，由此处决策：
//   有任务在跑则先确认，确认后停止任务再退出；无任务则询问退出或最小化到托盘。
//   已启用 closeToTray 时跳过询问，直接隐藏。

import { onMounted, onUnmounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import { ElMessage, ElMessageBox } from 'element-plus'
import { api } from '@/api/ipc'
import {
  onAccounts,
  onCloseRequest,
  onCollectFolders,
  onCookieStatus,
  onDownloadDone,
  onDownloadItems,
  onFetchPage,
  onFetchDone,
  onFollowing,
  onLog,
  onProfile,
  onProgress,
  onSpeed,
} from '@/api/events'
import {
  accounts,
  activeAccount,
  anyDownloading,
  appDir,
  appendTasks,
  applyAccounts,
  applyCollectFolders,
  applyDownloadItems,
  applyRuntime,
  cookieStatus,
  downloadBase,
  globalSpeed,
  modes,
  patchMode,
  profile,
  settings,
} from '@/stores/app'
import type { CloseRequest, CookieStatus, DownloadSummary, FetchMode, LogEvent, ProfileInfo } from '@/types/models'
import { blockContextMenu } from '@/utils/contextmenu'
import SideBar from '@/components/SideBar.vue'
import CookieDialog from '@/components/CookieDialog.vue'
import CloseDialog from '@/components/CloseDialog.vue'

const router = useRouter()
const loginVisible = ref(false)
const unlisteners: Array<() => void> = []
/** 正在退出：忽略后续关闭事件 */
const quitting = ref(false)

/**
 * 全局禁用 WebView 默认右键菜单。
 *
 * 桌面应用里「后退 / 刷新 / 另存为 / 检查」都没有意义，而且会挡住自绘菜单。
 * 必须挂在最外层：作品列表页的 ContextMenu 只在那个页面存在，设置页、
 * 关于页没有人拦就还是系统菜单。
 *
 * 输入框、文本域、可编辑区和 `.selectable` 一律放行 —— 没有系统菜单就没法粘贴、
 * 全选路径，那些地方保留是有必要的。
 */
function onGlobalContextMenu(e: MouseEvent) {
  if (blockContextMenu(e.target as HTMLElement | null)) e.preventDefault()
}

async function refreshCookiesInBackground() {
  if (!accounts.value.length) return
  const s = await api.checkCookie().catch(() => null)
  if (!s) return
  cookieStatus.value = s.status
  profile.value = s.profile
  applyAccounts(s.accounts)
  if (s.status === 'expired') ElMessage.warning('Cookie 已过期，请重新登录')
}

async function boot() {
  const init = await api.initApp().catch((e) => {
    ElMessage.error(`初始化失败：${(e as Error).message}`)
    return null
  })
  if (!init) return
  settings.value = init.settings
  appDir.value = init.appDir
  downloadBase.value = init.downloadBase
  cookieStatus.value = init.cookieStatus
  profile.value = init.profile
  applyRuntime(init.modes)
  applyAccounts(init.accounts)
  if (init.legacyImported) ElMessage.success('已从旧版配置导入')
  const startPage = init.settings.defaultStartPage
  if (startPage && startPage !== 'post' && router.currentRoute.value.path === '/' && !router.currentRoute.value.query.mode) {
    if (startPage === 'downloaded') void router.replace('/downloaded')
    else void router.replace({ path: '/', query: { mode: startPage } })
  }
  // 本地快照已秒开渲染；联网校验 Cookie 与刷新头像放到后台异步执行，绝不阻塞界面或关闭窗口
  void refreshCookiesInBackground()
}

onMounted(async () => {
  window.addEventListener('contextmenu', onGlobalContextMenu)

  // 最优先注册关闭与全局事件监听：即使开 VPN / 网络极慢，点击关闭按钮也能立刻响应
  unlisteners.push(await onCloseRequest(handleCloseRequest))
  unlisteners.push(await onSpeed((s) => (globalSpeed.value = s.bytesPerSec)))
  unlisteners.push(await onCookieStatus((s: CookieStatus) => (cookieStatus.value = s)))
  unlisteners.push(await onProfile((p: ProfileInfo) => (profile.value = p)))
  unlisteners.push(await onAccounts((list) => applyAccounts(list)))

  // 这些事件全局都要更新 store，页面组件只负责展示自己那一份
  unlisteners.push(await onFetchPage((p) => appendTasks(p.mode as FetchMode, p.tasks)))
  unlisteners.push(
    await onCollectFolders((e) => applyCollectFolders(e.mode as FetchMode, e.map)),
  )
  unlisteners.push(
    await onFetchDone((r) => {
      const m = (r.mode ?? 'post') as FetchMode
      if (modes.value[m]) patchMode(m, { fetching: false })
    }),
  )
  unlisteners.push(
    await onProgress((p) => {
      const m = p.mode as FetchMode
      if (modes.value[m]) patchMode(m, { progress: p })
    }),
  )
  unlisteners.push(
    await onDownloadDone((d: DownloadSummary) => {
      const m = (d.mode || 'post') as FetchMode
      if (modes.value[m]) patchMode(m, { downloading: false, lastDownload: d })
    }),
  )
  unlisteners.push(await onDownloadItems((ev) => applyDownloadItems(ev)))
  unlisteners.push(await onLog((e: LogEvent) => void e))

  // 关注列表更新后 settings 里的缓存变了，其它地方（侧栏、设置页）也要看到
  unlisteners.push(
    await onFollowing(() => {
      api.getSettings().then((s) => (settings.value = s)).catch(() => {})
    }),
  )

  await boot()

  // 定时复查 Cookie：过期时头像自动变回登录按钮。
  // 按账号数量判断而不是 settings.cookie —— 多账号时当前那条失效
  // 不代表其它账号也失效，仍需整体复查一遍。
  const timer = window.setInterval(() => {
    void refreshCookiesInBackground()
  }, 10 * 60 * 1000)
  onUnmounted(() => window.clearInterval(timer))
})

onUnmounted(() => {
  window.removeEventListener('contextmenu', onGlobalContextMenu)
  unlisteners.forEach((fn) => fn())
})

const closeVisible = ref(false)
const closeBusy = ref(false)
const closeDownloading = ref(false)

async function handleCloseRequest(req: CloseRequest) {
  if (quitting.value || closeVisible.value) return

  // 隐藏窗口不终止任务：后端继续下载，从托盘恢复后可见
  if (settings.value?.closeToTray) {
    await hideToTray()
    ElMessage.success('已最小化到任务栏，下载继续，点击托盘图标可恢复')
    return
  }

  closeBusy.value = req.busy
  closeDownloading.value = req.downloading
  closeVisible.value = true
}

/** 关闭对话框动作：仅在勾选「记住我的选择」时才修改 closeToTray 设置 */
async function onCloseAction(kind: 'tray' | 'quit', remember: boolean) {
  if (kind === 'tray') {
    if (remember) await persistCloseToTray(true)
    await hideToTray()
    ElMessage.success(
      closeBusy.value
        ? '已最小化到系统托盘，任务继续运行，点击托盘图标可恢复'
        : '已最小化到系统托盘，点击托盘图标可恢复',
    )
    return
  }
  if (remember) await persistCloseToTray(false)
  await doQuit()
}

async function persistCloseToTray(v: boolean) {
  if (!settings.value) return
  settings.value.closeToTray = v
  await api.saveSettings(settings.value).catch(() => {})
}

/** 隐藏窗口到托盘（通过后端命令，避免前端直接操作窗口 API） */
async function hideToTray() {
  const { invoke } = await import('@tauri-apps/api/core')
  await invoke('hide_to_tray').catch(() => {})
}

async function doQuit() {
  quitting.value = true
  await api.stopAll().catch(() => {})
  const { invoke } = await import('@tauri-apps/api/core')
  await invoke('quit_app').catch(() => {})
}

function onLoginSaved() {
  api.getSettings().then((v) => (settings.value = v))
  api.checkCookie().then((s) => {
    cookieStatus.value = s.status
    profile.value = s.profile
    applyAccounts(s.accounts)
  })
}

/** 切换当前账号：后端重启抓取入口都按 active 账号走 */
async function doSwitchAccount(id: string) {
  if (anyDownloading.value) {
    ElMessage.warning('任务进行中，请先停止后再切换账号')
    return
  }
  try {
    applyAccounts(await api.switchAccount(id))
    ElMessage.success(`已切换到 ${activeAccount.value?.nickname || '该账号'}`)
  } catch (e) {
    ElMessage.error((e as Error).message)
  }
}

/** 删除指定账号（已二次确认），删的是当前账号时后端会自动切到下一条 */
async function doRemoveAccount(id: string) {
  if (anyDownloading.value) {
    ElMessage.warning('任务进行中，请先停止后再删除账号')
    return
  }
  const target = accounts.value.find((a) => a.id === id)
  const name = target?.nickname || '该账号'
  const isCurrent = !!target?.active
  const others = accounts.value.length - 1
  const tail = isCurrent && others > 0
    ? `它是当前账号，删除后会自动切换到其余 ${others} 个账号之一。`
    : '删除后需要重新扫码才能加回来，已下载的文件不受影响。'
  try {
    await ElMessageBox.confirm(`确定删除账号「${name}」吗？${tail}`, '删除账号', {
      type: 'warning',
      confirmButtonText: '删除',
      cancelButtonText: '取消',
      confirmButtonClass: 'el-button--danger',
    })
  } catch {
    return
  }
  try {
    applyAccounts(await api.removeAccount(id))
    ElMessage.success(`已删除账号「${name}」`)
  } catch (e) {
    ElMessage.error((e as Error).message)
  }
}

async function doLogout() {
  if (anyDownloading.value) {
    ElMessage.warning('下载进行中，无法退出登录')
    return
  }
  const me = activeAccount.value
  const others = accounts.value.length - 1
  const tip = others > 0
    ? `将移除当前账号「${me?.nickname || '当前账号'}」，并自动切换到其余 ${others} 个账号之一。`
    : '退出后需要重新扫码登录，已下载的文件不受影响。'
  try {
    await ElMessageBox.confirm(tip, '退出登录', {
      type: 'warning',
      confirmButtonText: '退出',
      cancelButtonText: '取消',
    })
  } catch {
    return
  }
  await api.logout().catch(() => {})
  // 退出只移除当前账号：其它账号还在，状态必须以后端为准重新拉一次
  const s = await api.checkCookie().catch(() => null)
  if (s) {
    cookieStatus.value = s.status
    profile.value = s.profile
    applyAccounts(s.accounts)
  }
  api.getSettings().then((v) => (settings.value = v))
  ElMessage.success(others > 0 ? '已退出该账号' : '已退出登录')
}
</script>

<template>
  <div class="app-shell">
    <SideBar
      @login="loginVisible = true"
      @logout="doLogout"
      @switch-account="doSwitchAccount"
      @remove-account="doRemoveAccount"
    />

    <div class="main-column">
      <main class="content">
        <router-view />
      </main>
    </div>

    <CookieDialog v-model:visible="loginVisible" @saved="onLoginSaved" />

    <CloseDialog
      v-model="closeVisible"
      :busy="closeBusy"
      :downloading="closeDownloading"
      @action="onCloseAction"
    />
  </div>
</template>

<style scoped>
.app-shell {
  display: grid;
  grid-template-columns: 84px minmax(0, 1fr);
  height: 100vh;
  overflow: hidden;
  background: #f5f7fa;
}

.main-column {
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
}

.content {
  flex: 1;
  min-height: 0;
  padding: 12px;
  overflow: hidden;
}
</style>
