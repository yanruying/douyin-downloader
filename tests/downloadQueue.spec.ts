import { describe, expect, it } from 'vitest'
import {
  countDownloadItems,
  filterDownloadItems,
  formatBytes,
  itemPercent,
  sortDownloadItems,
} from '@/utils/downloadQueue'
import type { DownloadItemProgress } from '@/types/models'

function item(
  id: string,
  status: DownloadItemProgress['status'],
  downloaded = 0,
  total = 0,
): DownloadItemProgress {
  return {
    id,
    desc: `作品-${id}`,
    kind: 'video',
    status,
    downloaded,
    total,
    error: status === 'failed' ? '网络断开' : '',
  }
}

describe('downloadQueue helpers', () => {
  it('按 下载中 → 失败 → 等待中 → 已停止 → 已完成/复用/跳过 稳定排序', () => {
    const raw = [
      item('1', 'done', 100, 100),
      item('2', 'pending', 0, 200),
      item('3', 'downloading', 50, 100),
      item('4', 'failed', 10, 100),
      item('5', 'reused', 100, 100),
      item('6', 'downloading', 80, 100),
      item('7', 'stopped', 20, 100),
      item('8', 'skipped', 100, 100),
    ]
    expect(sortDownloadItems(raw).map((x) => x.id)).toEqual([
      '3',
      '6',
      '4',
      '2',
      '7',
      '1',
      '5',
      '8',
    ])
  })

  it('按分组 tab 筛选并统计准确数量', () => {
    const raw = [
      item('1', 'downloading', 50, 100),
      item('2', 'pending', 0, 100),
      item('3', 'done', 100, 100),
      item('4', 'reused', 100, 100),
      item('5', 'skipped', 100, 100),
      item('6', 'failed', 10, 100),
    ]
    expect(countDownloadItems(raw)).toEqual({
      total: 6,
      downloading: 1,
      active: 2,
      done: 3,
      failed: 1,
      stopped: 0,
    })
    expect(filterDownloadItems(raw, 'active').map((x) => x.id)).toEqual(['1', '2'])
    expect(filterDownloadItems(raw, 'done').map((x) => x.id)).toEqual(['3', '4', '5'])
    expect(filterDownloadItems(raw, 'failed').map((x) => x.id)).toEqual(['6'])
  })

  it('正确计算百分比与字节格式', () => {
    expect(itemPercent(item('1', 'downloading', 50, 200))).toBe(25)
    expect(itemPercent(item('2', 'done', 0, 0))).toBe(100)
    expect(itemPercent(item('3', 'reused', 0, 0))).toBe(100)
    expect(itemPercent(item('4', 'pending', 0, 0))).toBe(0)
    expect(formatBytes(0)).toBe('0 B')
    expect(formatBytes(1536)).toBe('1.5 KB')
    expect(formatBytes(5 * 1024 * 1024)).toBe('5.0 MB')
  })
})
