import { describe, expect, it } from 'vitest'
import { applyCheckboxClick, applyRowClick } from '@/utils/selection'

const IDS = ['a', 'b', 'c', 'd', 'e', 'f']

describe('Windows 风格多选逻辑', () => {
  it('普通点击仅选中单项并更新锚点', () => {
    const s1 = applyRowClick(IDS, new Set(['a', 'b']), 0, 3, { shift: false, ctrl: false })
    expect([...s1.selected]).toEqual(['d'])
    expect(s1.anchor).toBe(3)
  })

  it('Ctrl+点击切换单项并更新锚点', () => {
    const s1 = applyRowClick(IDS, new Set(['b']), 1, 4, { shift: false, ctrl: true })
    expect([...s1.selected].sort()).toEqual(['b', 'e'])
    expect(s1.anchor).toBe(4)

    const s2 = applyRowClick(IDS, s1.selected, s1.anchor, 1, { shift: false, ctrl: true })
    expect([...s2.selected]).toEqual(['e'])
    expect(s2.anchor).toBe(1)
  })

  it('Shift+点击按锚点选中首尾闭区间且保持锚点不变', () => {
    // 先点第 2 项（c），再 Shift+点第 5 项（f）→ 选中 c..f
    const s1 = applyRowClick(IDS, new Set(), null, 2, { shift: false, ctrl: false })
    const s2 = applyRowClick(IDS, s1.selected, s1.anchor, 5, { shift: true, ctrl: false })
    expect([...s2.selected]).toEqual(['c', 'd', 'e', 'f'])
    expect(s2.anchor).toBe(2)

    // 再 Shift+点第 0 项（a）→ 锚点仍在 2，区间自动变为 a..c
    const s3 = applyRowClick(IDS, s2.selected, s2.anchor, 0, { shift: true, ctrl: false })
    expect([...s3.selected]).toEqual(['a', 'b', 'c'])
    expect(s3.anchor).toBe(2)
  })

  it('Ctrl+Shift+点击保留原有选择并追加新区间', () => {
    const s1 = applyRowClick(IDS, new Set(['a']), 3, 5, { shift: true, ctrl: true })
    expect([...s1.selected].sort()).toEqual(['a', 'd', 'e', 'f'])
    expect(s1.anchor).toBe(3)
  })

  it('复选框支持 Shift 连续勾选与连续取消', () => {
    const s1 = applyCheckboxClick(IDS, new Set(), null, 1, true, false)
    expect([...s1.selected]).toEqual(['b'])
    expect(s1.anchor).toBe(1)

    const s2 = applyCheckboxClick(IDS, s1.selected, s1.anchor, 4, true, true)
    expect([...s2.selected]).toEqual(['b', 'c', 'd', 'e'])
    expect(s2.anchor).toBe(1)

    // Shift 取消其中一段
    const s3 = applyCheckboxClick(IDS, s2.selected, s2.anchor, 2, false, true)
    expect([...s3.selected]).toEqual(['d', 'e'])
  })
})
