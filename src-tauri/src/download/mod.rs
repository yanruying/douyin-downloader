//! 下载队列编排：Semaphore 限并发 + JoinSet + 进度节流 + 取消。
//!
//! 关键设计：
//! - **按作品归属分目录**：`TaskRow` 自带 owner 信息，批量获取多个用户时
//!   各进各的文件夹，互不混放。
//! - **重复检测用大小预检**：不发 GET，只发 HEAD 比对 Content-Length，
//!   命中即复用已有文件并按当前设置移动/改名。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub mod library;
pub mod live_photo;
pub mod marker;
pub mod reuse;
pub mod single;
pub mod thumb;

pub use single::{download_client, CancelToken};

use crate::download::single::{download_with_retry, DownloadOpts};
use crate::error::AppResult;
use crate::models::{DownloadItemProgress, DownloadSummary, ProgressEvent, TaskRow};
use crate::paths::{build_expected_filename_with_tag, ensure_dir, sanitize_filename};

pub const PROGRESS_THROTTLE: Duration = Duration::from_millis(300);
pub const ITEM_PROGRESS_THROTTLE: Duration = Duration::from_millis(200);

pub struct DownloadCtx {
    pub client: reqwest::Client,
    pub cookie: String,
    pub referer: String,
    pub concurrency: usize,
    pub include_date: bool,
    pub use_mix_folder: bool,
    /// 下载根目录（`<设置路径>/作品下载`）
    pub root: PathBuf,
    /// 点赞/收藏后缀，用于目录名
    pub folder_suffix: String,
    /// 实况图保存方式："mp4" | "motion_photo"（纯 Rust 合成通用动态照片 JPG）
    pub live_photo_mode: String,
}

impl DownloadCtx {
    /// 该任务所属的用户目录：`<root>/<昵称>-<抖音号><后缀>`。
    ///
    /// 昵称为空时退回 `Douyin_User`，保证永远有可写目录。
    /// 若按新昵称拼出的目录尚不存在，但同级目录下已有同一 `sec_user_id`（且后缀一致）的旧目录，
    /// 直接复用旧目录，避免作者改名后重新下载。
    pub fn user_dir(&self, row: &TaskRow) -> PathBuf {
        let nick = if row.owner_nickname.is_empty() {
            "Douyin_User"
        } else {
            &row.owner_nickname
        };
        let mut name = if row.owner_unique_id.is_empty() {
            nick.to_string()
        } else {
            format!("{nick}-{}", row.owner_unique_id)
        };
        name.push_str(&self.folder_suffix);
        let expected = self.root.join(sanitize_filename(&name, 150));
        if !expected.exists() && !row.owner_sec_uid.is_empty() {
            if let Some(old) = marker::find_user_dir_with_suffix(
                &self.root,
                &row.owner_sec_uid,
                &self.folder_suffix,
            ) {
                return old;
            }
        }
        expected
    }

    /// 任务在用户目录内的相对路径。
    pub fn rel_path(&self, row: &TaskRow) -> PathBuf {
        self.rel_path_with_tag(row, None)
    }

    /// 带可选确定性消歧后缀的相对路径。
    pub fn rel_path_with_tag(&self, row: &TaskRow, tag: Option<&str>) -> PathBuf {
        let mix = if self.use_mix_folder && !row.mix.is_empty() {
            Some(row.mix.as_str())
        } else {
            None
        };
        let eff_ext = if row.kind == "live"
            && self.live_photo_mode == "motion_photo"
            && !row.live_photo_url.is_empty()
        {
            ".jpg"
        } else {
            row.ext.as_str()
        };
        build_expected_filename_with_tag(
            &row.desc,
            eff_ext,
            row.is_image,
            mix,
            &row.date,
            self.include_date,
            tag,
        )
    }

    /// 完整目标路径（未做同批碰撞消歧时的默认路径）。
    pub fn target_path(&self, row: &TaskRow) -> PathBuf {
        self.user_dir(row).join(self.rel_path(row))
    }
}

/// 规划后的下载项：携带已消歧、批次内全局唯一的落盘路径。
#[derive(Debug, Clone)]
pub struct PlannedTask {
    pub row: TaskRow,
    pub user_dir: PathBuf,
    pub target: PathBuf,
}

/// 路径比较键：Windows NTFS 不区分大小写，统一按小写判重，防止仅大小写不同的文案互相覆盖。
fn norm_path_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

/// 为碰撞作品生成按优先级排列的确定性消歧后缀候选：
/// 1) `aweme_id` 末 8 位（抖音雪花 ID 低位熵最高、可读且短）
/// 2) 完整 `aweme_id`
/// 3) `url_hash`
/// 4) 兜底 `id`
fn disambig_tags(row: &TaskRow) -> Vec<String> {
    let mut tags = Vec::new();
    let aweme = row.aweme_id.trim();
    if !aweme.is_empty() {
        let chars: Vec<char> = aweme.chars().collect();
        if chars.len() > 8 {
            let tail: String = chars[chars.len() - 8..].iter().collect();
            tags.push(tail);
        }
        tags.push(aweme.to_string());
    }
    if !row.url_hash.trim().is_empty() {
        let h = row.url_hash.trim().to_string();
        if !tags.contains(&h) {
            tags.push(h);
        }
    }
    if !row.id.trim().is_empty() {
        let id = row.id.trim().to_string();
        if !tags.contains(&id) {
            tags.push(id);
        }
    }
    if tags.is_empty() {
        tags.push("dup".to_string());
    }
    tags
}

/// 判断磁盘已有文件是否就是当前作品（文件存在，且当 `data_size > 0` 时字节数吻合）。
fn matches_existing_file(path: &Path, data_size: u64) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if data_size == 0 {
        return true;
    }
    meta.len() == data_size
}

/// 为发生碰撞的作品挑选一个确定性、且不与本批次或磁盘不同作品冲突的落盘路径。
fn pick_disambiguated_path(
    ctx: &DownloadCtx,
    user_dir: &Path,
    row: &TaskRow,
    used_keys: &mut HashSet<String>,
) -> PathBuf {
    let tags = disambig_tags(row);
    for tag in &tags {
        let cand = user_dir.join(ctx.rel_path_with_tag(row, Some(tag)));
        let key = norm_path_key(&cand);
        if used_keys.contains(&key) {
            continue;
        }
        if cand.exists() && !matches_existing_file(&cand, row.data_size) {
            continue;
        }
        used_keys.insert(key);
        return cand;
    }

    let base_tag = &tags[0];
    for idx in 2..=9999u32 {
        let tag = format!("{base_tag}_{idx}");
        let cand = user_dir.join(ctx.rel_path_with_tag(row, Some(&tag)));
        let key = norm_path_key(&cand);
        if used_keys.contains(&key) {
            continue;
        }
        if cand.exists() && !matches_existing_file(&cand, row.data_size) {
            continue;
        }
        used_keys.insert(key);
        return cand;
    }

    let fallback = user_dir.join(ctx.rel_path_with_tag(row, Some(&row.url_hash)));
    used_keys.insert(norm_path_key(&fallback));
    fallback
}

/// 规划全部任务的最终落盘路径，并拆分为「待下载」与「已存在（跳过）」。
///
/// 同文案防覆盖策略（兼顾向后兼容与确定性）：
/// - **无碰撞（绝大多数作品）**：保持原有干净文件名，不破坏老用户已下载文件。
/// - **同批次多条作品映射到同一文件名**：
///   - 若磁盘原路径已有文件且字节数与其中某条的 `data_size` 吻合，让该条继续认领原路径（跳过不重下）；
///   - 其余碰撞作品按 `aweme_id` 尾段追加确定性后缀（如 `2025-03-04_文案_98056442.mp4`），
///     互不覆盖且彻底消除并发写同一 `.tmp` 的竞态。
/// - **跨批次碰撞**：单条下载时若原路径已存在但磁盘大小 ≠ `data_size`，说明是另一条同文案作品，
///   自动切到带 `aweme_id` 尾段的路径，不覆盖旧文件也不静默跳过新作品。
pub fn plan_downloads(rows: &[TaskRow], ctx: &DownloadCtx) -> (Vec<PlannedTask>, Vec<PlannedTask>) {
    // 同一作者只解析一次 user_dir（避免重复扫盘查 .sec_uid 标记）
    let mut dir_cache: HashMap<(String, String, String), PathBuf> = HashMap::new();
    let mut user_dirs: Vec<PathBuf> = Vec::with_capacity(rows.len());
    let mut base_paths: Vec<PathBuf> = Vec::with_capacity(rows.len());
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();

    for (i, r) in rows.iter().enumerate() {
        let dir_key = (
            r.owner_nickname.clone(),
            r.owner_unique_id.clone(),
            r.owner_sec_uid.clone(),
        );
        let udir = dir_cache
            .entry(dir_key)
            .or_insert_with(|| ctx.user_dir(r))
            .clone();
        let bp = udir.join(ctx.rel_path(r));
        groups.entry(norm_path_key(&bp)).or_default().push(i);
        user_dirs.push(udir);
        base_paths.push(bp);
    }

    let mut assigned: Vec<Option<PathBuf>> = vec![None; rows.len()];
    let mut used_keys: HashSet<String> = HashSet::new();

    // 先处理无碰撞组，锁定其默认路径，避免后分配的消歧名撞上别的作品的正常路径
    for (i, r) in rows.iter().enumerate() {
        let base_key = norm_path_key(&base_paths[i]);
        if groups.get(&base_key).map(|v| v.len()).unwrap_or(0) != 1 {
            continue;
        }
        let bp = &base_paths[i];
        if !bp.exists() || matches_existing_file(bp, r.data_size) {
            used_keys.insert(base_key);
            assigned[i] = Some(bp.clone());
        }
    }

    // 再处理单条磁盘大小冲突（跨批次同文案）与同批次多条碰撞组
    let mut handled_groups: HashSet<String> = HashSet::new();
    for i in 0..rows.len() {
        if assigned[i].is_some() {
            continue;
        }
        let base_key = norm_path_key(&base_paths[i]);
        if !handled_groups.insert(base_key.clone()) {
            continue;
        }
        let indices = match groups.get(&base_key) {
            Some(v) => v,
            None => continue,
        };

        if indices.len() == 1 {
            // 跨批次同文案碰撞：磁盘已有同名文件但大小不等于本作品 data_size
            let idx = indices[0];
            let p = pick_disambiguated_path(ctx, &user_dirs[idx], &rows[idx], &mut used_keys);
            assigned[idx] = Some(p);
            continue;
        }

        // 同批次碰撞组：先看原路径是否已有某个作品落盘（按 data_size 精确认领，避免老文件被重下）
        let bp = &base_paths[indices[0]];
        let mut claimed_base: Option<usize> = None;
        if let Ok(meta) = std::fs::metadata(bp) {
            if meta.is_file() {
                let disk_len = meta.len();
                if let Some(&winner) = indices
                    .iter()
                    .find(|&&idx| rows[idx].data_size > 0 && rows[idx].data_size == disk_len)
                {
                    used_keys.insert(base_key);
                    assigned[winner] = Some(bp.clone());
                    claimed_base = Some(winner);
                }
            }
        }

        for &idx in indices {
            if Some(idx) == claimed_base {
                continue;
            }
            let p = pick_disambiguated_path(ctx, &user_dirs[idx], &rows[idx], &mut used_keys);
            assigned[idx] = Some(p);
        }
    }

    let mut todo = Vec::new();
    let mut already = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let target = assigned[i].take().unwrap_or_else(|| base_paths[i].clone());
        let plan = PlannedTask {
            row: r.clone(),
            user_dir: user_dirs[i].clone(),
            target,
        };
        if matches_existing_file(&plan.target, plan.row.data_size) {
            already.push(plan);
        } else {
            todo.push(plan);
        }
    }
    (todo, already)
}

/// 拆分「已存在（跳过）」与「待下载」。按任务各自的用户目录判断。
pub fn plan_targets(rows: &[TaskRow], ctx: &DownloadCtx) -> (Vec<TaskRow>, Vec<TaskRow>) {
    let (todo, already) = plan_downloads(rows, ctx);
    (
        todo.into_iter().map(|p| p.row).collect(),
        already.into_iter().map(|p| p.row).collect(),
    )
}

struct TaskOutcome {
    ok: bool,
    desc: String,
    reason: Option<String>,
    /// true = 复用了已有文件（含移动/改名），没有实际下载
    reused: bool,
}

/// 单作品进度的增量收集器：并发任务写进 dirty map，后台每 200ms 合并推送一次。
#[derive(Clone, Default)]
struct ItemProgressHub {
    dirty: Arc<Mutex<HashMap<String, DownloadItemProgress>>>,
}

impl ItemProgressHub {
    fn update(&self, item: DownloadItemProgress) {
        self.dirty
            .lock()
            .expect("item progress poisoned")
            .insert(item.id.clone(), item);
    }

    fn drain(&self) -> Vec<DownloadItemProgress> {
        let mut g = self.dirty.lock().expect("item progress poisoned");
        if g.is_empty() {
            return Vec::new();
        }
        g.drain().map(|(_, v)| v).collect()
    }
}

async fn download_task(
    task: PlannedTask,
    ctx: Arc<DownloadCtx>,
    cancel: CancelToken,
    reuse_index: Arc<Mutex<reuse::ReuseIndex>>,
    hub: ItemProgressHub,
) -> TaskOutcome {
    let row = task.row;
    let label = row.desc.clone();
    let user_dir = task.user_dir;
    let want = task.target;
    let want_str = want.to_string_lossy().to_string();

    let report = |status: &str, downloaded: u64, total: u64, error: String, save_path: String| {
        hub.update(DownloadItemProgress {
            id: row.id.clone(),
            desc: row.desc.clone(),
            kind: row.kind.clone(),
            status: status.to_string(),
            downloaded,
            total,
            error,
            save_path,
        });
    };

    if cancel.is_cancelled() {
        report("stopped", 0, row.data_size, String::new(), String::new());
        return TaskOutcome {
            ok: false,
            desc: label,
            reason: None,
            reused: false,
        };
    }

    // ---- 第一步：目标路径已存在（且大小吻合）→ 跳过 ----
    if matches_existing_file(&want, row.data_size) {
        let sz = std::fs::metadata(&want).map(|m| m.len()).unwrap_or(row.data_size);
        report("skipped", sz, sz, String::new(), want_str.clone());
        return TaskOutcome {
            ok: true,
            desc: label,
            reason: None,
            reused: false,
        };
    }

    report("downloading", 0, row.data_size, String::new(), String::new());

    // ---- 第二步：大小预检。同目录下大小相同 → 视为同一作品 ----
    // 优先使用服务端 JSON 已给的 `data_size`（零网络请求）；
    // 缺失 `data_size`（如静态图集）时，仅在目标目录存在候选文件时才发 HEAD，避免空目录白发请求。
    let known_size = if row.data_size > 0 {
        Some(row.data_size)
    } else {
        let has_cand = reuse_index
            .lock()
            .expect("reuse poisoned")
            .ensure_scanned_has_candidates(&user_dir);
        if has_cand {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    report("stopped", 0, 0, String::new(), String::new());
                    return TaskOutcome {
                        ok: false,
                        desc: label,
                        reason: None,
                        reused: false,
                    };
                }
                sz = reuse::remote_size(&ctx.client, &row.url, &ctx.cookie) => sz,
            }
        } else {
            None
        }
    };

    if let Some(size) = known_size {
        let hit = {
            let mut idx = reuse_index.lock().expect("reuse poisoned");
            idx.claim_same_size(&user_dir, size)
        };
        if let Some(old) = hit {
            if let Err(e) = ensure_dir(&want.parent().unwrap_or(&user_dir)).await {
                eprintln!("[reuse] 建目录失败: {e}");
            }
            match reuse::move_file(&old, &want) {
                Ok(()) => {
                    reuse_index
                        .lock()
                        .expect("reuse poisoned")
                        .rekey(&row.desc, &want);
                    report("reused", size, size, String::new(), want_str.clone());
                    return TaskOutcome {
                        ok: true,
                        desc: label,
                        reason: None,
                        reused: true,
                    };
                }
                Err(e) => {
                    // 移动失败就正常下载，不因为复用失败而丢文件
                    eprintln!("[reuse] 移动失败，改为重新下载: {e}");
                }
            }
        }
    }

    // ---- 第三步：真正下载 ----
    let folder = want.parent().map(|p| p.to_path_buf()).unwrap_or(user_dir.clone());
    if let Err(e) = ensure_dir(&folder).await {
        let msg = format!("创建目录失败: {e}");
        report("failed", 0, row.data_size, msg.clone(), String::new());
        return TaskOutcome {
            ok: false,
            desc: label,
            reason: Some(msg),
            reused: false,
        };
    }

    // 文件名主干：与 want 保持一致（合集/日期/消歧后缀都由 plan_downloads 决定）
    let file_stem = want
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| row.desc.clone());

    let last_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let last_total = Arc::new(std::sync::atomic::AtomicU64::new(row.data_size));
    let hub_cb = hub.clone();
    let id_cb = row.id.clone();
    let desc_cb = row.desc.clone();
    let kind_cb = row.kind.clone();
    let lb = last_bytes.clone();
    let lt = last_total.clone();
    let on_progress = move |downloaded: u64, total: u64| {
        lb.store(downloaded, Ordering::Relaxed);
        if total > 0 {
            lt.store(total, Ordering::Relaxed);
        }
        hub_cb.update(DownloadItemProgress {
            id: id_cb.clone(),
            desc: desc_cb.clone(),
            kind: kind_cb.clone(),
            status: "downloading".to_string(),
            downloaded,
            total: if total > 0 {
                total
            } else {
                lt.load(Ordering::Relaxed)
            },
            error: String::new(),
            save_path: String::new(),
        });
    };

    let want_motion_photo = row.kind == "live"
        && ctx.live_photo_mode == "motion_photo"
        && !row.live_photo_url.is_empty();
    let want_both = row.kind == "live"
        && ctx.live_photo_mode == "both"
        && !row.live_photo_url.is_empty();
    let video_target = if want_motion_photo {
        want.with_extension("mp4")
    } else {
        want.clone()
    };

    let opts = DownloadOpts {
        url: &row.url,
        folder: &folder,
        base_name: &file_stem,
        ext: &row.ext,
        url_hash: &row.url_hash,
        referer: &ctx.referer,
        cookie: &ctx.cookie,
        exact_path: Some(&video_target),
        expected_size: (row.data_size > 0).then_some(row.data_size),
        cancel: Some(&cancel),
        on_progress: Some(&on_progress),
    };

    let cancel_cb = cancel.clone();
    let should_stop = move || cancel_cb.is_cancelled();

    match download_with_retry(&ctx.client, &opts, &[], 3, &should_stop).await {
        Ok(Some(mut downloaded)) => {
            // 若用户开启「实况合成通用动态图」或「同时保存 JPG + MP4」，拉取静态封面图
            if want_motion_photo || want_both {
                let jpg_res = ctx
                    .client
                    .get(&row.live_photo_url)
                    .header("Referer", &ctx.referer)
                    .send()
                    .await;
                if let Ok(resp) = jpg_res {
                    if resp.status().is_success() {
                        if let Ok(jpg_bytes) = resp.bytes().await {
                            if want_both {
                                let jpg_path = want.with_extension("jpg");
                                if !jpg_path.exists() {
                                    let tmp = want.with_extension("jpg.tmp");
                                    if tokio::fs::write(&tmp, &jpg_bytes).await.is_ok() {
                                        let _ = tokio::fs::rename(&tmp, &jpg_path).await;
                                    }
                                }
                            } else if let Ok(mp4_bytes) = tokio::fs::read(&downloaded).await {
                                if let Ok(combined) =
                                    live_photo::synthesize_motion_photo(&jpg_bytes, &mp4_bytes)
                                {
                                    let tmp = want.with_extension("jpg.tmp");
                                    if tokio::fs::write(&tmp, &combined).await.is_ok()
                                        && tokio::fs::rename(&tmp, &want).await.is_ok()
                                    {
                                        let _ = tokio::fs::remove_file(&downloaded).await;
                                        downloaded = want.clone();
                                    } else {
                                        let _ = tokio::fs::remove_file(&tmp).await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let size = std::fs::metadata(&downloaded).map(|m| m.len()).unwrap_or(0);
            reuse_index
                .lock()
                .expect("reuse poisoned")
                .register(&row.desc, &downloaded, size, &user_dir);
            let final_path = downloaded.to_string_lossy().to_string();
            report("done", size, size, String::new(), final_path);
            TaskOutcome {
                ok: true,
                desc: label,
                reason: None,
                reused: false,
            }
        }
        // 用户中止不算失败，也不该进失败明细
        Ok(None) => {
            report(
                "stopped",
                last_bytes.load(Ordering::Relaxed),
                last_total.load(Ordering::Relaxed),
                String::new(),
                String::new(),
            );
            TaskOutcome {
                ok: false,
                desc: label,
                reason: None,
                reused: false,
            }
        }
        Err(e) => {
            let msg = e.to_string();
            report(
                "failed",
                last_bytes.load(Ordering::Relaxed),
                last_total.load(Ordering::Relaxed),
                msg.clone(),
                String::new(),
            );
            TaskOutcome {
                ok: false,
                desc: label,
                reason: Some(msg),
                reused: false,
            }
        }
    }
}

/// 执行下载队列（兼容旧接口：内部自动做同批次碰撞消歧）。
pub async fn run_queue<F, S>(
    rows: Vec<TaskRow>,
    ctx: Arc<DownloadCtx>,
    should_stop: S,
    emit_progress: F,
) -> AppResult<DownloadSummary>
where
    F: Fn(ProgressEvent) + Send + Sync + 'static,
    S: Fn() -> bool + Send + Sync + Clone + 'static,
{
    let (todo, already) = plan_downloads(&rows, &ctx);
    let mut planned = todo;
    let protected: HashSet<PathBuf> = already.iter().map(|p| p.target.clone()).collect();
    // 直接调 run_queue 时，已存在项也放进队列让它立刻命中第一步跳过，保持 total == rows.len()
    planned.extend(already);
    run_planned_queue(planned, protected, ctx, should_stop, emit_progress).await
}

/// 执行已规划好的下载队列（不订阅单作品进度明细）。
pub async fn run_planned_queue<F, S>(
    tasks: Vec<PlannedTask>,
    protected: HashSet<PathBuf>,
    ctx: Arc<DownloadCtx>,
    should_stop: S,
    emit_progress: F,
) -> AppResult<DownloadSummary>
where
    F: Fn(ProgressEvent) + Send + Sync + 'static,
    S: Fn() -> bool + Send + Sync + Clone + 'static,
{
    run_planned_queue_with_items(tasks, protected, ctx, should_stop, emit_progress, |_| {}).await
}

/// 执行已规划好的下载队列，并通过 `emit_items` 节流推送每个作品的下载进度快照。
pub async fn run_planned_queue_with_items<F, S, I>(
    tasks: Vec<PlannedTask>,
    protected: HashSet<PathBuf>,
    ctx: Arc<DownloadCtx>,
    should_stop: S,
    emit_progress: F,
    emit_items: I,
) -> AppResult<DownloadSummary>
where
    F: Fn(ProgressEvent) + Send + Sync + 'static,
    S: Fn() -> bool + Send + Sync + Clone + 'static,
    I: Fn(Vec<DownloadItemProgress>) + Send + Sync + 'static,
{
    let total = tasks.len() as u32;
    emit_progress(ProgressEvent {
        mode: String::new(),
        completed: 0,
        total,
    });

    // 身份标记 + 预扫已有目录：放到阻塞线程池执行，避免目录很大时阻塞 Tokio 工作线程
    let unique_dirs: Vec<(PathBuf, String)> = {
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut out = Vec::new();
        for t in &tasks {
            if seen.insert(t.user_dir.clone()) {
                out.push((t.user_dir.clone(), t.row.owner_sec_uid.clone()));
            }
        }
        out
    };
    let reuse_index = tokio::task::spawn_blocking(move || {
        let mut idx = reuse::ReuseIndex::with_protected(protected);
        for (dir, sec_uid) in &unique_dirs {
            if let Err(e) = marker::ensure(dir, sec_uid) {
                eprintln!("[marker] 写身份标记失败: {e}");
            }
            let _ = idx.ensure_scanned_has_candidates(dir);
        }
        idx
    })
    .await
    .unwrap_or_else(|_| reuse::ReuseIndex::new());

    let reuse_index = Arc::new(Mutex::new(reuse_index));
    let sem = Arc::new(Semaphore::new(ctx.concurrency.max(1)));
    let completed = Arc::new(AtomicU32::new(0));
    let ok = Arc::new(AtomicU32::new(0));
    let failed = Arc::new(AtomicU32::new(0));
    let reused = Arc::new(AtomicU32::new(0));
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = CancelToken::new();

    let failures: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let hub = ItemProgressHub::default();
    let emit_items = Arc::new(emit_items);

    let emit = Arc::new(emit_progress);
    let last_emit = Arc::new(Mutex::new(Instant::now() - PROGRESS_THROTTLE));

    let bump = {
        let completed = completed.clone();
        let ok = ok.clone();
        let failed = failed.clone();
        let reused = reused.clone();
        let emit = emit.clone();
        let last_emit = last_emit.clone();
        Arc::new(move |success: bool, was_reused: bool, was_stopped: bool| {
            // 用户主动停止的任务不计入失败，也不该让成功/失败计数失真
            if was_stopped {
                return;
            }
            let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
            if success {
                ok.fetch_add(1, Ordering::Relaxed);
                if was_reused {
                    reused.fetch_add(1, Ordering::Relaxed);
                }
            } else {
                failed.fetch_add(1, Ordering::Relaxed);
            }
            let should = {
                let mut last = last_emit.lock().expect("throttle poisoned");
                if last.elapsed() >= PROGRESS_THROTTLE || done == total {
                    *last = Instant::now();
                    true
                } else {
                    false
                }
            };
            if should {
                emit(ProgressEvent {
                    mode: String::new(),
                    completed: done,
                    total,
                });
            }
        })
    };

    // 关键：watcher 必须在派发循环【之前】启动！
    // 此前 watcher 写在 for 循环后面，当所有并发槽位都满时主循环卡在 acquire_owned().await，
    // watcher 根本还没启动，导致在途大文件完全收不到停止信号。
    let watcher = {
        let cancel = cancel.clone();
        let cancelled = cancelled.clone();
        let should_stop_w = should_stop.clone();
        tokio::spawn(async move {
            loop {
                if should_stop_w() {
                    cancelled.store(true, Ordering::Relaxed);
                    cancel.cancel();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
    };

    // 定时批量冲刷单作品进度快照
    let flusher = {
        let hub = hub.clone();
        let emit_items = emit_items.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(ITEM_PROGRESS_THROTTLE).await;
                let batch = hub.drain();
                if !batch.is_empty() {
                    emit_items(batch);
                }
            }
        })
    };

    let mut set: JoinSet<()> = JoinSet::new();
    let mut iter = tasks.into_iter();

    while let Some(task) = iter.next() {
        if cancel.is_cancelled() || should_stop() {
            cancelled.store(true, Ordering::Relaxed);
            cancel.cancel();
            hub.update(DownloadItemProgress {
                id: task.row.id,
                desc: task.row.desc,
                kind: task.row.kind,
                status: "stopped".to_string(),
                downloaded: 0,
                total: task.row.data_size,
                error: String::new(),
                save_path: String::new(),
            });
            break;
        }
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                cancelled.store(true, Ordering::Relaxed);
                hub.update(DownloadItemProgress {
                    id: task.row.id,
                    desc: task.row.desc,
                    kind: task.row.kind,
                    status: "stopped".to_string(),
                    downloaded: 0,
                    total: task.row.data_size,
                    error: String::new(),
                    save_path: String::new(),
                });
                break;
            }
            res = sem.clone().acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => break,
            }
        };
        if cancel.is_cancelled() || should_stop() {
            cancelled.store(true, Ordering::Relaxed);
            cancel.cancel();
            hub.update(DownloadItemProgress {
                id: task.row.id,
                desc: task.row.desc,
                kind: task.row.kind,
                status: "stopped".to_string(),
                downloaded: 0,
                total: task.row.data_size,
                error: String::new(),
                save_path: String::new(),
            });
            break;
        }
        let ctx = ctx.clone();
        let bump = bump.clone();
        let cancel_t = cancel.clone();
        let failures = failures.clone();
        let reuse_index = reuse_index.clone();
        let hub_t = hub.clone();
        set.spawn(async move {
            let _permit = permit;
            let out = download_task(task, ctx, cancel_t, reuse_index, hub_t).await;
            let was_stopped = !out.ok && out.reason.is_none();
            if let Some(reason) = &out.reason {
                failures
                    .lock()
                    .expect("failures poisoned")
                    .push((out.desc.clone(), reason.clone()));
            }
            bump(out.ok, out.reused, was_stopped);
        });
    }

    // 剩余未排队的任务统一标记为 stopped
    for task in iter {
        hub.update(DownloadItemProgress {
            id: task.row.id,
            desc: task.row.desc,
            kind: task.row.kind,
            status: "stopped".to_string(),
            downloaded: 0,
            total: task.row.data_size,
            error: String::new(),
            save_path: String::new(),
        });
    }

    while set.join_next().await.is_some() {}

    watcher.abort();
    flusher.abort();

    // 收尾前做一次最终冲刷，确保所有任务的终态都已推送给前端
    let final_batch = hub.drain();
    if !final_batch.is_empty() {
        emit_items(final_batch);
    }

    let done = completed.load(Ordering::Relaxed);
    emit(ProgressEvent {
        mode: String::new(),
        completed: done,
        total,
    });

    let failures = failures.lock().expect("failures poisoned").clone();

    Ok(DownloadSummary {
        mode: String::new(),
        ok: ok.load(Ordering::Relaxed),
        skipped: 0,
        reused: reused.load(Ordering::Relaxed),
        failed: failed.load(Ordering::Relaxed),
        stopped: cancelled.load(Ordering::Relaxed),
        failures,
    })
}
