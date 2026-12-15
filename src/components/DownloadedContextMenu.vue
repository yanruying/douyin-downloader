<script setup lang="ts">
// 「已下载」页面自绘右键菜单：兼容列表模式与大图标模式。
//
// - 右键命中作品行/卡片：预览、系统播放器打开、文件夹定位、复制文件名、全选/反选、删除所选
// - 右键点在空白处：切换列表/大图标、全选/反选、刷新、打开下载目录
// - 自动贴边防溢出，点击外部 / Esc / 滚动时立即关闭

import { computed, onMounted, onUnmounted, ref } from 'vue'
import type { DownloadedFile } from '@/types/models'

const props = defineProps<{
  visible: boolean
  x: number
  y: number
  row: DownloadedFile | null
  selectedCount: number
  hasFiles: boolean
  viewMode: 'list' | 'grid'
}>()

const emit = defineEmits<{
  close: []
  preview: [row: DownloadedFile]
  openSystem: [row: DownloadedFile]
  reveal: [row: DownloadedFile]
  copyName: [row: DownloadedFile]
  selectAll: []
  invert: []
  deleteSelected: []
  toggleView: []
  refresh: []
  openRoot: []
}>()

const menuRef = ref<HTMLElement>()
const MENU_W = 168

const pos = computed(() => {
  const itemCount = props.row ? 7 : 5
  const sepCount = props.row ? 2 : 1
  const menuH = itemCount * 33 + sepCount * 9 + 10
  const maxX = Math.max(4, window.innerWidth - MENU_W - 6)
  const maxY = Math.max(4, window.innerHeight - menuH - 6)
  return {
    left: `${Math.min(props.x, maxX)}px`,
    top: `${Math.min(props.y, maxY)}px`,
  }
})

function onMouseDown(e: MouseEvent) {
  if (!props.visible) return
  if (menuRef.value?.contains(e.target as Node)) return
  emit('close')
}

function onKeydown(e: KeyboardEvent) {
  if (props.visible && e.key === 'Escape') emit('close')
}

function onScroll() {
  if (props.visible) emit('close')
}

function fire(fn: () => void) {
  emit('close')
  fn()
}

onMounted(() => {
  window.addEventListener('mousedown', onMouseDown, true)
  window.addEventListener('keydown', onKeydown)
  window.addEventListener('scroll', onScroll, true)
})

onUnmounted(() => {
  window.removeEventListener('mousedown', onMouseDown, true)
  window.removeEventListener('keydown', onKeydown)
  window.removeEventListener('scroll', onScroll, true)
})
</script>

<template>
  <teleport to="body">
    <div v-if="visible" ref="menuRef" class="dl-ctx-menu" :style="pos" @contextmenu.prevent>
      <template v-if="row">
        <button class="ctx-item" @click="fire(() => emit('preview', row!))">
          <el-icon :size="14"><VideoPlay /></el-icon>
          预览作品
        </button>
        <button class="ctx-item" @click="fire(() => emit('openSystem', row!))">
          <el-icon :size="14"><Monitor /></el-icon>
          用系统播放器打开
        </button>
        <button class="ctx-item" @click="fire(() => emit('reveal', row!))">
          <el-icon :size="14"><FolderOpened /></el-icon>
          在文件夹中定位
        </button>
        <button class="ctx-item" @click="fire(() => emit('copyName', row!))">
          <el-icon :size="14"><CopyDocument /></el-icon>
          复制文件名
        </button>
        <div class="ctx-sep" />
        <button class="ctx-item" :disabled="!hasFiles" @click="fire(() => emit('selectAll'))">
          <el-icon :size="14"><Select /></el-icon>
          全选
        </button>
        <button class="ctx-item" :disabled="!hasFiles" @click="fire(() => emit('invert'))">
          <el-icon :size="14"><Switch /></el-icon>
          反选
        </button>
        <div class="ctx-sep" />
        <button class="ctx-item danger" @click="fire(() => emit('deleteSelected'))">
          <el-icon :size="14"><Delete /></el-icon>
          删除{{ selectedCount > 1 ? `所选 (${selectedCount})` : '文件' }}
        </button>
      </template>

      <template v-else>
        <button class="ctx-item" @click="fire(() => emit('toggleView'))">
          <el-icon :size="14">
            <Grid v-if="viewMode === 'list'" />
            <List v-else />
          </el-icon>
          {{ viewMode === 'list' ? '切换到大图标' : '切换到列表' }}
        </button>
        <button class="ctx-item" :disabled="!hasFiles" @click="fire(() => emit('selectAll'))">
          <el-icon :size="14"><Select /></el-icon>
          全选
        </button>
        <button class="ctx-item" :disabled="!hasFiles" @click="fire(() => emit('invert'))">
          <el-icon :size="14"><Switch /></el-icon>
          反选
        </button>
        <div class="ctx-sep" />
        <button class="ctx-item" @click="fire(() => emit('refresh'))">
          <el-icon :size="14"><Refresh /></el-icon>
          刷新列表
        </button>
        <button class="ctx-item" @click="fire(() => emit('openRoot'))">
          <el-icon :size="14"><FolderOpened /></el-icon>
          打开下载目录
        </button>
      </template>
    </div>
  </teleport>
</template>

<style scoped>
.dl-ctx-menu {
  position: fixed;
  z-index: 3000;
  min-width: 168px;
  padding: 4px;
  background: #fff;
  border: 1px solid #e4e7ed;
  border-radius: 6px;
  box-shadow: 0 6px 20px rgba(0, 0, 0, 0.14);
  user-select: none;
}

.ctx-sep {
  height: 1px;
  margin: 4px 6px;
  background: #ebeef5;
}

.ctx-item {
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

.ctx-item:hover:not(:disabled) {
  background: #ecf5ff;
  color: #409eff;
}

.ctx-item.danger {
  color: #f56c6c;
}

.ctx-item.danger:hover:not(:disabled) {
  background: #fef0f0;
  color: #f56c6c;
}

.ctx-item:disabled {
  color: #c0c4cc;
  cursor: not-allowed;
}
</style>
