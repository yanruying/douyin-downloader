// 右键菜单开关的判定逻辑。
//
// WebView 自带的菜单（后退、刷新、另存为、检查…）在桌面应用里没有意义，
// 全窗口一律禁掉；但输入类元素要留 —— 没有系统菜单就没法「粘贴 / 全选」。
//
// 单独抽成函数是为了能脱离 DOM 做单元测试（tests/contextmenu.spec.ts）。

/** 允许系统右键菜单的范围：输入框、可编辑区，以及显式标记为可选中文本的区域 */
export const TEXT_SCOPE_SELECTOR =
  'input, textarea, [contenteditable="true"], .selectable'

/** 只要能提供 closest 就够，方便用假对象测试 */
type ClosestCapable = { closest?: (selector: string) => unknown } | null | undefined

/** 目标是否落在「保留系统菜单」的范围内 */
export function inTextScope(target: ClosestCapable): boolean {
  return typeof target?.closest === 'function' && target.closest(TEXT_SCOPE_SELECTOR) != null
}

/** 是否要拦截默认右键菜单（true = 调 preventDefault） */
export function blockContextMenu(target: ClosestCapable): boolean {
  return !inTextScope(target)
}
