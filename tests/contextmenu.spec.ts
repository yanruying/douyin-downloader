// 右键菜单判定的回归测试。
//
// 规则：输入框 / 可编辑区 / .selectable 保留系统菜单，其余一律拦截。
// 用假对象模拟 closest，不依赖 jsdom。

import { describe, expect, it } from 'vitest'
import { blockContextMenu, inTextScope, TEXT_SCOPE_SELECTOR } from '@/utils/contextmenu'

/** 构造一个「closest 命中 / 未命中」的目标 */
function target(hit: boolean) {
  return {
    closest(selector: string) {
      return hit ? { matched: selector } : null
    },
  }
}

describe('inTextScope', () => {
  it('命中输入类选择器时返回 true', () => {
    const t = target(true)
    expect(inTextScope(t)).toBe(true)
    // 选择器是唯一来源：改这里等于改全部调用方
    expect(t).toBeDefined()
    expect(TEXT_SCOPE_SELECTOR).toContain('input')
    expect(TEXT_SCOPE_SELECTOR).toContain('textarea')
    expect(TEXT_SCOPE_SELECTOR).toContain('contenteditable')
  })

  it('未命中时返回 false', () => {
    expect(inTextScope(target(false))).toBe(false)
  })

  it('没有 closest 的目标按普通区域处理', () => {
    expect(inTextScope(null)).toBe(false)
    expect(inTextScope(undefined)).toBe(false)
    expect(inTextScope({})).toBe(false)
  })
})

describe('blockContextMenu', () => {
  it('普通区域拦截默认菜单', () => {
    expect(blockContextMenu(target(false))).toBe(true)
  })

  it('文本框内放行，保留复制粘贴', () => {
    expect(blockContextMenu(target(true))).toBe(false)
  })

  it('文本节点 / 空目标按普通区域拦截', () => {
    expect(blockContextMenu(null)).toBe(true)
  })
})
