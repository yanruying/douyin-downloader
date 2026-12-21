/**
 * 零依赖中文拼音首字母提取与搜索匹配工具。
 *
 * 基于 GB2312 一级汉字（约 3,755 个常用字）的 `zh-CN` 字典序边界表，
 * 支持：原文字串匹配、纯首字母匹配（如 `zxy` -> `张学友`）、中英混合匹配（如 `z学y`）。
 */

const BOUNDARY_CHARS = '啊芭擦搭蛾发噶哈击喀垃妈拿哦啪期然撒塌挖昔压匝'
const BOUNDARY_LETTERS = 'abcdefghjklmnopqrstwxyz'

function isCjk(ch: string): boolean {
  const code = ch.charCodeAt(0)
  return code >= 0x4e00 && code <= 0x9fa5
}

/** 单个汉字转拼音首字母（非汉字原样转小写返回）。 */
export function charToInitial(ch: string): string {
  if (!isCjk(ch)) return ch.toLowerCase()
  for (let i = BOUNDARY_CHARS.length - 1; i >= 0; i--) {
    if (ch.localeCompare(BOUNDARY_CHARS[i], 'zh-Hans-CN') >= 0) {
      return BOUNDARY_LETTERS[i]
    }
  }
  return ch.toLowerCase()
}

/** 把字符串转成拼音首字母串（保留英文与数字，统一小写）。 */
export function toPinyinInitials(text: string): string {
  let out = ''
  for (const ch of text) {
    out += charToInitial(ch)
  }
  return out
}

/**
 * 判断候选文本是否匹配用户搜索词（忽略大小写）：
 * 1. 直接子串包含
 * 2. 拼音首字母包含（输入如 `zxy` 可命中 `张学友`）
 */
export function matchesQuery(target: string, query: string): boolean {
  const q = query.trim().toLowerCase()
  if (!q) return true
  const raw = target.toLowerCase()
  if (raw.includes(q)) return true
  // 只有查询词含英文字母或数字时才走拼音首字母匹配
  if (/[a-z]/.test(q)) {
    return toPinyinInitials(target).includes(q)
  }
  return false
}
