import { describe, expect, it } from 'vitest'
import { matchesQuery, toPinyinInitials } from '@/utils/pinyin'

describe('pinyin initials search', () => {
  it('converts common Chinese names to initials', () => {
    expect(toPinyinInitials('张学友')).toBe('zxy')
    expect(toPinyinInitials('李四123')).toBe('ls123')
    expect(toPinyinInitials('Hello世界')).toBe('hellosj')
  })

  it('matches by original text or pinyin initials case-insensitively', () => {
    expect(matchesQuery('张学友', '张学')).toBe(true)
    expect(matchesQuery('张学友', 'zxy')).toBe(true)
    expect(matchesQuery('张学友', 'ZX')).toBe(true)
    expect(matchesQuery('佑真-dbd', 'yz')).toBe(true)
    expect(matchesQuery('张学友', 'ldh')).toBe(false)
    expect(matchesQuery('任意名字', '')).toBe(true)
  })
})
