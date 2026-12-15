import type { TaskKind, TaskRow } from '@/types/models'

/**
 * 按类型与关键词筛选作品列表。
 *
 * 关键词支持空格分隔的多词 AND 匹配（忽略大小写），同时匹配
 * 文案、合集、发布日期、作者昵称与作品 ID，方便大列表与批量获取时快速定位。
 */
export function filterTasks(
  rows: TaskRow[],
  types: readonly TaskKind[],
  query: string,
): TaskRow[] {
  const tokens = query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)

  const typeSet = new Set<TaskKind>(types)
  if (!tokens.length) {
    return rows.filter((r) => typeSet.has(r.kind))
  }

  return rows.filter((r) => {
    if (!typeSet.has(r.kind)) return false
    const haystack = `${r.desc}\0${r.mix}\0${r.date}\0${r.ownerNickname}\0${r.awemeId}`.toLowerCase()
    return tokens.every((tk) => haystack.includes(tk))
  })
}

export interface RectBox {
  left: number
  top: number
  width: number
  height: number
}

export interface Bounds {
  left: number
  top: number
  right: number
  bottom: number
}

/**
 * 根据拖拽起点与当前点计算相对于容器的选框矩形，并裁切在表格主体可视区域内。
 *
 * `startX/startY` 与 `curX/curY` 为视口坐标（clientX/clientY），
 * `wrap` 为选框定位父容器（`.table-wrap`）的 rect，
 * `body` 为表格主体可视区（不含表头与滚动条）的 rect。
 */
export function computeMarqueeBox(
  startX: number,
  startY: number,
  curX: number,
  curY: number,
  wrap: Bounds,
  body: Bounds,
): RectBox | null {
  const clampX = (x: number) => Math.min(body.right, Math.max(body.left, x))
  const clampY = (y: number) => Math.min(body.bottom, Math.max(body.top, y))

  const x1 = clampX(startX)
  const y1 = clampY(startY)
  const x2 = clampX(curX)
  const y2 = clampY(curY)

  const left = Math.min(x1, x2) - wrap.left
  const top = Math.min(y1, y2) - wrap.top
  const width = Math.abs(x2 - x1)
  const height = Math.abs(y2 - y1)

  if (width < 1 && height < 1) return null
  return {
    left,
    top,
    width: Math.max(2, width),
    height: Math.max(2, height),
  }
}
