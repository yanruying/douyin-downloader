<script setup lang="ts">
// 作品表格 + 类型过滤 + 全选/反选。
//
// 交互要求：
//   - 复选框加大（默认 14px 太小，易点错）
//   - Ctrl+A 全选（表格未聚焦时也生效）
//   - 鼠标框选：按住左键拖拽划过行即选中
//
// 选中状态自己维护成 Set<string>，不走 el-table 内置 selection：
// 内置方案要对每一行调用 toggleRowSelection，几千行时全选/框选
// 每次鼠标移动都会触发上千次组件更新，界面直接卡死。
//
// 渲染也做窗口化：默认只渲染前 RENDER_STEP 行，滚到底部再追加。
// 几千行 DOM 一次性铺出来同样会卡住，而列表本身还在继续增量到达。

import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import type { TaskRow, TaskKind } from '@/types/models'
import { KIND_LABEL } from '@/types/models'
import { computeMarqueeBox, filterTasks } from '@/utils/filter'
import type { Bounds, RectBox } from '@/utils/filter'
import { applyCheckboxClick, applyRowClick } from '@/utils/selection'

const props = defineProps<{
  rows: TaskRow[]
  search?: string
  disabled: boolean
}>()

const emit = defineEmits<{
  'update:selected': [ids: string[]]
  'update:visible-count': [count: number]
  /** 双击某行：请求预览该作品 */
  preview: [row: TaskRow]
  /** 右键某行：同步当前命中行给右键菜单 */
  'row-contextmenu': [row: TaskRow]
}>()

const wrapRef = ref<HTMLElement>()
const typeFilter = ref<TaskKind[]>(['video', 'image', 'live'])

/** 选中集合。整体替换而不是原地改，才能被 Vue 追踪。 */
const selected = ref<Set<string>>(new Set())
/** Windows 风格区间选择的锚点索引（对应 visibleRows 下标） */
let anchorIndex: number | null = null
/** 最近一次点击复选框时是否按住 Shift（el-checkbox 的 @change 不带原生事件） */
let checkboxShiftDown = false

/** 已渲染行数窗口 */
const RENDER_STEP = 150
const renderLimit = ref(RENDER_STEP)

const visibleRows = computed(() => filterTasks(props.rows, typeFilter.value, props.search ?? ''))
const renderedRows = computed(() => visibleRows.value.slice(0, renderLimit.value))
const emptyText = computed(() => {
  if (!props.rows.length) return '还没有作品，先获取一次'
  if (props.search?.trim()) return '没有匹配的作品'
  return '当前类型过滤下没有作品'
})

const allSelected = computed(() => {
  const n = visibleRows.value.length
  if (n === 0) return false
  // 先比数量：选中数少于可见行数时不可能全选，直接跳过 O(n) 遍历。
  // 拖拽框选时 selected 每次 mousemove 都变，几千行下这个短路很重要。
  if (selected.value.size < n) return false
  return visibleRows.value.every((r) => selected.value.has(r.id))
})
const someSelected = computed(() => !allSelected.value && selected.value.size > 0)

const kindTag = (k: TaskKind) =>
  ({ video: 'primary', image: 'success', live: 'warning' })[k] as
    | 'primary'
    | 'success'
    | 'warning'

function emitSelected() {
  emit('update:selected', [...selected.value])
}

function commit(next: Set<string>) {
  selected.value = next
  emitSelected()
}

function onCheckboxPointerDown(e: MouseEvent) {
  checkboxShiftDown = e.shiftKey
  if (e.shiftKey) e.preventDefault()
}

function toggle(id: string, on: boolean) {
  const idx = visibleRows.value.findIndex((r) => r.id === id)
  const useShift = checkboxShiftDown
  checkboxShiftDown = false
  if (idx < 0) {
    const next = new Set(selected.value)
    if (on) next.add(id)
    else next.delete(id)
    commit(next)
    return
  }
  const ids = visibleRows.value.map((r) => r.id)
  const res = applyCheckboxClick(ids, selected.value, anchorIndex, idx, on, useShift)
  anchorIndex = res.anchor
  commit(res.selected)
}

function toggleAll() {
  anchorIndex = null
  if (allSelected.value) {
    commit(new Set())
    return
  }
  commit(new Set(visibleRows.value.map((r) => r.id)))
}

function selectAll() {
  anchorIndex = null
  commit(new Set(visibleRows.value.map((r) => r.id)))
}

function invert() {
  anchorIndex = null
  const next = new Set<string>()
  for (const r of visibleRows.value) {
    if (!selected.value.has(r.id)) next.add(r.id)
  }
  commit(next)
}

function clearSelection() {
  anchorIndex = null
  commit(new Set())
}

// ---------------- Ctrl+A 全选 ----------------
function onKeydown(e: KeyboardEvent) {
  if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== 'a') return
  // 输入框里按 Ctrl+A 应该是选中文本，不是全选表格
  const el = e.target as HTMLElement | null
  const tag = el?.tagName?.toLowerCase()
  if (tag === 'input' || tag === 'textarea' || el?.isContentEditable) return
  if (!visibleRows.value.length) return
  e.preventDefault()
  selectAll()
}

// ---------------- 鼠标框选（带可视拖动方框与边缘自动滚动） ----------------
const DRAG_THRESHOLD = 4
const AUTO_SCROLL_EDGE = 28
const AUTO_SCROLL_SPEED = 14

const dragging = ref(false)
const didDrag = ref(false)
const marqueeBox = ref<RectBox | null>(null)

let startClientX = 0
let startClientY = 0
/** 起点相对表格内容顶部的 Y 偏移（含 scrollTop），滚屏时选框起点仍锚定在原行 */
let startContentY = 0
let lastClientX = 0
let lastClientY = 0
let lastDragEndAt = 0
let autoScrollRaf = 0
let dragBase = new Set<string>()
/** 按下时命中的行下标与修饰键：若未触发拖拽则在松手时按 Windows 规则提交单/Ctrl 点击 */
let downRowIdx = -1
let downCtrl = false
let downShift = false

function getScrollWrap(): HTMLElement | null {
  return wrapRef.value?.querySelector<HTMLElement>('.el-scrollbar__wrap') ?? null
}

/** 表格主体可视区（不含表头与滚动条），选框严格裁切在它内部 */
function getBodyBounds(): Bounds | null {
  const scroll = getScrollWrap()
  if (!scroll) return null
  const r = scroll.getBoundingClientRect()
  return {
    left: r.left,
    top: r.top,
    right: r.left + scroll.clientWidth,
    bottom: r.top + scroll.clientHeight,
  }
}

/**
 * 由屏幕坐标定位行号。
 * el-table 渲染的 tbody tr 不带 data-row-key 属性，
 * 因此按 DOM 顺序索引再映射到 renderedRows。
 */
function rowIndexAt(clientY: number): number {
  const rows = wrapRef.value?.querySelectorAll<HTMLElement>('tbody tr')
  if (!rows?.length) return -1
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i].getBoundingClientRect()
    if (clientY >= r.top && clientY <= r.bottom) return i
  }
  return -1
}

/** 与纵向区间 [y1, y2] 相交的行索引范围（含端点，自动处理上下方向） */
function rowRange(y1: number, y2: number): [number, number] {
  const lo = Math.min(y1, y2)
  const hi = Math.max(y1, y2)
  const rows = wrapRef.value?.querySelectorAll<HTMLElement>('tbody tr')
  if (!rows?.length) return [-1, -1]
  let first = -1
  let last = -1
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i].getBoundingClientRect()
    if (r.bottom >= lo && r.top <= hi) {
      if (first < 0) first = i
      last = i
    }
  }
  return [first, last]
}

function updateDragSelection() {
  const wrap = wrapRef.value
  const scroll = getScrollWrap()
  const body = getBodyBounds()
  if (!wrap || !scroll || !body) return

  const anchorScreenY = startContentY - scroll.scrollTop + body.top

  if (didDrag.value) {
    marqueeBox.value = computeMarqueeBox(
      startClientX,
      anchorScreenY,
      lastClientX,
      lastClientY,
      wrap.getBoundingClientRect(),
      body,
    )
  }

  const [first, last] = rowRange(anchorScreenY, lastClientY)
  const next = new Set(dragBase)
  if (first >= 0) {
    // DOM 行序与 renderedRows 一一对应（el-table 按 :data 顺序渲染）
    for (let i = first; i <= last; i++) {
      const row = renderedRows.value[i]
      if (row) next.add(row.id)
    }
  }
  // 拖拽过程中不 emit：一次拖拽会触发几十次 mousemove，
  // 每次都往上抛会让父组件的选择计数持续重渲染。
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
  const scroll = getScrollWrap()
  const body = getBodyBounds()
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
  const body = getBodyBounds()
  if (!body) return
  if (
    lastClientY < body.top + AUTO_SCROLL_EDGE ||
    lastClientY > body.bottom - AUTO_SCROLL_EDGE
  ) {
    autoScrollRaf = window.requestAnimationFrame(stepAutoScroll)
  }
}

function onMouseDown(e: MouseEvent) {
  // 只处理表格主体内的左键点击/拖拽；点到复选框/表头/滚动条就交给原生行为
  if (e.button !== 0 || props.disabled || !renderedRows.value.length) return
  const target = e.target as HTMLElement
  if (
    target.closest('.el-checkbox') ||
    target.closest('th') ||
    target.closest('.el-table__header') ||
    target.closest('.el-scrollbar__bar')
  ) {
    return
  }
  const scroll = getScrollWrap()
  const body = getBodyBounds()
  if (!scroll || !body) return
  if (
    e.clientX < body.left ||
    e.clientX > body.right ||
    e.clientY < body.top ||
    e.clientY > body.bottom
  ) {
    return
  }

  const hitIdx = rowIndexAt(e.clientY)
  const ctrl = e.ctrlKey || e.metaKey
  const shift = e.shiftKey

  // Shift+点击行：严格按 Windows 资源管理器规则选中 [anchor..hitIdx] 首尾区间
  if (shift && hitIdx >= 0) {
    e.preventDefault()
    const ids = visibleRows.value.map((r) => r.id)
    const res = applyRowClick(ids, selected.value, anchorIndex, hitIdx, { shift: true, ctrl })
    anchorIndex = res.anchor
    commit(res.selected)
    return
  }

  dragging.value = true
  didDrag.value = false
  marqueeBox.value = null
  startClientX = e.clientX
  startClientY = e.clientY
  lastClientX = e.clientX
  lastClientY = e.clientY
  startContentY = e.clientY - body.top + scroll.scrollTop
  downRowIdx = hitIdx
  downCtrl = ctrl
  downShift = shift

  // Ctrl 拖拽 = 在原选择上追加；普通拖拽 = 重新开始
  dragBase = ctrl ? new Set(selected.value) : new Set()
  if (hitIdx >= 0 && !ctrl) {
    // 普通点击立刻高亮该行并更新锚点（如果继续拖动则无缝展开成框选）
    const ids = visibleRows.value.map((r) => r.id)
    const res = applyRowClick(ids, selected.value, anchorIndex, hitIdx, {
      shift: false,
      ctrl: false,
    })
    anchorIndex = res.anchor
    selected.value = res.selected
  }
  document.body.style.userSelect = 'none'
}

function onMouseMove(e: MouseEvent) {
  if (!dragging.value) return
  e.preventDefault()
  lastClientX = e.clientX
  lastClientY = e.clientY
  if (!didDrag.value && Math.hypot(e.clientX - startClientX, e.clientY - startClientY) >= DRAG_THRESHOLD) {
    didDrag.value = true
  }
  if (didDrag.value) {
    updateDragSelection()
    ensureAutoScroll()
  }
}

function finishDrag() {
  if (!dragging.value) return
  const dragged = didDrag.value
  if (dragged) {
    lastDragEndAt = Date.now()
    if (downRowIdx >= 0) anchorIndex = downRowIdx
  } else if (downRowIdx >= 0 && downCtrl && !downShift) {
    // Ctrl+单击（无拖动）：按 Windows 规则切换该行选中态并更新锚点
    const ids = visibleRows.value.map((r) => r.id)
    const res = applyRowClick(ids, selected.value, anchorIndex, downRowIdx, {
      shift: false,
      ctrl: true,
    })
    anchorIndex = res.anchor
    selected.value = res.selected
  } else if (downRowIdx < 0 && !downCtrl) {
    // 点击空白处取消选择
    anchorIndex = null
    selected.value = new Set()
  }
  stopAutoScroll()
  dragging.value = false
  didDrag.value = false
  marqueeBox.value = null
  downRowIdx = -1
  downCtrl = false
  downShift = false
  document.body.style.userSelect = ''
  emitSelected()
}

onMounted(() => {
  window.addEventListener('keydown', onKeydown)
  window.addEventListener('mousemove', onMouseMove)
  window.addEventListener('mouseup', finishDrag)
  window.addEventListener('blur', finishDrag)
  // 滚到底部附近就追加一批行
  const body = getScrollWrap()
  body?.addEventListener('scroll', onScroll, { passive: true })
})

onUnmounted(() => {
  stopAutoScroll()
  window.removeEventListener('keydown', onKeydown)
  window.removeEventListener('mousemove', onMouseMove)
  window.removeEventListener('mouseup', finishDrag)
  window.removeEventListener('blur', finishDrag)
  const body = getScrollWrap()
  body?.removeEventListener('scroll', onScroll)
  document.body.style.userSelect = ''
})

function onScroll(e: Event) {
  const el = e.target as HTMLElement
  if (!el) return
  // 距底部不足 300px 再追加，避免滚动时反复触发
  if (el.scrollTop + el.clientHeight < el.scrollHeight - 300) return
  if (renderLimit.value >= visibleRows.value.length) return
  renderLimit.value = Math.min(visibleRows.value.length, renderLimit.value + RENDER_STEP)
}

// 过滤或搜索变化：把不可见行移出选择，并把渲染窗口回到初始步长
watch([typeFilter, () => props.search ?? ''], () => {
  renderLimit.value = RENDER_STEP
  anchorIndex = null
  if (props.disabled || !selected.value.size) return
  const keep = new Set(visibleRows.value.map((r) => r.id))
  const kept = new Set([...selected.value].filter((id) => keep.has(id)))
  if (kept.size === selected.value.size) return
  commit(kept)
})

watch(
  () => visibleRows.value.length,
  (n) => emit('update:visible-count', n),
  { immediate: true },
)

// 数据被整体替换（重新抓取/清空）时复位选择与渲染窗口
watch(
  () => props.rows,
  () => {
    anchorIndex = null
    if (selected.value.size) commit(new Set())
    renderLimit.value = RENDER_STEP
  },
)

// 类型过滤把行数压到窗口以内时，把窗口收回初始值，
// 否则切回全类型会一次性铺出之前累积的渲染量
watch(visibleRows, (rows) => {
  if (renderLimit.value > RENDER_STEP && rows.length < renderLimit.value) {
    renderLimit.value = Math.max(RENDER_STEP, Math.min(rows.length, renderLimit.value))
  }
})

defineExpose({
  selectAll,
  invert,
  clearSelection,
  getVisibleRows: () => visibleRows.value,
})

/**
 * 双击预览。
 *
 * 不用 el-table 的 row-dblclick：它在拖拽框选结束时也会触发一次
 * （mousedown → 拖 → mouseup 被识别成双击序列），用户框选完就莫名其妙
 * 弹浏览器。改为自行判定「两次点击落在同一行且间隔够短且没拖动过」。
 */
let lastClickAt = 0
let lastClickId = ''

function onRowClick(row: TaskRow, _col: unknown, e?: MouseEvent) {
  // Shift / Ctrl 多选操作绝不触发双击预览
  if (e && (e.shiftKey || e.ctrlKey || e.metaKey)) return
  const now = Date.now()
  // 框选刚松手时浏览器紧跟着派发一次 click，忽略它避免误触双击预览
  if (now - lastDragEndAt < 120) return
  const same = row.id === lastClickId && now - lastClickAt < 400
  lastClickAt = now
  lastClickId = row.id
  // 拖拽过程中不触发：拖完松手不该顺手打开浏览器
  if (!same || dragging.value) return
  lastClickId = ''
  emit('preview', row)
}
function onRowContextMenu(row: TaskRow) {
  emit('row-contextmenu', row)
}
</script>

<template>
  <div ref="wrapRef" class="table-wrap" @mousedown="onMouseDown">
    <el-table
      :data="renderedRows"
      height="100%"
      size="small"
      border
      stripe
      row-key="id"
      class="task-table"
      :empty-text="emptyText"
      @row-click="onRowClick"
      @row-contextmenu="onRowContextMenu"
    >
      <!-- 自建复选框列：不用 type="selection"。
           内置 selection 需要逐行 toggleRowSelection，几千行时全选会卡死。 -->
      <el-table-column width="52" align="center">
        <template #header>
          <el-checkbox
            :model-value="allSelected"
            :indeterminate="someSelected"
            :disabled="disabled"
            @change="toggleAll"
          />
        </template>
        <template #default="{ row }">
          <el-checkbox
            :model-value="selected.has(row.id)"
            :disabled="disabled"
            @mousedown.capture="onCheckboxPointerDown"
            @change="(v: any) => toggle(row.id, !!v)"
          />
        </template>
      </el-table-column>
      <el-table-column label="#" type="index" width="52" align="center" />
      <el-table-column prop="date" label="发布日期" width="100" align="center" />
      <el-table-column prop="desc" label="描述" min-width="280">
        <template #default="{ row }">
          <div class="cell-wrap">{{ row.desc }}</div>
        </template>
      </el-table-column>
      <el-table-column prop="mix" label="合集" width="110" show-overflow-tooltip />
      <el-table-column label="类型" width="88" align="center" header-align="center">
        <template #header>
          <!-- 用 el-popover + checkbox-group 而不是 el-dropdown:
               dropdown-item 会拦截内部复选框的点击事件，且点击后默认收起面板，
               导致「点了没反应」。popover 不抢事件，适合多选过滤。 -->
          <el-popover
            placement="bottom"
            :width="140"
            trigger="click"
            :disabled="disabled"
          >
            <template #reference>
              <span class="type-header">
                类型
                <el-icon :size="12"><ArrowDown /></el-icon>
              </span>
            </template>
            <el-checkbox-group v-model="typeFilter" class="filter-group">
              <el-checkbox
                v-for="k in (['video', 'image', 'live'] as TaskKind[])"
                :key="k"
                :value="k"
                :label="KIND_LABEL[k]"
              />
            </el-checkbox-group>
          </el-popover>
        </template>
        <template #default="{ row }">
          <el-tag :type="kindTag(row.kind as TaskKind)" size="small" effect="light">
            {{ KIND_LABEL[row.kind as TaskKind] }}
          </el-tag>
        </template>
      </el-table-column>
    </el-table>

    <div
      v-if="marqueeBox"
      class="marquee-box"
      :style="{
        left: `${marqueeBox.left}px`,
        top: `${marqueeBox.top}px`,
        width: `${marqueeBox.width}px`,
        height: `${marqueeBox.height}px`,
      }"
    />
  </div>
</template>

<style scoped>
.table-wrap {
  position: relative;
  flex: 1;
  min-height: 0;
  /* 拖拽框选时不要选中文本 */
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

/* 双击可预览：行上给出手型光标做提示 */
.task-table :deep(.el-table__body tr) {
  cursor: pointer;
}

.type-header {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 2px;
  cursor: pointer;
  color: #606266;
  width: 100%;
  /* 用 line-height 与 th 的高度对齐，而不是 height:100%：
     el-table 的 th 里还套了一层 div.cell，高度撑不满会导致内容贴顶 */
  line-height: 23px;
  vertical-align: middle;
}

.type-header:hover {
  color: #409eff;
}
</style>

<style>
/* 复选框尺寸 20px。el-table 的 size="small" 会附加 .el-checkbox--small，
   其 .el-checkbox__inner 固定为 12px 且权重高于外层容器规则，
   因此用 .el-table__cell 前缀提高权重并显式覆盖 small 变体。 */
.table-wrap .el-table .el-table__cell .el-checkbox__inner,
.table-wrap .el-table .el-checkbox--small .el-checkbox__inner {
  width: 20px !important;
  height: 20px !important;
  border-radius: 3px;
}

.table-wrap .el-table .el-table__cell .el-checkbox__inner::after {
  width: 5px !important;
  height: 10px !important;
  border-width: 2px !important;
}

/* 勾号视觉居中：EP 用 translate(-45%,-60%)，放大后需按比例微调 */
.table-wrap .el-table .el-checkbox__input.is-checked .el-checkbox__inner::after {
  transform: translate(-45%, -60%) rotate(45deg) scaleY(1) translateY(-1px);
}

/* 半选横线按新尺寸居中 */
.table-wrap .el-table .el-checkbox__input.is-indeterminate .el-checkbox__inner::before {
  height: 3px;
  top: 7px;
}

.table-wrap .el-table .el-checkbox {
  height: 26px;
  display: inline-flex;
  align-items: center;
}

.table-wrap .el-table .el-table__cell {
  padding-top: 4px;
  padding-bottom: 4px;
}

.filter-group {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 2px;
}

.filter-group .el-checkbox {
  margin-right: 0;
  height: 26px;
}
</style>
