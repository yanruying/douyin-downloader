import { describe, expect, it } from 'vitest'
import {
  clampImageZoom,
  computeSeekTime,
  formatMediaTime,
  resolvePreviewKeyAction,
} from '@/utils/previewControls'

describe('previewControls', () => {
  it('maps WS and vertical arrows to prev/next, AD and horizontal arrows to seek', () => {
    expect(resolvePreviewKeyAction({ key: 'w' })).toBe('prev')
    expect(resolvePreviewKeyAction({ key: 'W' })).toBe('prev')
    expect(resolvePreviewKeyAction({ key: 'ArrowUp' })).toBe('prev')

    expect(resolvePreviewKeyAction({ key: 's' })).toBe('next')
    expect(resolvePreviewKeyAction({ key: 'S' })).toBe('next')
    expect(resolvePreviewKeyAction({ key: 'ArrowDown' })).toBe('next')

    expect(resolvePreviewKeyAction({ key: 'a' })).toBe('seek-back')
    expect(resolvePreviewKeyAction({ key: 'A' })).toBe('seek-back')
    expect(resolvePreviewKeyAction({ key: 'ArrowLeft' })).toBe('seek-back')

    expect(resolvePreviewKeyAction({ key: 'd' })).toBe('seek-forward')
    expect(resolvePreviewKeyAction({ key: 'D' })).toBe('seek-forward')
    expect(resolvePreviewKeyAction({ key: 'ArrowRight' })).toBe('seek-forward')
  })

  it('ignores modified shortcuts and editable targets', () => {
    expect(resolvePreviewKeyAction({ key: 'a', ctrlKey: true })).toBeNull()
    expect(resolvePreviewKeyAction({ key: 'w', altKey: true })).toBeNull()
    expect(resolvePreviewKeyAction({ key: 's', target: { tagName: 'INPUT' } })).toBeNull()
    expect(resolvePreviewKeyAction({ key: 'd', target: { isContentEditable: true } })).toBeNull()
  })

  it('clamps seek times cleanly within [0, duration]', () => {
    expect(computeSeekTime(3, 60, -5)).toBe(0)
    expect(computeSeekTime(10, 60, -5)).toBe(5)
    expect(computeSeekTime(58, 60, 5)).toBe(60)
    expect(computeSeekTime(12, NaN, 5)).toBe(17)
    expect(computeSeekTime(NaN, 30, -5)).toBe(0)
  })

  it('formats media time and clamps image zoom', () => {
    expect(formatMediaTime(0)).toBe('00:00')
    expect(formatMediaTime(75)).toBe('01:15')
    expect(formatMediaTime(3661)).toBe('1:01:01')
    expect(clampImageZoom(0.1)).toBe(0.5)
    expect(clampImageZoom(1.25)).toBe(1.25)
    expect(clampImageZoom(8)).toBe(4)
  })
})
