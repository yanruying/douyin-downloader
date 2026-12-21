<script setup lang="ts">
// 自绘右键菜单（只在作品列表页）。
//
// 浏览器/WebView 的默认右键菜单（后退、刷新、另存为…）在桌面应用里毫无意义，
// 还会挡住操作，所以全局禁用 —— 但这件事由 App.vue 统管，本组件只负责
// 「在这张表格上换成三个动作」。
//
// 实现要点：
// - 菜单动作只对 .table-wrap 内的右键生效
// - 菜单位置贴边时自动翻转，避免超出视口
// - 点击其它地方 / Esc / 滚动都关闭

import { onMounted, onUnmounted, ref } from 'vue'
import type { TaskRow } from '@/types/models'
import { inTextScope } from '@/utils/contextmenu'

const props = defineProps<{
  /** 只有为 true 时才替换默认菜单（作品列表页） */
  enabled: boolean
  /** 空列表或下载中时禁用列表编辑动作项 */
  disabled: boolean
  /** 右键命中的作品行（点在空白区时为 null） */
  row: TaskRow | null
}>()

const emit = defineEmits<{
  preview: [row: TaskRow]
  openBrowser: [row: TaskRow]
  clear: []
  selectAll: []
  invert: []
}>()

const visible = ref(false)
const showRowActions = ref(false)
const x = ref(0)
const y = ref(0)
const menuRef = ref<HTMLElement>()

const MENU_W = 148

function open(clientX: number, clientY: number, withRow: boolean) {
  showRowActions.value = withRow
  const menuH = withRow ? 5 * 34 + 26 : 3 * 34 + 17
  // 贴边翻转：菜单不能超出窗口
  const maxX = window.innerWidth - MENU_W - 4
  const maxY = window.innerHeight - menuH - 4
  x.value = Math.min(clientX, maxX)
  y.value = Math.min(clientY, maxY)
  visible.value = true
}

function close() {
  visible.value = false
}

function onContextMenu(e: MouseEvent) {
  if (!props.enabled) return // 其它页面：什么都不做（全局拦截由 App.vue 负责）

  const target = e.target as HTMLElement | null
  // 只在作品表格区域内生效；输入框等仍走系统菜单（App.vue 已放行）
  const inTable = !!target?.closest?.('.table-wrap')
  if (!inTable || inTextScope(target)) {
    close()
    return
  }
  e.preventDefault()
  const onRow = !!target?.closest?.('tbody tr, .task-card') && !!props.row
  open(e.clientX, e.clientY, onRow)
}

function onMouseDown(e: MouseEvent) {
  if (!visible.value) return
  if (menuRef.value?.contains(e.target as Node)) return
  close()
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') close()
}

function runRow(action: 'preview' | 'openBrowser') {
  const row = props.row
  close()
  if (!row) return
  if (action === 'preview') emit('preview', row)
  else emit('openBrowser', row)
}

function run(action: 'clear' | 'selectAll' | 'invert') {
  close()
  if (props.disabled) return
  if (action === 'clear') emit('clear')
  else if (action === 'selectAll') emit('selectAll')
  else emit('invert')
}

onMounted(() => {
  window.addEventListener('contextmenu', onContextMenu)
  window.addEventListener('mousedown', onMouseDown, true)
  window.addEventListener('keydown', onKeydown)
  window.addEventListener('scroll', close, true)
})

onUnmounted(() => {
  window.removeEventListener('contextmenu', onContextMenu)
  window.removeEventListener('mousedown', onMouseDown, true)
  window.removeEventListener('keydown', onKeydown)
  window.removeEventListener('scroll', close, true)
})
</script>

<template>
  <teleport to="body">
    <div
      v-if="visible"
      ref="menuRef"
      class="ctx-menu"
      :style="{ left: `${x}px`, top: `${y}px` }"
    >
      <template v-if="showRowActions && row">
        <button class="ctx-item" @click="runRow('preview')">
          <el-icon :size="14"><VideoPlay /></el-icon>
          预览作品
        </button>
        <button class="ctx-item" @click="runRow('openBrowser')">
          <el-icon :size="14"><TopRight /></el-icon>
          在浏览器打开
        </button>
        <div class="ctx-sep" />
      </template>
      <button class="ctx-item" :disabled="disabled" @click="run('selectAll')">
        <el-icon :size="14"><Select /></el-icon>
        全选
      </button>
      <button class="ctx-item" :disabled="disabled" @click="run('invert')">
        <el-icon :size="14"><Switch /></el-icon>
        反选
      </button>
      <div class="ctx-sep" />
      <button class="ctx-item danger" :disabled="disabled" @click="run('clear')">
        <el-icon :size="14"><Delete /></el-icon>
        清空列表
      </button>
    </div>
  </teleport>
</template>

<style scoped>
.ctx-menu {
  position: fixed;
  z-index: 3000;
  min-width: 148px;
  padding: 4px;
  background: #fff;
  border: 1px solid #e4e7ed;
  border-radius: 6px;
  box-shadow: 0 6px 20px rgba(0, 0, 0, 0.12);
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
