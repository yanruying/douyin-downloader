//! 单文件下载：临时文件、断点续传、完整性校验与原子落盘。
//!
//! 行为逐条保留并增强：`.tmp` 临时文件、`Range` 续传、`416` 核对大小后落盘、
//! `206` 追加写 / `200` 重写、`BufWriter` 缓冲写盘、`rename` 退避原子落盘、失败保留 `.tmp`。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::Notify;

use crate::error::{AppError, AppResult};
use crate::paths::{ensure_dir, unique_path};

/// 写盘缓冲大小（256KB）：大幅减少大文件下载时 `tokio::fs::File` 跨线程池写系统调用次数。
const WRITE_BUF_SIZE: usize = 256 * 1024;
/// 建连超时：避免死节点久挂。
pub const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 单次读空闲超时：只要持续有字节到达就不会超时；真正卡死 30 秒才断开重连续传。
pub const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// 有进展断点续传的总尝试硬上限（防止异常服务端无限循环）。
const MAX_TOTAL_ATTEMPTS: u32 = 20;
/// 单文件字节进度回调最小间隔：避免每个 4KB TCP 分片都触发锁竞争。
const PROGRESS_CB_INTERVAL: Duration = Duration::from_millis(120);
const PROGRESS_CB_MIN_BYTES: u64 = 128 * 1024;

/// 广播式取消令牌：点击「停止下载」后立刻唤醒所有正在等信号量、等建连、等响应流或等退避的任务。
#[derive(Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        if !self.flag.swap(true, Ordering::SeqCst) {
            self.notify.notify_waiters();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    /// 无竞态等待取消：先注册 waiter 再检查标志，保证绝不漏唤醒。
    pub async fn cancelled(&self) {
        let notified = self.notify.notified();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

fn is_stopped(cancel: Option<&CancelToken>, should_stop: &(dyn Fn() -> bool + Send + Sync)) -> bool {
    cancel.is_some_and(|c| c.is_cancelled()) || should_stop()
}

/// 等待取消信号：优先走 `CancelToken` 即时唤醒，未传 token 时退化为短周期轮询。
async fn wait_cancelled(
    cancel: Option<&CancelToken>,
    should_stop: &(dyn Fn() -> bool + Send + Sync),
) {
    if is_stopped(cancel, should_stop) {
        return;
    }
    if let Some(c) = cancel {
        c.cancelled().await;
    } else {
        while !should_stop() {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }
}

/// 构建下载专用 HTTP Client。
///
/// **刻意不设全局 `.timeout()`**：`reqwest::ClientBuilder::timeout` 是整条请求
/// 从建连到读完最后一个字节的总耗时上限，复用了 12 秒 API Client 会导致所有耗时
/// 超过 12 秒的大视频被强行掐断。下载改用 `connect_timeout` + `read_timeout`
/// + `tcp_keepalive`，大文件只要持续在传就永不超时。
pub fn download_client() -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .read_timeout(DOWNLOAD_READ_TIMEOUT)
        .tcp_keepalive(Duration::from_secs(30))
        .user_agent(crate::douyin::api::UA)
        .pool_max_idle_per_host(16)
        .build()
        .map_err(AppError::from)
}

pub struct DownloadOpts<'a> {
    pub url: &'a str,
    pub folder: &'a Path,
    pub base_name: &'a str,
    pub ext: &'a str,
    pub url_hash: &'a str,
    pub referer: &'a str,
    pub cookie: &'a str,
    /// 指定落盘绝对路径。
    ///
    /// 去重与防覆盖逻辑需要在下载**前**就知道最终路径，否则 `unique_path` 会因
    /// 目录里已有同名文件而生成 `_1` 后缀，导致「移到期望位置」永远匹配不上。
    pub exact_path: Option<&'a Path>,
    /// 服务端已知的文件总字节数（来自 `play_addr.data_size`），用于完整性校验。
    pub expected_size: Option<u64>,
    /// 广播式取消令牌：用于在建连、等响应头与卡顿流上即时中断。
    pub cancel: Option<&'a CancelToken>,
    /// 单文件字节进度回调：`(已写入字节, 预期总字节或 0)`。
    pub on_progress: Option<&'a (dyn Fn(u64, u64) + Send + Sync)>,
}

pub enum Outcome {
    Saved(PathBuf),
    /// 用户中止——`.tmp` 保留，下次可续传
    Stopped,
}

fn tmp_path_for(path: &Path) -> PathBuf {
    path.with_extension(format!(
        "{}.tmp",
        path.extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_default()
    ))
}

/// 解析 HTTP `Content-Range` 头，返回 `(起始字节, 总字节数)`。
///
/// 支持 `bytes 20-61/62`、`bytes */62`、`bytes 20-61/*`。
fn parse_content_range(raw: &str) -> Option<(Option<u64>, Option<u64>)> {
    let rest = raw.trim().strip_prefix("bytes")?.trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let start = if range_part.trim() == "*" {
        None
    } else {
        range_part.split_once('-')?.0.trim().parse::<u64>().ok()
    };
    let total = if total_part.trim() == "*" {
        None
    } else {
        total_part.trim().parse::<u64>().ok()
    };
    Some((start, total))
}

/// Windows 上大文件刚关闭时偶发被安全软件短时锁定，导致 `rename` 报拒绝访问；
/// 做极短退避重试即可稳定落盘。
async fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let delays_ms = [50u64, 100, 200, 400, 800];
    let mut last_err = None;
    for attempt in 0..=delays_ms.len() {
        match tokio::fs::rename(from, to).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < delays_ms.len() {
                    tokio::time::sleep(Duration::from_millis(delays_ms[attempt])).await;
                }
            }
        }
    }
    Err(last_err.unwrap())
}

/// 单次下载尝试。
pub async fn download_one(
    client: &reqwest::Client,
    opts: &DownloadOpts<'_>,
    should_stop: &(dyn Fn() -> bool + Send + Sync),
) -> AppResult<Outcome> {
    download_one_tracked(client, opts, should_stop).await.0
}

/// 单次下载尝试，额外返回 `made_progress`（本次是否写入了新字节）。
async fn download_one_tracked(
    client: &reqwest::Client,
    opts: &DownloadOpts<'_>,
    should_stop: &(dyn Fn() -> bool + Send + Sync),
) -> (AppResult<Outcome>, bool) {
    if let Err(e) = ensure_dir(opts.folder).await {
        return (Err(AppError::from(e)), false);
    }
    let path = match opts.exact_path {
        Some(p) => p.to_path_buf(),
        None => unique_path(opts.folder, opts.base_name, opts.ext, opts.url_hash),
    };
    let tmp = tmp_path_for(&path);

    // 断点续传：已有 .tmp 就发 Range
    let mut existing: u64 = 0;
    if let Ok(meta) = tokio::fs::metadata(&tmp).await {
        existing = meta.len();
    }

    if is_stopped(opts.cancel, should_stop) {
        return (Ok(Outcome::Stopped), false);
    }

    let mut req = client
        .get(opts.url)
        .header("Referer", opts.referer)
        .header("User-Agent", crate::douyin::api::UA);
    if !opts.cookie.is_empty() {
        req = req.header("Cookie", opts.cookie);
    }
    if existing > 0 {
        req = req.header("Range", format!("bytes={existing}-"));
    }

    let resp = tokio::select! {
        biased;
        _ = wait_cancelled(opts.cancel, should_stop) => {
            return (Ok(Outcome::Stopped), false);
        }
        res = req.send() => match res {
            Ok(r) => r,
            Err(e) => return (Err(AppError::from(e)), false),
        }
    };
    let status = resp.status();
    let content_range = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range);

    // 416：核对总长度；大小一致视为已完整，若 .tmp 超长则清理后重下
    if status.as_u16() == 416 {
        let remote_total = content_range
            .and_then(|(_, total)| total)
            .or(opts.expected_size);
        if let Some(total) = remote_total {
            if existing != total {
                let _ = tokio::fs::remove_file(&tmp).await;
                return (
                    Err(AppError::msg(format!(
                        "临时文件大小异常（{existing} != {total} 字节），已清理准备重下"
                    ))),
                    false,
                );
            }
        }
        if existing == 0 {
            let _ = tokio::fs::remove_file(&tmp).await;
            return (Err(AppError::msg("下载失败 HTTP 416（空临时文件）")), false);
        }
        return match rename_with_retry(&tmp, &path).await {
            Ok(()) => {
                if let Some(cb) = opts.on_progress {
                    cb(existing, existing);
                }
                (Ok(Outcome::Saved(path)), false)
            }
            Err(e) => (Err(AppError::msg(format!("416 临时文件改名失败: {e}"))), false),
        };
    }
    if status.as_u16() != 200 && status.as_u16() != 206 {
        return (Err(AppError::msg(format!("下载失败 HTTP {status}"))), false);
    }

    // 206 续写，200 重写（服务器不支持 Range 时丢弃旧 .tmp）
    let append = status.as_u16() == 206 && existing > 0;
    let expected_total: Option<u64> = if append {
        // 防御性核对：若服务端返回了 Content-Range 起始偏移且与本地 .tmp 长度不一致，不能盲目拼接
        if let Some((Some(start), _)) = content_range {
            if start != existing {
                let _ = tokio::fs::remove_file(&tmp).await;
                return (
                    Err(AppError::msg(format!(
                        "断点偏移不匹配（期望 {existing}，服务端返回 {start}），已清理重试"
                    ))),
                    false,
                );
            }
        }
        content_range
            .and_then(|(_, total)| total)
            .or_else(|| resp.content_length().map(|n| existing.saturating_add(n)))
            .or(opts.expected_size)
    } else {
        if existing > 0 {
            let _ = tokio::fs::remove_file(&tmp).await;
            existing = 0;
        }
        resp.content_length().or(opts.expected_size)
    };

    if let Some(cb) = opts.on_progress {
        cb(existing, expected_total.unwrap_or(0));
    }

    let file = if append {
        tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&tmp)
            .await
    } else {
        tokio::fs::File::create(&tmp).await
    };
    let file = match file {
        Ok(f) => f,
        Err(e) => return (Err(AppError::from(e)), false),
    };

    let initial = existing;
    let mut writer = BufWriter::with_capacity(WRITE_BUF_SIZE, file);
    let mut stream = resp.bytes_stream();
    let mut written = existing;
    let mut last_cb_at = Instant::now();
    let mut last_cb_bytes = existing;
    let report_total = expected_total.unwrap_or(0);

    loop {
        let next_chunk = tokio::select! {
            biased;
            _ = wait_cancelled(opts.cancel, should_stop) => {
                let _ = writer.flush().await;
                if let Some(cb) = opts.on_progress {
                    cb(written, report_total);
                }
                return (Ok(Outcome::Stopped), written > initial);
            }
            item = stream.next() => item,
        };
        let Some(chunk) = next_chunk else {
            break;
        };
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => {
                // 断流前务必把缓冲区刷到 .tmp，避免下次 Range 续传丢失已收到的字节
                let _ = writer.flush().await;
                if let Some(cb) = opts.on_progress {
                    cb(written, report_total);
                }
                return (Err(AppError::from(e)), written > initial);
            }
        };
        if !bytes.is_empty() {
            if let Err(e) = writer.write_all(&bytes).await {
                let _ = writer.flush().await;
                return (Err(AppError::from(e)), written > initial);
            }
            written += bytes.len() as u64;
            if let Some(cb) = opts.on_progress {
                if written.saturating_sub(last_cb_bytes) >= PROGRESS_CB_MIN_BYTES
                    || last_cb_at.elapsed() >= PROGRESS_CB_INTERVAL
                {
                    cb(written, report_total);
                    last_cb_bytes = written;
                    last_cb_at = Instant::now();
                }
            }
        }
        // 每块之后检查停止信号，让「停止下载」能及时生效
        if is_stopped(opts.cancel, should_stop) {
            let _ = writer.flush().await;
            if let Some(cb) = opts.on_progress {
                cb(written, report_total);
            }
            return (Ok(Outcome::Stopped), written > initial);
        }
    }

    if let Err(e) = writer.flush().await {
        return (Err(AppError::from(e)), written > initial);
    }
    drop(writer);

    let made_progress = written > initial;

    if written == 0 {
        let _ = tokio::fs::remove_file(&tmp).await;
        return (Err(AppError::msg("响应为空")), false);
    }

    // 完整性校验：若已知总字节数，截断文件绝不能改名落盘
    if let Some(total) = expected_total {
        if written < total {
            return (
                Err(AppError::msg(format!("下载不完整（{written}/{total} 字节）"))),
                made_progress,
            );
        }
        if written > total {
            let _ = tokio::fs::remove_file(&tmp).await;
            return (
                Err(AppError::msg(format!(
                    "文件大小超出预期（{written} > {total} 字节），已清理重下"
                ))),
                false,
            );
        }
    }

    match rename_with_retry(&tmp, &path).await {
        Ok(()) => {
            if let Some(cb) = opts.on_progress {
                cb(written, expected_total.unwrap_or(written));
            }
            (Ok(Outcome::Saved(path)), made_progress)
        }
        Err(e) => (Err(AppError::from(e)), made_progress),
    }
}

/// 可中断睡眠：点击「停止下载」后立刻返回，不必等退避结束。
async fn sleep_interruptible(
    dur: Duration,
    cancel: Option<&CancelToken>,
    should_stop: &(dyn Fn() -> bool + Send + Sync),
) -> bool {
    tokio::select! {
        biased;
        _ = wait_cancelled(cancel, should_stop) => false,
        _ = tokio::time::sleep(dur) => !is_stopped(cancel, should_stop),
    }
}

/// 带重试的单文件下载（对应 `_download_with_retry`）。
///
/// 针对大文件优化：
/// - 只要本次尝试写入了新字节（有正向进展），不计入连续无进展失败次数，
///   可沿着 `.tmp` 持续 `Range` 续传直至完整落盘（受 `MAX_TOTAL_ATTEMPTS` 上限保护）。
/// - 连续无进展失败达到 `max_retries` 次时终止。
pub async fn download_with_retry(
    client: &reqwest::Client,
    opts: &DownloadOpts<'_>,
    alt_urls: &[String],
    max_retries: u32,
    should_stop: &(dyn Fn() -> bool + Send + Sync),
) -> AppResult<Option<PathBuf>> {
    let mut stalled_failures: u32 = 0;
    let mut total_attempts: u32 = 0;
    let max_total = MAX_TOTAL_ATTEMPTS.max(max_retries + 1);

    loop {
        if is_stopped(opts.cancel, should_stop) {
            return Ok(None);
        }
        let mut o = DownloadOpts {
            url: opts.url,
            folder: opts.folder,
            base_name: opts.base_name,
            ext: opts.ext,
            url_hash: opts.url_hash,
            referer: opts.referer,
            cookie: opts.cookie,
            exact_path: opts.exact_path,
            expected_size: opts.expected_size,
            cancel: opts.cancel,
            on_progress: opts.on_progress,
        };
        if stalled_failures > 0 && (stalled_failures as usize) <= alt_urls.len() {
            o.url = &alt_urls[stalled_failures as usize - 1];
        }

        total_attempts += 1;
        let (res, made_progress) = download_one_tracked(client, &o, should_stop).await;
        match res {
            Ok(Outcome::Saved(p)) => return Ok(Some(p)),
            Ok(Outcome::Stopped) => return Ok(None),
            Err(e) => {
                if made_progress {
                    stalled_failures = 0;
                } else {
                    stalled_failures += 1;
                }

                if stalled_failures > max_retries || total_attempts >= max_total {
                    return Err(e);
                }

                let delay_secs = if made_progress {
                    1
                } else {
                    (1u64 << (stalled_failures - 1)).min(10)
                };
                if !sleep_interruptible(Duration::from_secs(delay_secs), opts.cancel, should_stop)
                    .await
                {
                    return Ok(None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmp_name_appends_suffix() {
        let p = Path::new("C:/x/a.mp4");
        let tmp = tmp_path_for(p);
        assert_eq!(tmp.to_string_lossy().replace('\\', "/"), "C:/x/a.mp4.tmp");
    }

    #[test]
    fn parses_content_range_variants() {
        assert_eq!(parse_content_range("bytes 20-61/62"), Some((Some(20), Some(62))));
        assert_eq!(parse_content_range("bytes */62"), Some((None, Some(62))));
        assert_eq!(parse_content_range("bytes 0-99/*"), Some((Some(0), None)));
        assert_eq!(parse_content_range("invalid"), None);
    }

    #[test]
    fn download_client_builds_successfully() {
        assert!(download_client().is_ok());
    }
}
