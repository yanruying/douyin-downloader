// 预览弹窗快捷键与进度控制纯函数，便于单测验证。

export type PreviewKeyAction = 'prev' | 'next' | 'seek-back' | 'seek-forward' | null

export interface KeyLike {
  key: string
  ctrlKey?: boolean
  metaKey?: boolean
  altKey?: boolean
  target?: EventTarget | { tagName?: string; isContentEditable?: boolean } | null
}

/**
 * 解析预览播放器快捷键：
 * - W / ↑：上一条
 * - S / ↓：下一条
 * - A / ←：进度条后退
 * - D / →：进度条前进
 */
export function resolvePreviewKeyAction(e: KeyLike): PreviewKeyAction {
  if (e.ctrlKey || e.metaKey || e.altKey) return null
  const t = e.target as { tagName?: string; isContentEditable?: boolean } | null | undefined
  const tag = t?.tagName?.toLowerCase()
  if (tag === 'input' || tag === 'textarea' || tag === 'select' || t?.isContentEditable) {
    return null
  }
  const k = e.key
  if (k === 'ArrowUp' || k === 'w' || k === 'W') return 'prev'
  if (k === 'ArrowDown' || k === 's' || k === 'S') return 'next'
  if (k === 'ArrowLeft' || k === 'a' || k === 'A') return 'seek-back'
  if (k === 'ArrowRight' || k === 'd' || k === 'D') return 'seek-forward'
  return null
}

/** 计算快进/快退后的目标播放时间，严格夹紧到 [0, duration]。 */
export function computeSeekTime(currentTime: number, duration: number, deltaSec: number): number {
  const cur = Number.isFinite(currentTime) && currentTime >= 0 ? currentTime : 0
  const raw = cur + deltaSec
  if (raw <= 0) return 0
  if (Number.isFinite(duration) && duration > 0) {
    return Math.min(duration, raw)
  }
  return raw
}

/** 将秒数格式化为 MM:SS 或 HH:MM:SS，用于进度 OSD 提示。 */
export function formatMediaTime(sec: number): string {
  if (!Number.isFinite(sec) || sec < 0) return '00:00'
  const total = Math.floor(sec)
  const h = Math.floor(total / 3600)
  const m = Math.floor((total % 3600) / 60)
  const s = total % 60
  const mm = String(m).padStart(2, '0')
  const ss = String(s).padStart(2, '0')
  return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`
}

/** 限制图片预览缩放比例到 [0.5, 4]。 */
export function clampImageZoom(scale: number): number {
  if (!Number.isFinite(scale)) return 1
  return Math.min(4, Math.max(0.5, Math.round(scale * 100) / 100))
}
