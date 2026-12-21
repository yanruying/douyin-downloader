//! 本地已下载作品库扫描与安全清理。
//!
//! 扫描 `<下载根目录>/作品下载/` 下的作者子目录与媒体文件（自动忽略 `.tmp` 与 `.sec_uid_*`），
//! 解析作者分组、来源类型（主页 / 点赞 / 收藏）、合集目录、日期与文件大小，供「已下载」页面展示。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadedAuthor {
    pub name: String,
    /// 去掉 `-like` / `-collect` 后的展示名
    pub display_name: String,
    /// "post" | "like" | "collect"
    pub category: String,
    pub count: usize,
    pub bytes: u64,
    pub path: String,
    pub latest_ms: u64,
    /// 从 `.sec_uid_<id>` 身份标记读取到的 sec_uid（用于匹配头像缓存）
    #[serde(default)]
    pub sec_uid: String,
    /// 缓存的用户头像 URL（由命令层从 SQLite / 账号列表填充）
    #[serde(default)]
    pub avatar_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadedFile {
    pub path: String,
    /// 相对下载根目录的正斜杠路径（供本机缩略图 HTTP 接口直接寻址）
    pub rel_path: String,
    /// 展示标题（不含扩展名与日期前缀）
    pub title: String,
    pub file_name: String,
    pub author: String,
    pub author_display: String,
    /// "post" | "like" | "collect"
    pub category: String,
    pub mix: String,
    pub date: String,
    /// "video" | "image" | "live"
    pub kind: String,
    pub ext: String,
    pub size: u64,
    pub modified_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadedLibrary {
    pub root: String,
    /// 本机缩略图 HTTP 基础地址（形如 `http://127.0.0.1:<port>/t/<token>`），由命令层填充
    pub thumb_base_url: String,
    pub total_files: usize,
    pub total_bytes: u64,
    pub authors: Vec<DownloadedAuthor>,
    pub files: Vec<DownloadedFile>,
}

fn read_dir_sec_uid(dir: &Path) -> String {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return String::new();
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if let Some(id) = s.strip_prefix(".sec_uid_") {
            if !id.is_empty() {
                return id.to_string();
            }
        }
    }
    String::new()
}

/// 去掉 `-<抖音号>` 后缀，只保留用户名展示（保留昵称自身中含有的 `-`）。
fn strip_unique_id_suffix(base: &str) -> String {
    if let Some((left, right)) = base.rsplit_once('-') {
        let r = right.trim();
        let l = left.trim();
        let looks_like_id = !r.is_empty()
            && r.len() >= 3
            && r.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        if !l.is_empty() && looks_like_id {
            return l.to_string();
        }
    }
    base.to_string()
}

fn author_category(folder_name: &str) -> (&'static str, String) {
    if let Some(base) = folder_name.strip_suffix("-like") {
        ("like", strip_unique_id_suffix(base))
    } else if let Some(base) = folder_name.strip_suffix("-collect") {
        ("collect", strip_unique_id_suffix(base))
    } else {
        ("post", strip_unique_id_suffix(folder_name))
    }
}

fn classify_media(stem: &str, ext_lower: &str) -> Option<&'static str> {
    match ext_lower {
        "mp4" | "mov" | "mkv" | "webm" | "m4v" => {
            if is_live_stem(stem) {
                Some("live")
            } else {
                Some("video")
            }
        }
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" => Some("image"),
        _ => None,
    }
}

fn is_live_stem(stem: &str) -> bool {
    // 实况图命名形如 `<文案>_live1` 或消歧后 `<文案>_live1_98056442`
    let mut parts = stem.rsplit('_');
    if let Some(last) = parts.next() {
        if let Some(rest) = last.strip_prefix("live") {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
        if let Some(prev) = parts.next() {
            if let Some(rest) = prev.strip_prefix("live") {
                if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                    return true;
                }
            }
        }
    }
    false
}

/// 拆分 `YYYY-MM-DD_文案` 中的日期前缀与纯文案。
fn split_date_prefix(stem: &str) -> (Option<String>, String) {
    let bytes = stem.as_bytes();
    if bytes.len() >= 11
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'_'
        && bytes[0..4].iter().all(|b| b.is_ascii_digit())
        && bytes[5..7].iter().all(|b| b.is_ascii_digit())
        && bytes[8..10].iter().all(|b| b.is_ascii_digit())
    {
        let date = stem[..10].to_string();
        let rest = stem[11..].trim();
        let title = if rest.is_empty() {
            stem.to_string()
        } else {
            rest.to_string()
        };
        return (Some(date), title);
    }
    (None, stem.to_string())
}

fn format_mtime_date(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|d| {
            use chrono::{Datelike, Local};
            let l = d.with_timezone(&Local);
            format!("{:04}-{:02}-{:02}", l.year(), l.month(), l.day())
        })
        .unwrap_or_default()
}

/// 扫描下载目录并返回所有已下载媒体文件与作者汇总。
pub fn scan_library(root: &Path) -> DownloadedLibrary {
    let root_str = root.to_string_lossy().to_string();
    if !root.is_dir() {
        return DownloadedLibrary {
            root: root_str,
            thumb_base_url: String::new(),
            total_files: 0,
            total_bytes: 0,
            authors: Vec::new(),
            files: Vec::new(),
        };
    }

    let mut files = Vec::new();
    let mut authors_map: HashMap<String, DownloadedAuthor> = HashMap::new();
    let mut total_bytes: u64 = 0;

    let Ok(top_rd) = std::fs::read_dir(root) else {
        return DownloadedLibrary {
            root: root_str,
            thumb_base_url: String::new(),
            total_files: 0,
            total_bytes: 0,
            authors: Vec::new(),
            files: Vec::new(),
        };
    };

    for entry in top_rd.flatten() {
        let author_path = entry.path();
        if !author_path.is_dir() {
            continue;
        }
        let author_name = entry.file_name().to_string_lossy().to_string();
        if author_name.starts_with('.') {
            continue;
        }
        let (category, display_name) = author_category(&author_name);

        let mut stack: Vec<(PathBuf, String)> = vec![(author_path.clone(), String::new())];
        while let Some((dir, mix)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for sub in rd.flatten() {
                let p = sub.path();
                let fname = sub.file_name().to_string_lossy().to_string();
                if fname.starts_with('.') || fname.ends_with(".tmp") {
                    continue;
                }
                if p.is_dir() {
                    let next_mix = if fname.eq_ignore_ascii_case("images") {
                        mix.clone()
                    } else if mix.is_empty() {
                        fname
                    } else {
                        format!("{mix}/{fname}")
                    };
                    stack.push((p, next_mix));
                    continue;
                }

                let ext_lower = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                let stem = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&fname)
                    .to_string();
                let Some(kind) = classify_media(&stem, &ext_lower) else {
                    continue;
                };
                let Ok(meta) = sub.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let size = meta.len();
                let modified_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let (parsed_date, title) = split_date_prefix(&stem);
                let date = parsed_date.unwrap_or_else(|| format_mtime_date(modified_ms));

                total_bytes = total_bytes.saturating_add(size);
                let stat = authors_map
                    .entry(author_name.clone())
                    .or_insert_with(|| DownloadedAuthor {
                        name: author_name.clone(),
                        display_name: display_name.clone(),
                        category: category.to_string(),
                        count: 0,
                        bytes: 0,
                        path: author_path.to_string_lossy().to_string(),
                        latest_ms: 0,
                        sec_uid: read_dir_sec_uid(&author_path),
                        avatar_url: String::new(),
                    });
                stat.count += 1;
                stat.bytes = stat.bytes.saturating_add(size);
                if modified_ms > stat.latest_ms {
                    stat.latest_ms = modified_ms;
                }

                let rel_path = p
                    .strip_prefix(root)
                    .ok()
                    .map(|rp| rp.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();

                files.push(DownloadedFile {
                    path: p.to_string_lossy().to_string(),
                    rel_path,
                    title,
                    file_name: fname,
                    author: author_name.clone(),
                    author_display: display_name.clone(),
                    category: category.to_string(),
                    mix: mix.clone(),
                    date,
                    kind: kind.to_string(),
                    ext: format!(".{ext_lower}"),
                    size,
                    modified_ms,
                });
            }
        }
    }

    // 默认按最近下载时间降序排列
    files.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms).then_with(|| a.file_name.cmp(&b.file_name)));

    let mut authors: Vec<DownloadedAuthor> = authors_map.into_values().collect();
    // 收藏与点赞始终置顶（收藏 → 点赞 → 普通用户），各自组内按最近下载倒序
    let category_rank = |c: &str| match c {
        "collect" => 0u8,
        "like" => 1u8,
        _ => 2u8,
    };
    authors.sort_by(|a, b| {
        category_rank(&a.category)
            .cmp(&category_rank(&b.category))
            .then_with(|| b.latest_ms.cmp(&a.latest_ms))
            .then_with(|| b.count.cmp(&a.count))
    });

    DownloadedLibrary {
        root: root_str,
        thumb_base_url: String::new(),
        total_files: files.len(),
        total_bytes,
        authors,
        files,
    }
}

/// 校验目标路径严格位于 `root` 内（防路径穿越），返回规范化后的路径。
pub fn resolve_inside_root(root: &Path, target: &Path) -> AppResult<PathBuf> {
    let canon_root = std::fs::canonicalize(root)
        .map_err(|_| AppError::msg("下载目录不存在"))?;
    let canon_target = std::fs::canonicalize(target)
        .map_err(|_| AppError::msg("文件不存在或已被移除"))?;
    if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
        return Err(AppError::msg("路径超出下载目录范围，已拒绝操作"));
    }
    if !canon_target.is_file() {
        return Err(AppError::msg("目标不是有效文件"));
    }
    Ok(canon_target)
}

/// 安全删除下载目录内的多个文件，并顺手清理变空的中间子目录（绝不删除 `root`）。
pub fn delete_files_inside_root(root: &Path, paths: &[String]) -> AppResult<u32> {
    let canon_root = std::fs::canonicalize(root)
        .map_err(|_| AppError::msg("下载目录不存在"))?;
    let mut deleted = 0u32;

    for raw in paths {
        let p = Path::new(raw);
        let Ok(canon) = std::fs::canonicalize(p) else {
            continue;
        };
        if !canon.starts_with(&canon_root) || canon == canon_root || !canon.is_file() {
            continue;
        }
        std::fs::remove_file(&canon)?;
        deleted += 1;

        // 向上清理空的 images/ 或空合集子目录（停在作者目录内，不删 root）
        let mut cur = canon.parent().map(|x| x.to_path_buf());
        while let Some(dir) = cur {
            if dir == canon_root || !dir.starts_with(&canon_root) {
                break;
            }
            let is_empty = std::fs::read_dir(&dir)
                .map(|mut rd| rd.next().is_none())
                .unwrap_or(false);
            if !is_empty {
                break;
            }
            let next = dir.parent().map(|x| x.to_path_buf());
            if std::fs::remove_dir(&dir).is_err() {
                break;
            }
            cur = next;
        }
    }

    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dy_lib_{name}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn scans_authors_mix_images_and_ignores_tmp_and_markers() {
        let root = tmp("scan");
        let a = root.join("张三-1001");
        let mix = a.join("旅行合集");
        let imgs = a.join("images");
        let like = root.join("李四-2002-like");
        std::fs::create_dir_all(&mix).unwrap();
        std::fs::create_dir_all(&imgs).unwrap();
        std::fs::create_dir_all(&like).unwrap();

        std::fs::write(a.join(".sec_uid_TEST"), b"").unwrap();
        std::fs::write(a.join("2025-05-06_海边日落.mp4"), vec![1u8; 100]).unwrap();
        std::fs::write(a.join("未完成.mp4.tmp"), vec![1u8; 50]).unwrap();
        std::fs::write(mix.join("2025-05-07_第一集.mp4"), vec![1u8; 200]).unwrap();
        std::fs::write(imgs.join("2025-05-08_图集_p1.jpeg"), vec![1u8; 80]).unwrap();
        std::fs::write(imgs.join("2025-05-08_图集_live1.mp4"), vec![1u8; 120]).unwrap();
        std::fs::write(like.join("点赞视频.mp4"), vec![1u8; 300]).unwrap();

        let lib = scan_library(&root);
        assert_eq!(lib.total_files, 5);
        assert_eq!(lib.total_bytes, 800);
        assert_eq!(lib.authors.len(), 2);

        let v = lib.files.iter().find(|f| f.title == "海边日落").unwrap();
        assert_eq!(v.date, "2025-05-06");
        assert_eq!(v.kind, "video");
        assert_eq!(v.mix, "");

        let m = lib.files.iter().find(|f| f.title == "第一集").unwrap();
        assert_eq!(m.mix, "旅行合集");

        let live = lib.files.iter().find(|f| f.kind == "live").unwrap();
        assert_eq!(live.title, "图集_live1");

        let liked = lib.files.iter().find(|f| f.title == "点赞视频").unwrap();
        assert_eq!(liked.category, "like");
        assert_eq!(liked.author_display, "李四");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_path_outside_root_and_deletes_safely() {
        let root = tmp("delete");
        let outside = tmp("outside");
        let outside_file = outside.join("keep.mp4");
        std::fs::write(&outside_file, b"keep").unwrap();

        let sub = root.join("作者A").join("images");
        std::fs::create_dir_all(&sub).unwrap();
        let target = sub.join("a.jpg");
        std::fs::write(&target, b"img").unwrap();

        assert!(resolve_inside_root(&root, &outside_file).is_err());
        assert!(resolve_inside_root(&root, &target).is_ok());

        let n = delete_files_inside_root(
            &root,
            &[
                outside_file.to_string_lossy().to_string(),
                target.to_string_lossy().to_string(),
            ],
        )
        .unwrap();
        assert_eq!(n, 1);
        assert!(outside_file.exists(), "目录外文件绝不能被删");
        assert!(!target.exists());
        assert!(!sub.exists(), "空子目录应一并清理");
        assert!(root.exists(), "根目录必须保留");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}
