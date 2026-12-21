import { describe, expect, it } from 'vitest'
import { computeMarqueeBox, FILTER_NONE, filterTasks } from '@/utils/filter'
import type { TaskRow } from '@/types/models'

function makeRow(overrides: Partial<TaskRow>): TaskRow {
  return {
    id: '1-1',
    awemeId: '7712823165698056442',
    ownerNickname: '张三',
    ownerUniqueId: 'u1',
    ownerSecUid: 'sec1',
    date: '2025-05-06',
    desc: '夏日海边旅行 vlog',
    mix: '旅行合集',
    kind: 'video',
    url: 'https://cdn.example/v.mp4',
    playUrl: '',
    ext: '.mp4',
    isImage: false,
    urlHash: 'abcd1234',
    ...overrides,
  }
}

describe('filterTasks', () => {
  const rows: TaskRow[] = [
    makeRow({ id: '1', desc: '夏日海边旅行 Vlog', mix: '旅行合集', date: '2025-05-06', kind: 'video' }),
    makeRow({ id: '2', desc: '家里做红烧肉', mix: '美食日记', date: '2025-04-01', kind: 'image', ownerNickname: '李四' }),
    makeRow({ id: '3', desc: '雨天实况记录', mix: '', date: '2025-05-10', kind: 'live', awemeId: '7799887766554433221' }),
  ]

  it('空关键词时仅按类型筛选', () => {
    expect(filterTasks(rows, ['video', 'live'], '   ').map((r) => r.id)).toEqual(['1', '3'])
  })

  it('忽略大小写匹配文案、合集、日期、作者与作品 ID', () => {
    expect(filterTasks(rows, ['video', 'image', 'live'], 'vlog').map((r) => r.id)).toEqual(['1'])
    expect(filterTasks(rows, ['video', 'image', 'live'], '美食').map((r) => r.id)).toEqual(['2'])
    expect(filterTasks(rows, ['video', 'image', 'live'], '李四').map((r) => r.id)).toEqual(['2'])
    expect(filterTasks(rows, ['video', 'image', 'live'], '77998877').map((r) => r.id)).toEqual(['3'])
  })

  it('支持空格分隔的多关键词 AND 匹配', () => {
    expect(filterTasks(rows, ['video', 'image', 'live'], '2025-05 旅行').map((r) => r.id)).toEqual(['1'])
    expect(filterTasks(rows, ['video', 'image', 'live'], '2025-05 美食')).toEqual([])
  })

  it('关键词与类型筛选同时生效', () => {
    expect(filterTasks(rows, ['image'], '2025-05')).toEqual([])
    expect(filterTasks(rows, ['video', 'live'], '2025-05').map((r) => r.id)).toEqual(['1', '3'])
  })

  it('按合集筛选（含未加入合集）', () => {
    expect(
      filterTasks(rows, ['video', 'image', 'live'], '', { mixes: ['旅行合集'] }).map((r) => r.id),
    ).toEqual(['1'])
    expect(
      filterTasks(rows, ['video', 'image', 'live'], '', { mixes: [FILTER_NONE] }).map((r) => r.id),
    ).toEqual(['3'])
    expect(
      filterTasks(rows, ['video', 'image', 'live'], '', { mixes: ['美食日记', FILTER_NONE] }).map((r) => r.id),
    ).toEqual(['2', '3'])
  })

  it('按收藏夹筛选（支持多收藏夹标签与未分类）', () => {
    const fRows: TaskRow[] = [
      makeRow({ id: 'a', folders: ['111', '222'] }),
      makeRow({ id: 'b', folders: ['222'] }),
      makeRow({ id: 'c', folders: [] }),
    ]
    expect(
      filterTasks(fRows, ['video', 'image', 'live'], '', { folders: ['111'] }).map((r) => r.id),
    ).toEqual(['a'])
    expect(
      filterTasks(fRows, ['video', 'image', 'live'], '', { folders: ['222'] }).map((r) => r.id),
    ).toEqual(['a', 'b'])
    expect(
      filterTasks(fRows, ['video', 'image', 'live'], '', { folders: [FILTER_NONE] }).map((r) => r.id),
    ).toEqual(['c'])
  })
})

describe('computeMarqueeBox', () => {
  const wrap = { left: 100, top: 200, right: 900, bottom: 600 }
  const body = { left: 100, top: 236, right: 888, bottom: 600 }

  it('正向拖拽返回正确相对坐标与宽高', () => {
    expect(computeMarqueeBox(150, 260, 450, 380, wrap, body)).toEqual({
      left: 50,
      top: 60,
      width: 300,
      height: 120,
    })
  })

  it('反向拖拽（从右下往左上）也能得到正宽高', () => {
    expect(computeMarqueeBox(450, 380, 150, 260, wrap, body)).toEqual({
      left: 50,
      top: 60,
      width: 300,
      height: 120,
    })
  })

  it('拖出表头或容器边界时自动裁切在表格主体内', () => {
    expect(computeMarqueeBox(150, 300, 999, 100, wrap, body)).toEqual({
      left: 50,
      top: 36,
      width: 738,
      height: 64,
    })
  })

  it('纯垂直拖拽时保留最小可见宽度', () => {
    const box = computeMarqueeBox(200, 260, 200, 360, wrap, body)
    expect(box).toEqual({
      left: 100,
      top: 60,
      width: 2,
      height: 100,
    })
  })
})
