<script setup lang="ts">
// 用户抽屉：两个标签页。
//
//   历史记录 —— 手动添加 / 抓取过的作者，保存在本地 SQLite data.db 中（不设上限）。
//   关注列表 —— 当前登录账号关注的人，由后端按账号缓存，可整体刷新。
//
// 两页共用同一张表格的交互（勾选、双击开主页、批量获取），差异集中在：
//   - 历史记录有「添加用户」与「删除」，关注列表只有「更新列表」；
//   - 从关注列表发起的批量获取不写回历史记录（remember: false）。

import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { ElMessage, ElMessageBox } from 'element-plus'
import type { FetchMode, UserEntry } from '@/types/models'
import { api } from '@/api/ipc'
import { onFollowingProgress } from '@/api/events'
import { extractLink } from '@/utils/link'
import { matchesQuery } from '@/utils/pinyin'
import { activeAccount, followingUsers, settings } from '@/stores/app'

const props = defineProps<{
  users: UserEntry[]
  fetching: boolean
  mode: FetchMode
}>()

const visible = defineModel<boolean>('visible', { default: false })

const emit = defineEmits<{
  'update:users': [users: UserEntry[]]
  fetched: []
  /** 单个用户获取：必须在这里声明，否则 Vue 会把 emit 丢弃（链接也就丢了） */
  'fetch-one': [link: string]
}>()

type Tab = 'history' | 'following'
const tab = ref<Tab>('history')

const list = ref<UserEntry[]>([])
const checked = ref<UserEntry[]>([])
const name = ref('')
const linkInput = ref('')
const historySearch = ref('')
const followingSearch = ref('')
const batchRunning = ref(false)
const adding = ref(false)
const refreshing = ref(false)
const updating = ref(false)
const followProgress = ref<{ loaded: number; total: number } | null>(null)
let unlistenFollowProg: (() => void) | null = null

onMounted(async () => {
  unlistenFollowProg = await onFollowingProgress((p) => {
    followProgress.value = p
  })
})

onUnmounted(() => {
  unlistenFollowProg?.()
  unlistenFollowProg = null
})

watch(
  () => props.users,
  (v) => {
    list.value = v.map((u) => ({ ...u }))
  },
  { immediate: true, deep: true },
)

// 关注列表来自后端缓存（store 里已按当前账号过滤），这里只做浅拷贝供表格用
const followingList = ref<UserEntry[]>([])
watch(
  followingUsers,
  (v) => {
    followingList.value = v.map((u) => ({ ...u }))
    checked.value = []
  },
  { immediate: true, deep: true },
)

/** 当前页未筛选的全部行 */
const baseRows = computed(() => (tab.value === 'history' ? list.value : followingList.value))
const activeSearch = computed(() =>
  (tab.value === 'history' ? historySearch.value : followingSearch.value).trim().toLowerCase(),
)
/** 当前页显示的行（支持按昵称、汉字拼音首字母或 secUid 搜索） */
const rows = computed(() => {
  const q = activeSearch.value
  if (!q) return baseRows.value
  return baseRows.value.filter(
    (u) => matchesQuery(u.username, q) || u.secUid.toLowerCase().includes(q),
  )
})

const canBatch = computed(
  () => checked.value.length > 0 && !props.fetching && !batchRunning.value,
)

function commit() {
  emit(
    'update:users',
    list.value.map((u) => ({ ...u })),
  )
}

/**
 * 添加用户：抽 sec_uid → 查最新昵称 → 入库。
 *
 * 重复添加同一 sec_uid 时**不拒绝**，而是就地更新昵称/覆盖手填备注。
 * 原实现先做去重判断再查昵称，导致「用户改名后再添加」永远被拦下，
 * 列表里一直留着过期昵称——而昵称正是用来区分用户的唯一信息。
 */
async function addUser() {
  const link = extractLink(linkInput.value, 'post')
  const sec = extractSecUid(link)
  if (!sec) {
    ElMessage.warning('没能从这段内容里识别出主页链接')
    return
  }

  const existingIdx = list.value.findIndex((u) => u.secUid === sec)
  const manualName = name.value.trim()

  // 自动拉最新昵称：用户可能粘贴很久以前的链接，或手写错名字。
  // 查询失败不阻断添加，退回手填名称；手填也没有就沿用列表里的旧值。
  adding.value = true
  let fetched = ''
  let failedMsg = ''
  try {
    const p = await api.lookupProfile(sec)
    fetched = p.nickname || ''
  } catch (e) {
    failedMsg = (e as Error).message
  } finally {
    adding.value = false
  }

  if (existingIdx >= 0) {
    // 已存在：用最新昵称覆盖；拉取失败则保留手填，再退回原值
    const prev = list.value[existingIdx]
    const next = fetched || manualName || prev.username
    list.value[existingIdx] = { username: next || '未命名', secUid: sec }
    if (fetched && fetched !== prev.username) {
      ElMessage.success(`已更新昵称：${prev.username} → ${fetched}`)
    } else {
      ElMessage.info('该用户已在列表中，已刷新信息')
    }
  } else {
    if (failedMsg) {
      ElMessage.warning(`未能获取用户名，先用手填名称：${failedMsg}`)
    }
    list.value.push({
      username: fetched || manualName || '未命名',
      secUid: sec,
    })
  }

  name.value = ''
  linkInput.value = ''
  commit()
}

/// 批量刷新所有已保存用户的昵称。
async function refreshAllNames() {
  if (!list.value.length) {
    ElMessage.info('列表为空')
    return
  }
  refreshing.value = true
  let changed = 0
  let failed = 0
  try {
    for (let i = 0; i < list.value.length; i++) {
      const u = list.value[i]
      try {
        const p = await api.lookupProfile(u.secUid)
        if (p.nickname && p.nickname !== u.username) {
          list.value[i] = { ...u, username: p.nickname }
          changed += 1
        }
      } catch {
        failed += 1
      }
      // 逐个查询之间留间隔，降低触发风控的概率
      await new Promise((r) => setTimeout(r, 300))
    }
    commit()
    if (changed) ElMessage.success(`已更新 ${changed} 个昵称`)
    else ElMessage.info('所有昵称都是最新的')
    if (failed) ElMessage.warning(`${failed} 个用户查询失败（可能触发风控，稍后再试）`)
  } finally {
    refreshing.value = false
  }
}

function extractSecUid(url: string): string {
  const m = url.match(/\/user\/([A-Za-z0-9_\-.]+)/)
  if (m) return m[1]
  const raw = url.match(/(MS4wLjAB[A-Za-z0-9_-]+)/)
  return raw ? raw[1] : ''
}

async function removeUser(u: UserEntry) {
  try {
    await ElMessageBox.confirm(`确定删除「${u.username}」？`, '确认', { type: 'warning' })
    const idx = list.value.findIndex((x) => x.secUid === u.secUid)
    if (idx >= 0) {
      list.value.splice(idx, 1)
      commit()
    }
  } catch {
    /* 取消 */
  }
}

/**
 * 更新关注列表：
 * - incremental = true（快速同步）：遇到连续 2 页全在本地缓存里即停，把新关注合并到顶部（新增几人约 1 秒）。
 * - incremental = false（完整刷新）：全量重抓并覆盖本地缓存（剔除已取关的人）。
 */
async function updateFollowing(incremental = true) {
  if (!activeAccount.value) {
    ElMessage.warning('请先登录抖音账号')
    return
  }
  updating.value = true
  followProgress.value = { loaded: 0, total: -1 }
  try {
    const useFast = incremental && followingList.value.length > 0
    const g = await api.refreshFollowing(useFast)
    followingList.value = g.users.map((u) => ({ ...u }))
    checked.value = []
    // 关注列表缓存存在 SQLite 里，重新拉一次让 store 与后端一致
    const s = await api.getSettings().catch(() => null)
    if (s) settings.value = s
    if (g.users.length) {
      ElMessage.success(
        useFast
          ? `关注列表已快速同步：共 ${g.users.length} 个`
          : `关注列表已完整刷新：${g.users.length} 个`,
      )
    } else {
      ElMessage.info('该账号没有关注任何人，或列表不公开')
    }
  } catch (e) {
    ElMessage.error((e as Error).message)
  } finally {
    updating.value = false
    followProgress.value = null
  }
}

async function stopUpdateFollowing() {
  await api.stopFollowing().catch(() => {})
  ElMessage.info('已请求停止更新关注列表')
}

/** 批量获取：交给后端串行抓取，结果合并到当前页面 */
async function batchFetch() {
  if (!canBatch.value) return
  const urls = checked.value.map((u) => `https://www.douyin.com/user/${u.secUid}`)
  batchRunning.value = true
  try {
    // 关注列表里的人不进历史记录：本来就在关注列表里，重复一份没有意义
    await api.batchFetch(urls, props.mode, tab.value === 'history')
    ElMessage.success(`已开始批量获取 ${urls.length} 个用户`)
    emit('fetched')
    visible.value = false
  } catch (e) {
    ElMessage.error((e as Error).message)
  } finally {
    batchRunning.value = false
  }
}

function fetchOne(u: UserEntry) {
  if (!u.secUid) return
  emit('fetch-one', `https://www.douyin.com/user/${u.secUid}`)
}

/** 双击行：在系统浏览器里打开该用户主页 */
async function openHome(u: UserEntry) {
  if (!u.secUid) return
  try {
    await api.openExternal(`https://www.douyin.com/user/${u.secUid}`)
  } catch (e) {
    ElMessage.error((e as Error).message)
  }
}

function onTabChange() {
  checked.value = []
}

defineExpose({ fetchOne })
</script>

<template>
  <el-drawer v-model="visible" title="用户" size="460px">
    <el-tabs v-model="tab" class="user-tabs" @tab-change="onTabChange">
      <el-tab-pane label="历史记录" name="history" />
      <el-tab-pane label="关注列表" name="following" />
    </el-tabs>

    <div v-if="tab === 'history'" class="add-row">
      <el-input v-model="name" placeholder="备注（可选）" class="name-input" />
      <el-input
        v-model="linkInput"
        placeholder="粘贴主页链接或分享文案"
        class="url-input"
        @keyup.enter="addUser"
      />
      <el-button type="primary" :loading="adding" @click="addUser">添加</el-button>
    </div>

    <div v-else class="hint-row">
      <span class="text-muted">
        {{ activeAccount ? `${activeAccount.nickname || '当前账号'} 关注的人` : '未登录' }}
      </span>
      <span v-if="updating && followProgress" class="follow-prog mono">
        已获取 {{ followProgress.loaded }}<template v-if="followProgress.total > 0"> / {{ followProgress.total }}</template> 人
      </span>
    </div>

    <div class="search-row">
      <el-input
        v-if="tab === 'history'"
        v-model="historySearch"
        placeholder="搜索历史用户昵称 / secUid"
        clearable
        size="small"
      >
        <template #prefix>
          <el-icon><Search /></el-icon>
        </template>
      </el-input>
      <el-input
        v-else
        v-model="followingSearch"
        placeholder="搜索关注用户昵称 / secUid"
        clearable
        size="small"
      >
        <template #prefix>
          <el-icon><Search /></el-icon>
        </template>
      </el-input>
    </div>

    <el-table
      v-if="rows.length"
      class="user-table"
      :data="rows"
      border
      height="calc(100vh - 320px)"
      @selection-change="(v: UserEntry[]) => (checked = v)"
      @row-dblclick="openHome"
    >
      <el-table-column type="selection" width="46" />
      <el-table-column prop="username" label="用户名" min-width="180" show-overflow-tooltip />
      <el-table-column label="操作" width="112" align="center">
        <template #default="{ row }">
          <el-button link type="primary" :disabled="fetching" @click="fetchOne(row)">
            获取
          </el-button>
          <el-button
            v-if="tab === 'history'"
            link
            type="danger"
            @click="removeUser(row)"
          >
            删除
          </el-button>
        </template>
      </el-table-column>
    </el-table>

    <el-empty
      v-else
      :description="
        activeSearch
          ? '没有匹配的用户'
          : tab === 'history'
            ? '还没有保存的用户'
            : '还没有关注列表，点下方「更新列表」获取'
      "
      :image-size="80"
    />

    <template #footer>
      <div class="footer">
        <span class="text-muted">
          {{ activeSearch ? `筛选 ${rows.length} / 共 ${baseRows.length} 个` : `共 ${rows.length} 个` }}
        </span>
        <div class="spacer" />
        <el-button
          v-if="tab === 'history'"
          :disabled="!list.length || refreshing"
          :loading="refreshing"
          @click="refreshAllNames"
        >
          刷新昵称
        </el-button>
        <template v-else>
          <el-button
            v-if="updating"
            type="danger"
            plain
            @click="stopUpdateFollowing"
          >
            停止
          </el-button>
          <template v-else>
            <el-button
              v-if="followingList.length > 0"
              :disabled="fetching"
              @click="updateFollowing(false)"
            >
              完整刷新
            </el-button>
            <el-button
              :disabled="fetching"
              @click="updateFollowing(true)"
            >
              {{ followingList.length > 0 ? '快速同步' : '更新列表' }}
            </el-button>
          </template>
        </template>
        <el-button :disabled="!canBatch" type="primary" @click="batchFetch">
          批量获取{{ checked.length ? ` (${checked.length})` : '' }}
        </el-button>
      </div>
    </template>
  </el-drawer>
</template>

<style>
/* 与作品列表一致的复选框尺寸。
   el-table 的 size="small" 会附加 .el-checkbox--small（内部固定 12px），
   故此处不使用 small 尺寸，并以具体选择器覆盖。 */
.user-table .el-table__cell .el-checkbox__inner,
.user-table .el-checkbox--small .el-checkbox__inner {
  width: 20px !important;
  height: 20px !important;
  border-radius: 3px;
}

.user-table .el-table__cell .el-checkbox__inner::after {
  width: 5px !important;
  height: 10px !important;
  border-width: 2px !important;
}

.user-table .el-checkbox__input.is-checked .el-checkbox__inner::after {
  transform: translate(-45%, -60%) rotate(45deg) scaleY(1) translateY(-1px);
}

.user-table .el-checkbox {
  height: 26px;
  display: inline-flex;
  align-items: center;
}

.user-table .el-table__cell {
  padding-top: 4px;
  padding-bottom: 4px;
}
</style>

<style scoped>
.add-row {
  display: flex;
  gap: 8px;
  margin-bottom: 12px;
}

.name-input {
  flex: 0 0 110px;
}

.url-input {
  flex: 1;
}

.user-tabs {
  margin-bottom: 4px;
}

.user-tabs :deep(.el-tabs__header) {
  margin-bottom: 10px;
}

.hint-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 8px;
  line-height: 26px;
}

.follow-prog {
  font-size: 12px;
  color: #409eff;
}

.search-row {
  margin-bottom: 10px;
}

.footer {
  display: flex;
  align-items: center;
}

.spacer {
  flex: 1;
}

.text-muted {
  color: #909399;
  font-size: 13px;
}
</style>
