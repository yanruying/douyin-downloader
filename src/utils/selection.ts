/**
 * 参考 Windows 资源管理器的列表多选逻辑（锚点 + Shift 区间 + Ctrl 单项切换）。
 *
 * 规则：
 * - 普通点击第 i 项：仅选中第 i 项，锚点移到 i。
 * - Ctrl+点击第 i 项：切换第 i 项选中态（已选则取消，未选则加入），锚点移到 i。
 * - Shift+点击第 i 项：选中 [anchor..i] 闭区间并替换原有选择；锚点保持不变，
 *   因此连续 Shift+点击可自由伸缩区间。
 * - Ctrl+Shift+点击第 i 项：把 [anchor..i] 闭区间并入原有选择；锚点保持不变。
 * - 复选框普通点击：切换单项并将锚点移到 i；Shift+点击复选框：将 [anchor..i] 统一置为目标勾选态。
 */

export interface SelectionState {
  selected: Set<string>
  anchor: number | null
}

export interface ClickMods {
  shift: boolean
  ctrl: boolean
}

export function applyRowClick(
  ids: readonly string[],
  currentSelected: ReadonlySet<string>,
  anchor: number | null,
  index: number,
  mods: ClickMods,
): SelectionState {
  if (index < 0 || index >= ids.length) {
    return { selected: new Set(currentSelected), anchor }
  }
  const targetId = ids[index]

  if (mods.shift) {
    const start = anchor !== null && anchor >= 0 && anchor < ids.length ? anchor : index
    const lo = Math.min(start, index)
    const hi = Math.max(start, index)
    const next = mods.ctrl ? new Set(currentSelected) : new Set<string>()
    for (let i = lo; i <= hi; i++) {
      next.add(ids[i])
    }
    return { selected: next, anchor: anchor !== null && anchor < ids.length ? anchor : index }
  }

  if (mods.ctrl) {
    const next = new Set(currentSelected)
    if (next.has(targetId)) next.delete(targetId)
    else next.add(targetId)
    return { selected: next, anchor: index }
  }

  return { selected: new Set([targetId]), anchor: index }
}

export function applyCheckboxClick(
  ids: readonly string[],
  currentSelected: ReadonlySet<string>,
  anchor: number | null,
  index: number,
  checked: boolean,
  shift: boolean,
): SelectionState {
  if (index < 0 || index >= ids.length) {
    return { selected: new Set(currentSelected), anchor }
  }

  if (shift && anchor !== null && anchor >= 0 && anchor < ids.length) {
    const lo = Math.min(anchor, index)
    const hi = Math.max(anchor, index)
    const next = new Set(currentSelected)
    for (let i = lo; i <= hi; i++) {
      if (checked) next.add(ids[i])
      else next.delete(ids[i])
    }
    return { selected: next, anchor }
  }

  const next = new Set(currentSelected)
  if (checked) next.add(ids[index])
  else next.delete(ids[index])
  return { selected: next, anchor: index }
}
