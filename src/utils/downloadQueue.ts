import type { DownloadItemProgress, DownloadItemStatus } from '@/types/models'

export type DrawerFilter = 'all' | 'active' | 'done' | 'failed'

/** 状态排序权重：下载中置顶 → 失败紧随 → 等待中 → 已停止 → 已完成/复用/跳过置底 */
const STATUS_ORDER: Record<DownloadItemStatus, number> = {
  downloading: 0,
  failed: 1,
  pending: 2,
  stopped: 3,
  done: 4,
  reused: 4,
  skipped: 4,
}

export function isDoneStatus(status: DownloadItemStatus): boolean {
  return status === 'done' || status === 'reused' || status === 'skipped'
}

export function isActiveStatus(status: DownloadItemStatus): boolean {
  return status === 'downloading' || status === 'pending'
}

export function formatBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return '0 B'
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`
}

export function itemPercent(item: DownloadItemProgress): number {
  if (isDoneStatus(item.status)) return 100
  if (item.total > 0) {
    return Math.min(100, Math.max(0, Math.round((item.downloaded / item.total) * 100)))
  }
  return 0
}

export function sortDownloadItems(items: DownloadItemProgress[]): DownloadItemProgress[] {
  return items
    .map((item, idx) => ({ item, idx }))
    .sort((a, b) => {
      const diff = STATUS_ORDER[a.item.status] - STATUS_ORDER[b.item.status]
      return diff !== 0 ? diff : a.idx - b.idx
    })
    .map((x) => x.item)
}

export function filterDownloadItems(
  items: DownloadItemProgress[],
  tab: DrawerFilter,
): DownloadItemProgress[] {
  const filtered =
    tab === 'all'
      ? items
      : tab === 'active'
        ? items.filter((it) => isActiveStatus(it.status))
        : tab === 'done'
          ? items.filter((it) => isDoneStatus(it.status))
          : items.filter((it) => it.status === 'failed')
  return sortDownloadItems(filtered)
}

export interface DrawerCounts {
  total: number
  downloading: number
  active: number
  done: number
  failed: number
  stopped: number
}

export function countDownloadItems(items: DownloadItemProgress[]): DrawerCounts {
  let downloading = 0
  let active = 0
  let done = 0
  let failed = 0
  let stopped = 0
  for (const it of items) {
    if (it.status === 'downloading') {
      downloading++
      active++
    } else if (it.status === 'pending') {
      active++
    } else if (isDoneStatus(it.status)) {
      done++
    } else if (it.status === 'failed') {
      failed++
    } else if (it.status === 'stopped') {
      stopped++
    }
  }
  return { total: items.length, downloading, active, done, failed, stopped }
}
