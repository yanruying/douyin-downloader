<script setup lang="ts">
// 侧栏：账号入口（未登录=按钮，已登录=头像 + 账号切换浮层）+ 六个导航项。
// 下载期间禁止切换页面。

import { computed, ref, watch, type Component } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { ElMessage } from 'element-plus'
import {
  accounts,
  activeAccount,
  anyDownloading,
  anyFetching,
  cookieStatus,
  isLoggedIn,
  profile,
} from '@/stores/app'
import type { FetchMode } from '@/types/models'
import { MODE_LABEL } from '@/types/models'
import HeartIcon from '@/components/icons/HeartIcon.vue'

const route = useRoute()
const router = useRouter()

const emit = defineEmits<{
  login: []
  logout: []
  'switch-account': [id: string]
  'remove-account': [id: string]
}>()

const activePath = computed(() => route.path)
const isDownloadPage = computed(() => route.path === '/')
const currentMode = computed<FetchMode>(() => {
  const q = route.query.mode as FetchMode | undefined
  return q && MODE_LABEL[q] ? q : 'post'
})

/**
 * icon 为字符串时渲染 Element Plus 图标，为组件时直接渲染。
 * 点赞使用自绘心形（Element Plus 无心形图标），收藏使用内置 Star。
 */
type NavIcon = string | Component
const modeItems: { mode: FetchMode; label: string; icon: NavIcon }[] = [
  { mode: 'single', label: '单作品', icon: 'VideoPlay' },
  { mode: 'post', label: '主页作品', icon: 'User' },
  { mode: 'favorite', label: '点赞作品', icon: HeartIcon },
  { mode: 'collect', label: '收藏作品', icon: 'Star' },
]

const pageItems = [
  { path: '/downloaded', label: '已下载', icon: 'FolderChecked' },
  { path: '/settings', label: '设置', icon: 'Setting' },
  { path: '/about', label: '关于', icon: 'InfoFilled' },
]

/** 下载中锁住所有导航；抓取中只锁模式切换（避免同时打两个接口） */
const navLocked = computed(() => anyDownloading.value)

function goMode(m: FetchMode) {
  if (navLocked.value) {
    ElMessage.warning('下载进行中，无法切换页面')
    return
  }
  if (anyFetching.value && m !== currentMode.value) {
    ElMessage.warning('正在获取中，请先停止再切换')
    return
  }
  router.push({ path: '/', query: { mode: m } })
}

function goPage(p: string) {
  if (navLocked.value) {
    ElMessage.warning('下载进行中，无法切换页面')
    return
  }
  router.push(p)
}

const accountPanelVisible = ref(false)

const activeAvatar = computed(
  () => activeAccount.value?.avatarUrl || profile.value.avatarUrl,
)

/** 图片加载失败时退回首字占位，避免头像位置出现破图 */
const avatarBroken = ref(false)
watch(activeAvatar, () => (avatarBroken.value = false))

/** 账号切换浮层中每个账号头像的失败状态（URL 更新时自动清除） */
const brokenRowAvatars = ref<Record<string, boolean>>({})
watch(
  () => accounts.value.map((a) => `${a.id}:${a.avatarUrl}`).join('|'),
  () => {
    brokenRowAvatars.value = {}
  },
)

const avatarLetter = computed(() =>
  (activeAccount.value?.nickname || profile.value.nickname || '?').slice(0, 1),
)

function statusText(s: string): string {
  if (s === 'ok') return '可用'
  if (s === 'expired') return '已过期'
  return '未登录'
}

function pickAccount(id: string, active: boolean) {
  if (active) {
    accountPanelVisible.value = false
    return
  }
  emit('switch-account', id)
}

function addAccount() {
  accountPanelVisible.value = false
  emit('login')
}

function removeAccount(id: string) {
  emit('remove-account', id)
}

function logout() {
  accountPanelVisible.value = false
  emit('logout')
}
</script>

<template>
  <aside class="sidebar">
    <div class="auth">
      <el-popover
        v-if="isLoggedIn"
        v-model:visible="accountPanelVisible"
        placement="right-start"
        :width="244"
        trigger="click"
        popper-class="account-popper"
      >
        <template #reference>
          <button class="avatar-btn">
            <img
              v-if="activeAvatar && !avatarBroken"
              :src="activeAvatar"
              alt=""
              class="avatar"
              @error="avatarBroken = true"
            />
            <span v-else class="avatar placeholder">{{ avatarLetter }}</span>
            <span class="badge" />
            <span v-if="accounts.length > 1" class="count">{{ accounts.length }}</span>
          </button>
        </template>

        <div class="panel">
          <div class="panel-title">已登录账号</div>
          <div class="account-list">
            <div
              v-for="a in accounts"
              :key="a.id"
              class="account-row"
              :class="{ active: a.active, dead: a.status !== 'ok' }"
              @click="pickAccount(a.id, a.active)"
            >
              <img
                v-if="a.avatarUrl && !brokenRowAvatars[a.id]"
                :src="a.avatarUrl"
                alt=""
                class="row-avatar"
                @error="brokenRowAvatars[a.id] = true"
              />
              <span v-else class="row-avatar placeholder">
                {{ (a.nickname || '?').slice(0, 1) }}
              </span>
              <div class="row-main">
                <div class="row-name">{{ a.nickname || a.uniqueId || '未命名账号' }}</div>
                <div class="row-status">{{ statusText(a.status) }}</div>
              </div>
              <span v-if="a.active" class="row-flag">当前</span>
              <button
                v-else
                class="row-del"
                title="删除该账号"
                @click.stop="removeAccount(a.id)"
              >
                ×
              </button>
            </div>
          </div>
          <div class="panel-actions">
            <button class="panel-btn" @click="addAccount">+ 添加账号</button>
            <button class="panel-btn danger" @click="logout">退出登录</button>
          </div>
        </div>
      </el-popover>

      <el-tooltip
        v-else-if="cookieStatus === 'expired'"
        content="Cookie 已过期，点击重新登录"
        placement="right"
      >
        <button class="login-btn expired" @click="emit('login')">
          <el-icon><WarningFilled /></el-icon>
          <span>已过期</span>
        </button>
      </el-tooltip>

      <el-tooltip v-else content="登录抖音" placement="right">
        <button class="login-btn" @click="emit('login')">
          <el-icon><UserFilled /></el-icon>
          <span>登录</span>
        </button>
      </el-tooltip>
    </div>

    <el-divider class="sep" />

    <nav class="nav">
      <button
        v-for="item in modeItems"
        :key="item.mode"
        class="nav-item"
        :class="{
          active: isDownloadPage && currentMode === item.mode,
          locked: navLocked,
        }"
        @click="goMode(item.mode)"
      >
        <el-icon v-if="typeof item.icon === 'string'" :size="17">
          <component :is="item.icon" />
        </el-icon>
        <HeartIcon v-else :size="17" />
        <span>{{ item.label }}</span>
      </button>
    </nav>

    <el-divider class="sep" />

    <nav class="nav">
      <button
        v-for="item in pageItems"
        :key="item.path"
        class="nav-item"
        :class="{ active: activePath === item.path, locked: navLocked }"
        @click="goPage(item.path)"
      >
        <el-icon v-if="typeof item.icon === 'string'" :size="17">
          <component :is="item.icon" />
        </el-icon>
        <HeartIcon v-else :size="17" />
        <span>{{ item.label }}</span>
      </button>
    </nav>

    <div class="spacer" />
  </aside>
</template>

<style scoped>
.sidebar {
  display: flex;
  flex-direction: column;
  align-items: stretch;
  background: #fff;
  border-right: 1px solid #e4e7ed;
  padding: 10px 0 8px;
  overflow: hidden;
}

.auth {
  display: flex;
  justify-content: center;
  padding: 2px 0 6px;
}

.login-btn {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 3px;
  width: 56px;
  padding: 8px 0;
  border: 1px dashed #c0c4cc;
  border-radius: 8px;
  background: #fafafa;
  color: #606266;
  font-size: 10px;
  cursor: pointer;
  transition: all 0.15s;
}

.login-btn:hover {
  border-color: #409eff;
  color: #409eff;
  background: #ecf5ff;
}

.login-btn.expired {
  border-color: #f56c6c;
  color: #f56c6c;
  background: #fef0f0;
}

.avatar-btn {
  position: relative;
  padding: 0;
  border: none;
  background: none;
  cursor: pointer;
  border-radius: 50%;
  line-height: 0;
}

.avatar {
  width: 46px;
  height: 46px;
  border-radius: 50%;
  object-fit: cover;
  border: 2px solid #409eff;
  background: #f5f7fa;
  transition: transform 0.15s;
}

.avatar-btn:hover .avatar {
  transform: scale(1.06);
}

/* 首字占位：账号没设头像或图片加载失败时用，尺寸与真头像一致 */
.avatar.placeholder {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 18px;
  font-weight: 600;
  color: #409eff;
  background: #ecf5ff;
  line-height: 1;
}

.badge {
  position: absolute;
  right: 0;
  bottom: 0;
  width: 11px;
  height: 11px;
  border-radius: 50%;
  background: #67c23a;
  border: 2px solid #fff;
}

/* 账号数徽标：只在登录了多个账号时出现，提示这里有可切换的列表 */
.count {
  position: absolute;
  right: -4px;
  top: -4px;
  min-width: 16px;
  height: 16px;
  padding: 0 4px;
  border-radius: 8px;
  background: #409eff;
  color: #fff;
  font-size: 10px;
  line-height: 16px;
  text-align: center;
  border: 1.5px solid #fff;
}

/* 账号浮层：popper 被 teleport 到 body，scoped 的 :deep 拿不到它，必须用 :global */
:global(.account-popper) {
  padding: 8px;
}

.panel {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.panel-title {
  font-size: 12px;
  color: #909399;
  padding: 0 2px;
}

.account-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
  max-height: 260px;
  overflow-y: auto;
}

.account-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px;
  border-radius: 6px;
  cursor: pointer;
  transition: background 0.12s;
}

.account-row:hover {
  background: #f5f7fa;
}

.account-row.active {
  background: #ecf5ff;
  cursor: default;
}

.account-row.dead {
  opacity: 0.55;
}

.row-avatar {
  width: 28px;
  height: 28px;
  border-radius: 50%;
  object-fit: cover;
  flex: none;
  background: #f0f2f5;
}

.row-avatar.placeholder {
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 12px;
  color: #909399;
}

.row-main {
  flex: 1;
  min-width: 0;
}

.row-name {
  font-size: 12px;
  color: #303133;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.row-status {
  font-size: 11px;
  color: #909399;
}

.row-flag {
  font-size: 11px;
  color: #409eff;
  flex: none;
}

.row-del {
  flex: none;
  width: 18px;
  height: 18px;
  padding: 0;
  border: none;
  border-radius: 50%;
  background: none;
  color: #c0c4cc;
  font-size: 14px;
  line-height: 1;
  cursor: pointer;
}

.row-del:hover {
  background: #fef0f0;
  color: #f56c6c;
}

.panel-actions {
  display: flex;
  gap: 6px;
  border-top: 1px solid #f0f2f5;
  padding-top: 8px;
}

.panel-btn {
  flex: 1;
  padding: 5px 0;
  border: 1px solid #dcdfe6;
  border-radius: 6px;
  background: #fff;
  color: #606266;
  font-size: 12px;
  cursor: pointer;
  transition: all 0.12s;
  font-family: inherit;
}

.panel-btn:hover {
  border-color: #409eff;
  color: #409eff;
}

.panel-btn.danger:hover {
  border-color: #f56c6c;
  color: #f56c6c;
}

.sep {
  margin: 4px 10px;
}

.nav {
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.nav-item {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 3px;
  padding: 9px 2px;
  color: #606266;
  text-decoration: none;
  font-size: 11px;
  line-height: 1.2;
  border: none;
  border-left: 2px solid transparent;
  background: none;
  cursor: pointer;
  transition: all 0.15s;
  font-family: inherit;
}

.nav-item:hover {
  background: #f5f7fa;
  color: #409eff;
}

.nav-item.active {
  color: #409eff;
  border-left-color: #409eff;
  background: #ecf5ff;
  font-weight: 500;
}

/* 下载中：视觉上明确不可点 */
.nav-item.locked {
  opacity: 0.4;
  cursor: not-allowed;
}

.nav-item.locked:hover {
  background: none;
  color: #606266;
}

.nav-item.locked.active:hover {
  color: #409eff;
}

.spacer {
  flex: 1;
}
</style>
