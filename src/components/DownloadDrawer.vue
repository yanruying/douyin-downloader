<script setup lang="ts">
// 底部下载详情抽屉：点击进度条弹出，展示本批次每个作品的实时下载进度。
//
// 排序策略（最优体验）：
//   下载中置顶 → 失败紧随 → 等待中 → 已停止 → 已完成/复用/跳过自动置底，
//   同时顶部提供分组筛选（全部 / 进行中 / 已完成 / 失败），既不打断正在下载的视线，
//   又能随时回溯已完成和失败明细。

import { computed, ref, watch } from 'vue'
import { ElMessage } from 'element-plus'
import type { DownloadItemProgress, ModeState } from '@/types/models'
import { KIND_LABEL } from '@/types/models'
import { api } from '@/api/ipc'
import { speedText } from '@/stores/app'
import {
  countDownloadItems,
  filterDownloadItems,
  formatBytes,
  isDoneStatus,
  itemPercent,
} from '@/utils/downloadQueue'
import type { DrawerFilter } from '@/utils/downloadQueue'

const visible = defineModel<boolean>('visible', { default: false })

const props = defineProps<{
  state: ModeState
  downloading?: boolean
}>()

const emit = defineEmits<{
  retry: [ids: string[]]
}>()

const activeTab = ref<DrawerFilter>('all')
const search = ref('')
const RENDER_STEP = 150
const renderLimit = ref(RENDER_STEP)

const items = computed(() => props.state.downloadItems ?? [])
const counts = computed(() => countDownloadItems(items.value))
const failedIds = computed(() => items.value.filter((i) => i.status === 'failed').map((i) => i.id))
const filteredItems = computed(() => {
  const base = filterDownloadItems(items.value, activeTab.value)
  const q = search.value.trim().toLowerCase()
  if (!q) return base
  return base.filter(
    (it) =>
      it.desc.toLowerCase().includes(q) ||
      (it.error || '').toLowerCase().includes(q),
  )
})
const renderedItems = computed(() => filteredItems.value.slice(0, renderLimit.value))

watch([visible, activeTab, search], () => {
  renderLimit.value = RENDER_STEP
})

function revealItem(it: DownloadItemProgress) {
  if (!it.savePath) return
  void api.revealPath(it.savePath).catch((e) => ElMessage.error((e as Error).message))
}

function openItem(it: DownloadItemProgress) {
  if (!it.savePath) return
  void api.openPath(it.savePath).catch((e) => ElMessage.error((e as Error).message))
}

async function copyText(text: string, label: string) {
  try {
    await navigator.clipboard.writeText(text)
    ElMessage.success(`已复制${label}`)
  } catch {
    ElMessage.warning('复制失败')
  }
}

function retryOne(it: DownloadItemProgress) {
  if (props.downloading) return
  emit('retry', [it.id])
}

function retryAllFailed() {
  if (props.downloading || !failedIds.value.length) return
  emit('retry', failedIds.value)
}

function onScroll(e: Event) {
  const el = e.target as HTMLElement | null
  if (!el) return
  if (el.scrollTop + el.clientHeight < el.scrollHeight - 240) return
  if (renderLimit.value >= filteredItems.value.length) return
  renderLimit.value = Math.min(filteredItems.value.length, renderLimit.value + RENDER_STEP)
}

function statusText(it: DownloadItemProgress): string {
  switch (it.status) {
    case 'downloading':
      if (it.total > 0) {
        return `${formatBytes(it.downloaded)} / ${formatBytes(it.total)} · ${itemPercent(it)}%`
      }
      return it.downloaded > 0 ? `${formatBytes(it.downloaded)} · 下载中` : '连接中…'
    case 'pending':
      return it.total > 0 ? `等待中 · ${formatBytes(it.total)}` : '等待中'
    case 'done':
      return it.total > 0 ? `已完成 · ${formatBytes(it.total)}` : '已完成'
    case 'reused':
      return it.total > 0 ? `已复用 · ${formatBytes(it.total)}` : '已复用'
    case 'skipped':
      return it.total > 0 ? `已跳过 · ${formatBytes(it.total)}` : '已跳过'
    case 'stopped':
      return it.downloaded > 0 ? `已停止 · ${formatBytes(it.downloaded)}` : '已停止'
    case 'failed':
      return it.error || '下载失败'
  }
}

function fillClass(it: DownloadItemProgress): string {
  if (it.status === 'failed') return 'is-failed'
  if (isDoneStatus(it.status)) return 'is-done'
  if (it.status === 'stopped') return 'is-stopped'
  return 'is-downloading'
}
</script>

<template>
  <el-drawer
    v-model="visible"
    direction="btt"
    size="58%"
    class="download-drawer"
    :destroy-on-close="false"
  >
    <template #header>
      <div class="drawer-header">
        <div class="drawer-title-group">
          <span class="drawer-title">下载进度明细</span>
          <span class="drawer-sub mono">
            共 {{ counts.total }} 项 · 进行中 {{ counts.downloading }} · 已完成 {{ counts.done }}
            <template v-if="counts.failed"> · 失败 {{ counts.failed }}</template>
          </span>
          <el-tag v-if="state.downloading" size="small" type="primary" effect="plain" class="mono">
            {{ speedText }}
          </el-tag>
        </div>

        <div class="header-right">
          <el-input
            v-model="search"
            size="small"
            placeholder="搜索标题 / 错误"
            clearable
            class="drawer-search"
          />
          <el-button
            v-if="failedIds.length && !downloading"
            type="danger"
            plain
            size="small"
            @click="retryAllFailed"
          >
            重试全部失败 ({{ failedIds.length }})
          </el-button>
          <el-radio-group v-model="activeTab" size="small">
            <el-radio-button value="all">全部 ({{ counts.total }})</el-radio-button>
            <el-radio-button value="active">进行中 ({{ counts.active }})</el-radio-button>
            <el-radio-button value="done">已完成 ({{ counts.done }})</el-radio-button>
            <el-radio-button value="failed">
              <span :class="{ 'has-fail': counts.failed > 0 }">失败 ({{ counts.failed }})</span>
            </el-radio-button>
          </el-radio-group>
        </div>
      </div>
    </template>

    <div class="drawer-body" @scroll.passive="onScroll">
      <div
        v-for="it in renderedItems"
        :key="it.id"
        class="item-row"
        :class="{ 'is-muted': isDoneStatus(it.status) || it.status === 'stopped' }"
      >
        <el-icon v-if="it.status === 'downloading'" class="st-icon is-loading is-primary">
          <Loading />
        </el-icon>
        <el-icon v-else-if="it.status === 'done' || it.status === 'reused'" class="st-icon is-success">
          <CircleCheck />
        </el-icon>
        <el-icon v-else-if="it.status === 'skipped'" class="st-icon is-muted-icon">
          <Check />
        </el-icon>
        <el-icon v-else-if="it.status === 'failed'" class="st-icon is-danger">
          <CircleClose />
        </el-icon>
        <el-icon v-else-if="it.status === 'stopped'" class="st-icon is-warn">
          <VideoPause />
        </el-icon>
        <el-icon v-else class="st-icon is-muted-icon">
          <Clock />
        </el-icon>

        <span class="item-desc" :title="it.desc">{{ it.desc }}</span>

        <el-tag size="small" effect="plain" type="info" class="kind-pill">
          {{ KIND_LABEL[it.kind] || it.kind }}
        </el-tag>

        <div class="mini-track">
          <div
            class="mini-fill"
            :class="[
              fillClass(it),
              { 'is-indeterminate': it.status === 'downloading' && it.total === 0 },
            ]"
            :style="{ width: `${itemPercent(it)}%` }"
          />
        </div>

        <span
          class="item-meta mono"
          :class="{ 'is-error': it.status === 'failed' }"
          :title="it.status === 'failed' ? it.error : ''"
        >
          {{ statusText(it) }}
        </span>

        <div class="item-actions">
          <template v-if="isDoneStatus(it.status) && it.savePath">
            <el-button link type="primary" size="small" @click="openItem(it)">打开</el-button>
            <el-button link type="info" size="small" @click="revealItem(it)">定位</el-button>
          </template>
          <template v-else-if="it.status === 'failed'">
            <el-button link type="danger" size="small" :disabled="downloading" @click="retryOne(it)">
              重试
            </el-button>
            <el-button
              v-if="it.error"
              link
              type="info"
              size="small"
              @click="copyText(it.error, '失败原因')"
            >
              复制原因
            </el-button>
          </template>
          <el-button
            v-else
            link
            type="info"
            size="small"
            @click="copyText(it.desc, '标题')"
          >
            复制标题
          </el-button>
        </div>
      </div>

      <el-empty
        v-if="!filteredItems.length"
        :description="items.length ? '当前分组下没有作品' : '暂无下载任务'"
        :image-size="60"
      />
    </div>
  </el-drawer>
</template>

<style scoped>
.drawer-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  width: 100%;
  padding-right: 8px;
}

.drawer-title-group {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}

.drawer-title {
  font-size: 14px;
  font-weight: 600;
  color: #303133;
  white-space: nowrap;
}

.drawer-sub {
  font-size: 12px;
  color: #909399;
  white-space: nowrap;
}

.has-fail {
  color: #f56c6c;
  font-weight: 600;
}

.drawer-body {
  height: 100%;
  overflow-y: auto;
  padding-right: 4px;
}

.header-right {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: 0 0 auto;
}

.drawer-search {
  width: 150px;
}

.item-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 10px;
  border-bottom: 1px solid #f0f2f5;
  transition: opacity 0.15s ease, background 0.12s ease;
}

.item-row:hover {
  background: #fafafa;
}

.item-row.is-muted {
  opacity: 0.78;
}

.st-icon {
  flex: 0 0 auto;
  font-size: 15px;
}

.is-primary {
  color: #409eff;
}

.is-success {
  color: #67c23a;
}

.is-danger {
  color: #f56c6c;
}

.is-warn {
  color: #e6a23c;
}

.is-muted-icon {
  color: #909399;
}

.item-desc {
  flex: 1;
  min-width: 0;
  font-size: 13px;
  color: #303133;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.kind-pill {
  flex: 0 0 auto;
}

.item-meta {
  flex: 0 0 156px;
  font-size: 11.5px;
  color: #606266;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  text-align: right;
}

.item-meta.is-error {
  color: #f56c6c;
}

.item-actions {
  flex: 0 0 100px;
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 4px;
}

.mini-track {
  position: relative;
  flex: 0 0 148px;
  height: 6px;
  border-radius: 3px;
  background: #ebeef5;
  overflow: hidden;
}

.mini-fill {
  height: 100%;
  border-radius: 2px;
  transition: width 0.2s linear;
}

.mini-fill.is-downloading {
  background: #409eff;
}

.mini-fill.is-done {
  background: #67c23a;
}

.mini-fill.is-failed {
  background: #f56c6c;
}

.mini-fill.is-stopped {
  background: #e6a23c;
}

.mini-fill.is-indeterminate {
  width: 35% !important;
  animation: indeterminate-slide 1.1s infinite ease-in-out;
}

@keyframes indeterminate-slide {
  0% {
    transform: translateX(-100%);
  }
  100% {
    transform: translateX(300%);
  }
}
</style>

<style>
.download-drawer .el-drawer__header {
  margin-bottom: 0;
  padding: 12px 16px;
  border-bottom: 1px solid #ebeef5;
}

.download-drawer .el-drawer__body {
  padding: 8px 14px 12px;
  overflow: hidden;
}
</style>
