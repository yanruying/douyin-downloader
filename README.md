# 抖音作品下载工具 v4.1.10

基于 Tauri 2 与 Rust 打造的轻量级抖音作品批量下载桌面应用。下载、断点续传、本地预览代理、网速采样与数据导出全部在 Rust 进程内完成，**不依赖 aria2、ffmpeg 等外部程序**。

作者：颜如嘤 - YanRuYing

## 核心功能

- **四种抓取模式**：单作品（视频 / 图集 / 实况）、主页作品、点赞作品、收藏作品（支持直接粘贴抖音分享文案自动提链）。
- **多账号管理**：内嵌 WebView 扫码登录自动保存 Cookie，支持多账号切换与主页/点赞多账号并行翻页加速；内置「历史记录」与「关注列表」一键批量获取。
- **稳定下载与管理**：大文件流式分片断点续传、同文案作品自动防覆盖、重复文件智能复用；点击底部进度条可展开各作品实时下载状态抽屉，支持全局网速显示与系统托盘后台下载。
- **软件内弹窗预览**：无需跳转浏览器即可直接播放视频、实况与图集；支持窗口缩放、图片缩放、`W/S` 或 `↑/↓` 切换作品、`A/D` 或 `←/→` 控制进度条，全屏切视频不退出全屏。
- **已下载作品库**：侧栏直达本地已下载目录，按作者/来源聚合筛选与排序，支持**列表 / 大图标**（Windows 原生缩略图封面）瞬时切换、右键菜单、安全清理与软件内直接播放。
- **高效选择与导出**：作品列表与已下载页均支持搜索过滤、类型筛选、Windows 风格 `Shift` / `Ctrl` 多选、`Ctrl+A` 全选及鼠标框选；支持导出视频直链 `.txt` 与作品数据 `.xlsx`。

![主界面截图](https://github.com/yanruying/douyin-downloader/blob/main/1.png)
![设置界面](https://github.com/yanruying/douyin-downloader/blob/main/2.png)
![关于页面截图](https://github.com/yanruying/douyin-downloader/blob/main/3.png)

## 快速上手

1. 点击侧栏「登录」完成扫码（Cookie 自动保存，可登录多个账号）。
2. 在侧栏选择抓取模式（主页 / 点赞 / 收藏 / 单作品）。
3. 粘贴作品或主页链接（留空则获取当前登录账号自己的数据），点击「获取作品」。
4. 勾选或框选目标作品，点击「开始下载」；双击或右键即可在软件内预览。

| 模式 | 支持的输入 |
| --- | --- |
| 单作品 | `douyin.com/video/{id}`、`/note/{id}`、`v.douyin.com` 短链或分享文案 |
| 主页 / 点赞 | `douyin.com/user/{sec_uid}`、短链或留空获取本人数据 |
| 收藏 | 仅支持当前登录账号，留空直接获取 |

## 文件保存结构

根目录默认为程序所在目录（不可写时回退至 `文档/DouyinDownloader`），可在设置中修改：

```text
<根目录>/
├─ settings.json                      配置文件
├─ 作品下载/
│  └─ <昵称>-<抖音号>[-like|-collect]/
│     ├─ 2025-03-04_作品文案.mp4       视频
│     ├─ <合集名称>/                   开启「合集分文件夹」时
│     └─ images/                      图集与实况图
├─ 作品数据Excel/<昵称>-<抖音号>.xlsx
└─ 视频直链/<昵称>-<抖音号>.txt
```

## 开发与构建

**技术栈**：Tauri 2 · Rust（tokio / reqwest / sysinfo / rust_xlsxwriter）· Vue 3 + TypeScript + Vite · Element Plus

**环境要求**：Windows 10/11、Node.js 20+、pnpm 9+、Rust 1.77+（MSVC 工具链）、WebView2 运行时

```bash
# 安装依赖并启动开发模式
pnpm install
pnpm tauri dev

# 构建发布版（输出免安装 exe 与 NSIS 安装包）
pnpm tauri build

# 运行测试
pnpm test
cd src-tauri && cargo test
```

产物位于 `src-tauri/target/release/douyin-downloader.exe` 与 `src-tauri/target/release/bundle/nsis/*_x64-setup.exe`。

## 常见问题

- **Cookie 失效怎么办？** 侧栏头像面板会提示「已过期」，重新扫码即可；多账号下单个失效不影响其余账号使用。
- **提示请求过于频繁？** 触发抖音风控限流，等待 1~2 分钟再试，并发线程数建议保持在 4~8 以内。
- **为什么下载速度与预期不同？** 底部网速显示的是系统网卡实时接收速率；修改合集分文件夹或日期前缀后重新下载会自动移动复用已有文件，不会重复下载。

## 开源协议与声明

- 本项目基于 [MIT License](LICENSE) 开源；`a_bogus` 签名算法参考 [f2](https://github.com/Johnserf-Seed/f2)（Apache-2.0）。
- 本程序完全免费，仅用于学习与技术研究，禁止用于任何商业或违法用途。
