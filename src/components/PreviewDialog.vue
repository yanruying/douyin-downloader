<script setup lang="ts">
// 软件内作品预览弹窗：支持视频 / 实况图 / 静态图集直接播放与查看，
// 通过后端本机流式代理解决防盗链 403 并支持拖动进度条。
//
// 交互设计：
// - 顶部支持窗口缩放（标准 / 放大），图片支持缩放查看；
// - 键盘 W / S / ↑ / ↓ 切换上下一条，A / D / ← / → 控制进度条快退/快进；
// - 视频元素常驻 DOM 且就地替换 src，全屏播放时切换视频不退出全屏。

import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import { api } from '@/api/ipc'
import type { TaskKind, TaskRow } from '@/types/models'
import { KIND_LABEL } from '@/types/models'
import { formatBytes } from '@/utils/downloadQueue'
import {
  clampImageZoom,
  computeSeekTime,
  formatMediaTime,
  resolvePreviewKeyAction,
} from '@/utils/previewControls'

/** 预览条目：兼容在线抓取的 TaskRow 与本地已下载文件 */
export interface PreviewEntry {
  id: string
  desc: string
  kind: TaskKind
  date?: string
  mix?: string
  url?: string
  playUrl?: string
  previewUrl?: string
  /** 非空时按本地已下载文件流式预览 */
  localPath?: string
  size?: number
  author?: string
}

const SEEK_STEP_SECONDS = 5

const visible = defineModel<boolean>('visible', { default: false })

const props = defineProps<{
  rows: Array<TaskRow | PreviewEntry>
  index: number
}>()

const emit = defineEmits<{
  'update:index': [index: number]
  openBrowser: [row: TaskRow]
}>()

const loading = ref(false)
const mediaSrc = ref('')
const errorMsg = ref('')
const triedFallback = ref(false)
const expanded = ref(false)
const imageScale = ref(1)
const isFullscreen = ref(false)
const osdText = ref('')

const stageRef = ref<HTMLElement>()
const videoRef = ref<HTMLVideoElement>()

/** 防竞态序号：快速连按切条时丢弃过期的异步响应 */
let reqSeq = 0
let osdTimer: number | null = null

const current = computed<PreviewEntry | null>(() => {
  if (props.index < 0 || props.index >= props.rows.length) return null
  return (props.rows[props.index] as PreviewEntry) ?? null
})

const isLocal = computed(() => !!current.value?.localPath)
const titleText = computed(() => current.value?.desc?.trim() || '作品预览')
const hasPrev = computed(() => props.index > 0)
const hasNext = computed(() => props.index >= 0 && props.index < props.rows.length - 1)
const isImage = computed(() => current.value?.kind === 'image')
const dialogWidth = computed(() => (expanded.value ? 'min(94vw, 1360px)' : '780px'))

function showOsd(text: string) {
  osdText.value = text
  if (osdTimer !== null) window.clearTimeout(osdTimer)
  osdTimer = window.setTimeout(() => {
    osdText.value = ''
    osdTimer = null
  }, 1100)
}

function primarySource(row: PreviewEntry): string {
  if (row.localPath) return row.localPath
  if (row.kind === 'image') return row.url || row.previewUrl || row.playUrl || ''
  return row.previewUrl || row.url || row.playUrl || ''
}

function fallbackSource(row: PreviewEntry): string {
  if (row.localPath) return ''
  const primary = primarySource(row)
  for (const cand of [row.playUrl, row.url]) {
    if (cand && cand !== primary) return cand
  }
  return ''
}

function stopPlayback() {
  if (videoRef.value) {
    try {
      videoRef.value.pause()
      videoRef.value.removeAttribute('src')
      videoRef.value.load()
    } catch {
      /* ignore */
    }
  }
  mediaSrc.value = ''
}

async function loadMedia(row: PreviewEntry, rawSource: string) {
  const seq = ++reqSeq
  loading.value = true
  errorMsg.value = ''
  imageScale.value = 1

  const targetIsImage = row.kind === 'image'

  if (!rawSource) {
    stopPlayback()
    loading.value = false
    errorMsg.value = '该作品没有可预览的媒体地址'
    return
  }

  // 切到图片时停止旧视频；视频之间切换时保留 <video> DOM 与当前句柄，
  // 仅暂停旧帧并在拿到新代理地址后就地替换 src，避免浏览器退出全屏。
  if (targetIsImage) {
    stopPlayback()
  } else if (videoRef.value) {
    try {
      videoRef.value.pause()
    } catch {
      /* ignore */
    }
  }

  try {
    const proxied = row.localPath
      ? await api.previewLocalFile(rawSource)
      : await api.previewMediaUrl(rawSource)
    if (seq !== reqSeq || !visible.value) return
    mediaSrc.value = proxied

    if (!targetIsImage) {
      await nextTick()
      if (seq !== reqSeq || !visible.value) return
      const v = videoRef.value
      if (v) {
        if (v.getAttribute('src') !== proxied) {
          v.src = proxied
          v.load()
        }
        void v.play().catch(() => {})
      }
    }
  } catch (e) {
    if (seq !== reqSeq) return
    loading.value = false
    errorMsg.value = (e as Error).message || '加载预览地址失败'
  }
}

watch(
  [visible, current],
  ([open, row]) => {
    triedFallback.value = false
    if (!open || !row) {
      reqSeq++
      loading.value = false
      errorMsg.value = ''
      osdText.value = ''
      imageScale.value = 1
      if (document.fullscreenElement) {
        void document.exitFullscreen().catch(() => {})
      }
      stopPlayback()
      return
    }
    void loadMedia(row, primarySource(row))
  },
  { immediate: true },
)

function onMediaReady() {
  loading.value = false
}

function onMediaError() {
  if (!visible.value || !mediaSrc.value) return
  const row = current.value
  if (row && !row.localPath && !triedFallback.value) {
    const fb = fallbackSource(row)
    if (fb) {
      triedFallback.value = true
      void loadMedia(row, fb)
      return
    }
  }
  loading.value = false
  errorMsg.value = row?.localPath
    ? '本地文件暂不支持内置解码（例如 H.265/HEVC），可点击右上角用系统播放器打开'
    : '媒体加载失败（可能链接已过期或编码暂不支持），可尝试在浏览器中打开'
}

function openLocalExternally() {
  if (current.value?.localPath) {
    void api.openPath(current.value.localPath).catch(() => {})
  }
}

function revealLocal() {
  if (current.value?.localPath) {
    void api.revealPath(current.value.localPath).catch(() => {})
  }
}

function toggleExpand() {
  expanded.value = !expanded.value
}

function zoomImage(delta: number) {
  imageScale.value = clampImageZoom(imageScale.value + delta)
}

function resetImageZoom() {
  imageScale.value = 1
}

function onStageWheel(e: WheelEvent) {
  if (!isImage.value || errorMsg.value) return
  e.preventDefault()
  zoomImage(e.deltaY < 0 ? 0.2 : -0.2)
}

function switchTo(targetIdx: number) {
  if (targetIdx < 0 || targetIdx >= props.rows.length || targetIdx === props.index) return
  const nextRow = props.rows[targetIdx] as PreviewEntry | undefined
  // 如果当前是在原生 <video> 上全屏，而下一条是静态图片，
  // 借当前用户交互手势把全屏平滑转移到外层舞台，避免隐藏 video 时被浏览器退回窗口态。
  if (
    nextRow?.kind === 'image' &&
    document.fullscreenElement &&
    document.fullscreenElement === videoRef.value &&
    stageRef.value
  ) {
    void stageRef.value.requestFullscreen().catch(() => {})
  }
  emit('update:index', targetIdx)
  if (isFullscreen.value && nextRow) {
    const label = nextRow.desc?.trim() || '作品预览'
    showOsd(`${targetIdx + 1}/${props.rows.length} · ${label}`)
  }
}

function prev() {
  if (hasPrev.value) switchTo(props.index - 1)
}

function next() {
  if (hasNext.value) switchTo(props.index + 1)
}

function seekBy(deltaSec: number) {
  if (isImage.value || errorMsg.value) return
  const v = videoRef.value
  if (!v) return
  const target = computeSeekTime(v.currentTime, v.duration, deltaSec)
  try {
    v.currentTime = target
  } catch {
    return
  }
  const dir = deltaSec < 0 ? `快退 ${Math.abs(deltaSec)}s` : `快进 ${deltaSec}s`
  const totalText = Number.isFinite(v.duration) && v.duration > 0 ? ` / ${formatMediaTime(v.duration)}` : ''
  showOsd(`${dir} · ${formatMediaTime(target)}${totalText}`)
}

function onKeydown(e: KeyboardEvent) {
  if (!visible.value) return
  const action = resolvePreviewKeyAction(e)
  if (!action) return

  // 捕获阶段拦截，避免原生 <video controls> 把 ↑/↓ 当作音量调节或与 ←/→ 重复触发快进
  e.preventDefault()
  e.stopPropagation()

  if (action === 'prev') {
    prev()
  } else if (action === 'next') {
    next()
  } else if (action === 'seek-back') {
    seekBy(-SEEK_STEP_SECONDS)
  } else if (action === 'seek-forward') {
    seekBy(SEEK_STEP_SECONDS)
  }
}

function onFullscreenChange() {
  const fsEl = document.fullscreenElement
  isFullscreen.value = !!(
    fsEl &&
    (fsEl === stageRef.value || fsEl === videoRef.value || stageRef.value?.contains(fsEl))
  )
}

onMounted(() => {
  window.addEventListener('keydown', onKeydown, true)
  document.addEventListener('fullscreenchange', onFullscreenChange)
})

onUnmounted(() => {
  window.removeEventListener('keydown', onKeydown, true)
  document.removeEventListener('fullscreenchange', onFullscreenChange)
  if (osdTimer !== null) window.clearTimeout(osdTimer)
  stopPlayback()
})
</script>

<template>
  <el-dialog
    v-model="visible"
    :width="dialogWidth"
    align-center
    class="preview-dialog"
    :class="{ 'is-expanded': expanded }"
    :close-on-click-modal="true"
    :close-on-press-escape="!isFullscreen"
    @closed="stopPlayback"
  >
    <template #header>
      <div v-if="current" class="dlg-header" @dblclick="toggleExpand">
        <div class="dlg-title-wrap">
          <el-tag
            size="small"
            effect="light"
            class="kind-badge"
            :type="current.kind === 'image' ? 'success' : current.kind === 'live' ? 'warning' : 'primary'"
          >
            {{ KIND_LABEL[current.kind] || current.kind }}
          </el-tag>
          <span class="dlg-title" :title="titleText">{{ titleText }}</span>
        </div>

        <div class="dlg-actions" @dblclick.stop>
          <template v-if="isLocal">
            <el-button size="small" link type="primary" @click="revealLocal">
              <el-icon><FolderOpened /></el-icon>
              打开位置
            </el-button>
            <el-button size="small" link type="primary" @click="openLocalExternally">
              <el-icon><VideoPlay /></el-icon>
              系统播放
            </el-button>
          </template>
          <el-button
            v-else
            size="small"
            link
            type="primary"
            @click="emit('openBrowser', current as TaskRow)"
          >
            <el-icon><TopRight /></el-icon>
            在浏览器打开
          </el-button>

          <el-button
            size="small"
            link
            class="zoom-toggle-btn"
            :title="expanded ? '还原窗口大小' : '放大预览窗口'"
            @click="toggleExpand"
          >
            <el-icon>
              <ScaleToOriginal v-if="expanded" />
              <FullScreen v-else />
            </el-icon>
            {{ expanded ? '还原' : '放大' }}
          </el-button>
        </div>
      </div>
    </template>

    <div
      ref="stageRef"
      class="stage"
      :class="{ 'stage-expanded': expanded, 'stage-fullscreen': isFullscreen }"
      v-loading="loading"
      element-loading-background="rgba(16, 18, 22, 0.45)"
      @wheel="onStageWheel"
    >
      <!-- video 节点常驻 DOM、不加 :key，切视频时就地替换 src，确保全屏状态不被浏览器打断 -->
      <video
        ref="videoRef"
        v-show="!isImage"
        :src="isImage ? undefined : (mediaSrc || undefined)"
        class="preview-video"
        controls
        autoplay
        playsinline
        @loadeddata="onMediaReady"
        @canplay="onMediaReady"
        @error="onMediaError"
      />

      <img
        v-if="isImage && mediaSrc && !errorMsg"
        :key="mediaSrc"
        :src="mediaSrc"
        class="preview-img"
        :style="{ transform: `scale(${imageScale})` }"
        alt="作品预览"
        @load="onMediaReady"
        @error="onMediaError"
      />

      <div v-if="isImage && mediaSrc && !errorMsg" class="img-zoom-bar">
        <button class="iz-btn" title="缩小" @click="zoomImage(-0.25)">
          <el-icon :size="14"><ZoomOut /></el-icon>
        </button>
        <button class="iz-pct mono" title="重置缩放" @click="resetImageZoom">
          {{ Math.round(imageScale * 100) }}%
        </button>
        <button class="iz-btn" title="放大" @click="zoomImage(0.25)">
          <el-icon :size="14"><ZoomIn /></el-icon>
        </button>
      </div>

      <div v-if="errorMsg" class="error-overlay">
        <div class="error-box">
          <el-icon :size="30" color="#f56c6c"><WarningFilled /></el-icon>
          <p class="error-text">{{ errorMsg }}</p>
          <el-button
            v-if="current && isLocal"
            type="primary"
            size="small"
            @click="openLocalExternally"
          >
            用系统播放器打开
          </el-button>
          <el-button
            v-else-if="current"
            type="primary"
            size="small"
            @click="emit('openBrowser', current as TaskRow)"
          >
            在浏览器中打开
          </el-button>
        </div>
      </div>

      <transition name="osd-fade">
        <div v-if="osdText" class="osd-toast">{{ osdText }}</div>
      </transition>
    </div>

    <div v-if="current" class="dlg-footer">
      <div class="footer-meta">
        <span class="meta-text mono">{{ index + 1 }} / {{ rows.length }}</span>
        <span v-if="current.author" class="meta-text">{{ current.author }}</span>
        <span v-if="current.date" class="meta-text mono">{{ current.date }}</span>
        <el-tag v-if="current.mix" size="small" effect="plain" type="info">{{ current.mix }}</el-tag>
        <span v-if="current.size" class="meta-text mono">{{ formatBytes(current.size) }}</span>
        <span class="shortcut-hint">W/S/↑↓ 切条 · A/D/←→ 进度</span>
      </div>
      <div class="nav-btns">
        <el-button size="small" :disabled="!hasPrev" title="上一条 (W / ↑)" @click="prev">
          <el-icon><ArrowUp /></el-icon>
          上一条
        </el-button>
        <el-button size="small" :disabled="!hasNext" title="下一条 (S / ↓)" @click="next">
          下一条
          <el-icon><ArrowDown /></el-icon>
        </el-button>
      </div>
    </div>
  </el-dialog>
</template>

<style scoped>
.dlg-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding-right: 26px;
  min-width: 0;
  cursor: default;
}

.dlg-title-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: 1;
  min-width: 0;
}

.kind-badge {
  flex: 0 0 auto;
}

.dlg-title {
  flex: 1;
  min-width: 0;
  font-size: 14px;
  font-weight: 600;
  color: #303133;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.dlg-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: 0 0 auto;
}

.zoom-toggle-btn {
  color: #606266;
}

.zoom-toggle-btn:hover {
  color: #409eff;
}

.meta-text {
  font-size: 12px;
  color: #909399;
}

.shortcut-hint {
  font-size: 11px;
  color: #b1b3b8;
  margin-left: 4px;
}

.footer-meta {
  display: flex;
  align-items: center;
  gap: 10px;
  flex: 1;
  min-width: 0;
  flex-wrap: wrap;
}

.stage {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 100%;
  height: min(62vh, 460px);
  background: #101216;
  border-radius: 6px;
  overflow: hidden;
  transition: height 0.16s ease;
}

.stage.stage-expanded {
  height: calc(86vh - 116px);
}

.stage.stage-fullscreen,
.stage:fullscreen {
  width: 100vw;
  height: 100vh;
  border-radius: 0;
}

.preview-video,
.preview-img {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
  outline: none;
}

.preview-video {
  width: 100%;
  height: 100%;
}

.preview-img {
  transition: transform 0.12s ease;
  user-select: none;
}

.img-zoom-bar {
  position: absolute;
  right: 12px;
  bottom: 12px;
  z-index: 4;
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 3px 6px;
  border-radius: 999px;
  background: rgba(16, 18, 22, 0.72);
  border: 1px solid rgba(255, 255, 255, 0.14);
  backdrop-filter: blur(6px);
}

.iz-btn,
.iz-pct {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  height: 24px;
  padding: 0 6px;
  border: none;
  border-radius: 12px;
  background: transparent;
  color: #e5eaf3;
  font-size: 12px;
  cursor: pointer;
}

.iz-btn:hover,
.iz-pct:hover {
  background: rgba(255, 255, 255, 0.14);
  color: #fff;
}

.error-overlay {
  position: absolute;
  inset: 0;
  z-index: 3;
  display: flex;
  align-items: center;
  justify-content: center;
  background: #101216;
}

.error-box {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 10px;
  padding: 20px;
  text-align: center;
}

.error-text {
  margin: 0;
  color: #dcdfe6;
  font-size: 13px;
  max-width: 460px;
  line-height: 1.5;
}

.osd-toast {
  position: absolute;
  top: 14px;
  left: 50%;
  transform: translateX(-50%);
  z-index: 5;
  max-width: 75%;
  padding: 6px 14px;
  border-radius: 999px;
  background: rgba(16, 18, 22, 0.76);
  border: 1px solid rgba(255, 255, 255, 0.14);
  color: #f4f6f9;
  font-size: 12px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  pointer-events: none;
}

.osd-fade-enter-active,
.osd-fade-leave-active {
  transition: opacity 0.15s ease;
}

.osd-fade-enter-from,
.osd-fade-leave-to {
  opacity: 0;
}

.dlg-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-top: 10px;
}

.nav-btns {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: 0 0 auto;
}
</style>

<style>
.preview-dialog {
  transition: width 0.16s ease;
}

.preview-dialog .el-dialog__header {
  padding: 12px 16px 8px;
  margin-right: 0;
}

.preview-dialog .el-dialog__body {
  padding: 6px 16px 14px;
}
</style>
