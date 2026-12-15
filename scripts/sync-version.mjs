#!/usr/bin/env node
// 版本号只在 src-tauri/Cargo.toml 里维护，其余位置由本脚本同步。
// 后端 app_version 命令读的就是 CARGO_PKG_VERSION，所以那里是唯一权威来源。
//
// 用法：
//   node scripts/sync-version.mjs            # 同步到其它文件
//   node scripts/sync-version.mjs 4.2.0      # 先改 Cargo.toml 再同步
//
// 同步目标：
//   package.json                  version
//   src-tauri/tauri.conf.json     version / productName / 窗口 title
//   index.html                    <title>
//   src/views/AboutView.vue       appVersion 兜底值 + shields 徽章
//
// 打包前的脚本会在 `npx tauri build` 之前自动跑一次（见 package.json 的
// prebuild 钩子），所以忘记手动同步也不会打出版本不一致的包。

import { readFileSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const p = (...parts) => join(root, ...parts)

const read = (rel) => readFileSync(p(rel), 'utf8')
const write = (rel, text) => writeFileSync(p(rel), text, 'utf8')

/** 从 Cargo.toml 的 [package] 段读 version */
function readCargoVersion() {
  const text = read('src-tauri/Cargo.toml')
  const pkgStart = text.indexOf('[package]')
  if (pkgStart < 0) throw new Error('Cargo.toml 里找不到 [package] 段')
  const nextSection = text.indexOf('\n[', pkgStart + 1)
  const pkg = text.slice(pkgStart, nextSection < 0 ? undefined : nextSection)
  const m = pkg.match(/^version\s*=\s*"([^"]+)"/m)
  if (!m) throw new Error('Cargo.toml 的 [package] 段里找不到 version')
  return m[1]
}

function writeCargoVersion(version) {
  const text = read('src-tauri/Cargo.toml')
  const pkgStart = text.indexOf('[package]')
  const nextSection = text.indexOf('\n[', pkgStart + 1)
  const pkg = text.slice(pkgStart, nextSection < 0 ? undefined : nextSection)
  const current = pkg.match(/^version\s*=\s*"([^"]+)"/m)?.[1]
  // 版本没变就什么都不写：重复执行必须是无副作用的
  if (current === version) return
  const updated = pkg.replace(/^version\s*=\s*"[^"]+"/m, `version = "${version}"`)
  if (updated === pkg) throw new Error('Cargo.toml 的 version 行没被替换')
  write(
    'src-tauri/Cargo.toml',
    text.slice(0, pkgStart) + updated + (nextSection < 0 ? '' : text.slice(nextSection)),
  )
}

/** 产品名固定，不带版本号：Tauri 用它决定安装目录与 exe 文件名，
 *  带版本号会让每次升级都装到新目录、留下旧版本。 */
const PRODUCT_NAME = '抖音作品下载工具-YanRuYing'

const changes = []

function replaceIn(rel, from, to, label) {
  const text = read(rel)
  if (!text.includes(from)) {
    if (text.includes(to)) return
    throw new Error(`${rel} 里既找不到旧值也找不到新值：${label}`)
  }
  write(rel, text.split(from).join(to))
  changes.push(`${rel}  ${label}`)
}

const argVersion = process.argv[2]
if (argVersion) {
  if (!/^\d+\.\d+\.\d+$/.test(argVersion)) {
    throw new Error(`版本号格式应为 x.y.z，收到：${argVersion}`)
  }
  writeCargoVersion(argVersion)
}

const version = readCargoVersion()
const productName = PRODUCT_NAME
const majorMinor = version.split('.').slice(0, 2).join('.')

// package.json：只替换顶层的 version 字段
{
  const text = read('package.json')
  const next = text.replace(/("version"\s*:\s*")[^"]+(")/, `$1${version}$2`)
  if (next !== text) {
    write('package.json', next)
    changes.push('package.json  version')
  }
}

// tauri.conf.json：version / productName / 窗口 title
//
// productName 固定不带版本号：Tauri 用它决定安装目录与安装包文件名，
// 带版本号会让每次升级都装进新目录、旧版本留在系统里。
// 窗口标题保留版本号——用户报问题时能直接看出用的是哪一版。
{
  const text = read('src-tauri/tauri.conf.json')
  let next = text.replace(/("version"\s*:\s*")[^"]+(")/, `$1${version}$2`)
  next = next.replace(/("productName"\s*:\s*")[^"]+(")/, `$1${productName}$2`)
  next = next.replace(/("title"\s*:\s*")[^"]+(")/, `$1${productName} v${version}$2`)
  if (next !== text) {
    write('src-tauri/tauri.conf.json', next)
    changes.push('src-tauri/tauri.conf.json  version / productName / title')
  }
}

// index.html：<title>（带版本号，与窗口标题一致）
{
  const text = read('index.html')
  const next = text.replace(
    /<title>[^<]*<\/title>/,
    `<title>${productName} v${version}</title>`,
  )
  if (next !== text) {
    write('index.html', next)
    changes.push('index.html  <title>')
  }
}

// AboutView.vue：兜底值与 shields 徽章
{
  const text = read('src/views/AboutView.vue')
  let next = text.replace(/\.catch\(\(\) => '[^']*'\)/, `.catch(() => '${version}')`)
  next = next.replace(
    /(shields\.io\/badge\/version-)[0-9.]+(-)/,
    `$1${majorMinor}$2`,
  )
  if (next !== text) {
    write('src/views/AboutView.vue', next)
    changes.push('src/views/AboutView.vue  兜底版本 / 徽章')
  }
}

// README.md：一级标题里的版本号
{
  const text = read('README.md')
  const next = text.replace(/^(# .*?)\s+v?\d+\.\d+(?:\.\d+)?\s*$/m, `$1 v${majorMinor}`)
  if (next !== text) {
    write('README.md', next)
    changes.push('README.md  标题版本')
  }
}

if (changes.length === 0) {
  console.log(`版本已是 ${version}，所有文件一致`)
} else {
  console.log(`版本 ${version}（产品名 ${productName}）已同步：`)
  for (const c of changes) console.log(`  ${c}`)
}
