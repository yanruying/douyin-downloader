//! 嵌入式 SQLite 存储（`data.db`）。
//!
//! 存放会持续增长的数据：
//! - `history_users`：历史用户列表（不设上限，按 `sec_uid` 主键去重）
//! - `following_users`：按登录账号分组的关注列表缓存
//! - `fetch_checkpoints`：增量抓取断点（`(mode, sec_uid)` -> 最新 `create_time` + 近期 `aweme_id` JSON）
//! - `meta`：内部迁移标记
//!
//! 轻量配置与多账号 Cookie 仍留在 `settings.json`。
//! 首次启动时若 `meta` 无迁移标记，会在单个事务内无感导入旧 `settings.json`
//! 的 `users` 与 `following` 字段（不清空原文件，保证回退旧版也不报错）。

use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};
use crate::models::{FollowingGroup, Settings, UserEntry};

const DB_FILENAME: &str = "data.db";
const MIGRATION_KEY: &str = "migrated_from_settings_v1";
const MAX_CHECKPOINT_IDS: usize = 300;

/// 某 `(mode, sec_uid)` 上次抓取的断点信息，用于「仅获取更新」。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FetchCheckpoint {
    pub mode: String,
    pub sec_uid: String,
    /// 上次见到的最新非置顶作品发布时间（Unix 秒）
    pub latest_create_time: i64,
    /// 近期见过的 aweme_id（最新在前，最多保留 MAX_CHECKPOINT_IDS 条）
    pub recent_ids: Vec<String>,
    pub updated_at: String,
}

pub struct DataDb {
    conn: Mutex<Connection>,
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn map_sql(e: rusqlite::Error) -> AppError {
    AppError::msg(format!("数据库操作失败: {e}"))
}

impl DataDb {
    /// 打开或创建 `<app_dir>/data.db` 并初始化表结构。
    pub fn open(app_dir: &Path) -> AppResult<Self> {
        std::fs::create_dir_all(app_dir)?;
        let path = app_dir.join(DB_FILENAME);
        let conn = Connection::open(&path).map_err(map_sql)?;
        Self::init_conn(conn)
    }

    /// 内存数据库（仅单元测试用）。
    #[cfg(test)]
    pub fn open_in_memory() -> AppResult<Self> {
        let conn = Connection::open_in_memory().map_err(map_sql)?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> AppResult<Self> {
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS history_users (
                sec_uid TEXT PRIMARY KEY,
                username TEXT NOT NULL,
                sort_order INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_history_order ON history_users(sort_order ASC, updated_at ASC);

            CREATE TABLE IF NOT EXISTS following_groups (
                account_id TEXT PRIMARY KEY,
                account_nickname TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL DEFAULT '',
                total INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS following_users (
                account_id TEXT NOT NULL,
                sec_uid TEXT NOT NULL,
                username TEXT NOT NULL,
                sort_order INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (account_id, sec_uid)
            );
            CREATE INDEX IF NOT EXISTS idx_following_account_order ON following_users(account_id, sort_order ASC);

            CREATE TABLE IF NOT EXISTS fetch_checkpoints (
                mode TEXT NOT NULL,
                sec_uid TEXT NOT NULL,
                latest_create_time INTEGER NOT NULL DEFAULT 0,
                recent_ids_json TEXT NOT NULL DEFAULT '[]',
                updated_at TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (mode, sec_uid)
            );

            CREATE TABLE IF NOT EXISTS user_profiles (
                sec_uid TEXT PRIMARY KEY,
                nickname TEXT NOT NULL DEFAULT '',
                avatar_url TEXT NOT NULL DEFAULT '',
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            "#,
        )
        .map_err(map_sql)?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// 从旧 `settings.json` 无感迁移 `users` 与 `following`（仅首次执行一次）。
    /// 不修改 `settings.json` 原字段，保证回退旧版 exe 也能正常读取。
    pub fn migrate_from_settings_if_needed(&self, settings: &Settings) -> AppResult<bool> {
        let mut conn = self.conn.lock().expect("db poisoned");
        let already: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![MIGRATION_KEY],
                |r| r.get(0),
            )
            .ok();
        if already.is_some() {
            return Ok(false);
        }

        let tx = conn.transaction().map_err(map_sql)?;
        let ts = now_unix_ms();

        // 1. 历史用户（去重保序）
        for (idx, u) in settings.users.iter().enumerate() {
            let sec = u.sec_uid.trim();
            if sec.is_empty() {
                continue;
            }
            let name = if u.username.trim().is_empty() {
                "未命名"
            } else {
                u.username.trim()
            };
            tx.execute(
                "INSERT INTO history_users (sec_uid, username, sort_order, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(sec_uid) DO UPDATE SET username = excluded.username",
                params![sec, name, idx as i64, ts],
            )
            .map_err(map_sql)?;
        }

        // 2. 关注列表分组
        for g in &settings.following {
            if g.account_id.trim().is_empty() {
                continue;
            }
            tx.execute(
                "INSERT INTO following_groups (account_id, account_nickname, updated_at, total)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(account_id) DO UPDATE SET
                   account_nickname = excluded.account_nickname,
                   updated_at = excluded.updated_at,
                   total = excluded.total",
                params![g.account_id, g.account_nickname, g.updated_at, g.total],
            )
            .map_err(map_sql)?;
            tx.execute(
                "DELETE FROM following_users WHERE account_id = ?1",
                params![g.account_id],
            )
            .map_err(map_sql)?;
            for (idx, u) in g.users.iter().enumerate() {
                let sec = u.sec_uid.trim();
                if sec.is_empty() {
                    continue;
                }
                tx.execute(
                    "INSERT INTO following_users (account_id, sec_uid, username, sort_order)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(account_id, sec_uid) DO UPDATE SET
                       username = excluded.username,
                       sort_order = excluded.sort_order",
                    params![g.account_id, sec, u.username, idx as i64],
                )
                .map_err(map_sql)?;
            }
        }

        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            params![MIGRATION_KEY],
        )
        .map_err(map_sql)?;
        tx.commit().map_err(map_sql)?;
        Ok(true)
    }

    // ---------------- 历史用户 ----------------

    pub fn list_history_users(&self) -> AppResult<Vec<UserEntry>> {
        let conn = self.conn.lock().expect("db poisoned");
        let mut stmt = conn
            .prepare(
                "SELECT username, sec_uid FROM history_users
                 ORDER BY sort_order ASC, updated_at ASC",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map([], |r| {
                Ok(UserEntry {
                    username: r.get(0)?,
                    sec_uid: r.get(1)?,
                })
            })
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(map_sql)?);
        }
        Ok(out)
    }

    /// 新增或更新单个历史用户（不设数量上限）。
    pub fn upsert_history_user(&self, username: &str, sec_uid: &str) -> AppResult<()> {
        let sec = sec_uid.trim();
        if sec.is_empty() {
            return Ok(());
        }
        let name = username.trim();
        let conn = self.conn.lock().expect("db poisoned");
        let ts = now_unix_ms();
        let next_order: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM history_users",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        conn.execute(
            "INSERT INTO history_users (sec_uid, username, sort_order, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(sec_uid) DO UPDATE SET
               username = CASE WHEN excluded.username != '' THEN excluded.username ELSE history_users.username END,
               updated_at = excluded.updated_at",
            params![sec, name, next_order, ts],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    /// 整体替换历史用户列表（供前端编辑/删除/刷新昵称保存）。
    pub fn replace_history_users(&self, users: &[UserEntry]) -> AppResult<()> {
        let mut conn = self.conn.lock().expect("db poisoned");
        let tx = conn.transaction().map_err(map_sql)?;
        let ts = now_unix_ms();
        tx.execute("DELETE FROM history_users", [])
            .map_err(map_sql)?;
        for (idx, u) in users.iter().enumerate() {
            let sec = u.sec_uid.trim();
            if sec.is_empty() {
                continue;
            }
            let name = if u.username.trim().is_empty() {
                "未命名"
            } else {
                u.username.trim()
            };
            tx.execute(
                "INSERT INTO history_users (sec_uid, username, sort_order, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(sec_uid) DO UPDATE SET
                   username = excluded.username,
                   sort_order = excluded.sort_order,
                   updated_at = excluded.updated_at",
                params![sec, name, idx as i64, ts],
            )
            .map_err(map_sql)?;
        }
        tx.commit().map_err(map_sql)?;
        Ok(())
    }

    // ---------------- 关注列表 ----------------

    pub fn list_following_groups(&self) -> AppResult<Vec<FollowingGroup>> {
        let conn = self.conn.lock().expect("db poisoned");
        let mut gstmt = conn
            .prepare(
                "SELECT account_id, account_nickname, updated_at, total
                 FROM following_groups ORDER BY account_id ASC",
            )
            .map_err(map_sql)?;
        let mut groups: Vec<FollowingGroup> = gstmt
            .query_map([], |r| {
                Ok(FollowingGroup {
                    account_id: r.get(0)?,
                    account_nickname: r.get(1)?,
                    updated_at: r.get(2)?,
                    total: r.get(3)?,
                    users: Vec::new(),
                })
            })
            .map_err(map_sql)?
            .filter_map(Result::ok)
            .collect();

        let mut ustmt = conn
            .prepare(
                "SELECT username, sec_uid FROM following_users
                 WHERE account_id = ?1 ORDER BY sort_order ASC",
            )
            .map_err(map_sql)?;
        for g in &mut groups {
            let rows = ustmt
                .query_map(params![g.account_id], |r| {
                    Ok(UserEntry {
                        username: r.get(0)?,
                        sec_uid: r.get(1)?,
                    })
                })
                .map_err(map_sql)?;
            for row in rows {
                g.users.push(row.map_err(map_sql)?);
            }
        }
        Ok(groups)
    }

    pub fn get_following_group(&self, account_id: &str) -> AppResult<FollowingGroup> {
        let conn = self.conn.lock().expect("db poisoned");
        let meta: Option<(String, String, i64)> = conn
            .query_row(
                "SELECT account_nickname, updated_at, total FROM following_groups WHERE account_id = ?1",
                params![account_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        let Some((account_nickname, updated_at, total)) = meta else {
            return Ok(FollowingGroup {
                account_id: account_id.to_string(),
                ..Default::default()
            });
        };
        let mut stmt = conn
            .prepare(
                "SELECT username, sec_uid FROM following_users
                 WHERE account_id = ?1 ORDER BY sort_order ASC",
            )
            .map_err(map_sql)?;
        let users = stmt
            .query_map(params![account_id], |r| {
                Ok(UserEntry {
                    username: r.get(0)?,
                    sec_uid: r.get(1)?,
                })
            })
            .map_err(map_sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sql)?;
        Ok(FollowingGroup {
            account_id: account_id.to_string(),
            account_nickname,
            updated_at,
            total,
            users,
        })
    }

    /// 覆盖保存某个账号的关注列表（取关的人必须消失）。
    pub fn set_following_group(&self, group: &FollowingGroup) -> AppResult<()> {
        let mut conn = self.conn.lock().expect("db poisoned");
        let tx = conn.transaction().map_err(map_sql)?;
        tx.execute(
            "INSERT INTO following_groups (account_id, account_nickname, updated_at, total)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(account_id) DO UPDATE SET
               account_nickname = excluded.account_nickname,
               updated_at = excluded.updated_at,
               total = excluded.total",
            params![
                group.account_id,
                group.account_nickname,
                group.updated_at,
                group.total
            ],
        )
        .map_err(map_sql)?;
        tx.execute(
            "DELETE FROM following_users WHERE account_id = ?1",
            params![group.account_id],
        )
        .map_err(map_sql)?;
        for (idx, u) in group.users.iter().enumerate() {
            let sec = u.sec_uid.trim();
            if sec.is_empty() {
                continue;
            }
            tx.execute(
                "INSERT INTO following_users (account_id, sec_uid, username, sort_order)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(account_id, sec_uid) DO UPDATE SET
                   username = excluded.username,
                   sort_order = excluded.sort_order",
                params![group.account_id, sec, u.username, idx as i64],
            )
            .map_err(map_sql)?;
        }
        tx.commit().map_err(map_sql)?;
        Ok(())
    }

    // ---------------- 增量抓取断点 ----------------

    pub fn get_checkpoint(&self, mode: &str, sec_uid: &str) -> AppResult<Option<FetchCheckpoint>> {
        if sec_uid.trim().is_empty() {
            return Ok(None);
        }
        let conn = self.conn.lock().expect("db poisoned");
        let row: Option<(i64, String, String)> = conn
            .query_row(
                "SELECT latest_create_time, recent_ids_json, updated_at
                 FROM fetch_checkpoints WHERE mode = ?1 AND sec_uid = ?2",
                params![mode, sec_uid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        let Some((latest_create_time, json, updated_at)) = row else {
            return Ok(None);
        };
        let recent_ids: Vec<String> = serde_json::from_str(&json).unwrap_or_default();
        Ok(Some(FetchCheckpoint {
            mode: mode.to_string(),
            sec_uid: sec_uid.to_string(),
            latest_create_time,
            recent_ids,
            updated_at,
        }))
    }

    /// 合并更新某 `(mode, sec_uid)` 的增量抓取断点（取更大的 `latest_create_time`，去重并截断 `recent_ids`）。
    pub fn update_checkpoint(
        &self,
        mode: &str,
        sec_uid: &str,
        latest_create_time: i64,
        new_ids: &[String],
    ) -> AppResult<()> {
        if sec_uid.trim().is_empty() || (latest_create_time <= 0 && new_ids.is_empty()) {
            return Ok(());
        }
        let prev = self.get_checkpoint(mode, sec_uid)?.unwrap_or_default();
        let merged_time = prev.latest_create_time.max(latest_create_time);
        let mut seen = std::collections::HashSet::new();
        let mut merged_ids = Vec::with_capacity(MAX_CHECKPOINT_IDS);
        for id in new_ids.iter().chain(prev.recent_ids.iter()) {
            if !id.is_empty() && seen.insert(id.as_str()) {
                merged_ids.push(id.clone());
                if merged_ids.len() >= MAX_CHECKPOINT_IDS {
                    break;
                }
            }
        }
        let json = serde_json::to_string(&merged_ids)?;
        let updated_at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let conn = self.conn.lock().expect("db poisoned");
        conn.execute(
            "INSERT INTO fetch_checkpoints (mode, sec_uid, latest_create_time, recent_ids_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(mode, sec_uid) DO UPDATE SET
               latest_create_time = excluded.latest_create_time,
               recent_ids_json = excluded.recent_ids_json,
               updated_at = excluded.updated_at",
            params![mode, sec_uid, merged_time, json, updated_at],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    // ---------------- 用户头像缓存 ----------------

    pub fn upsert_user_profile(&self, sec_uid: &str, nickname: &str, avatar_url: &str) -> AppResult<()> {
        let sec = sec_uid.trim();
        if sec.is_empty() || (nickname.trim().is_empty() && avatar_url.trim().is_empty()) {
            return Ok(());
        }
        let conn = self.conn.lock().expect("db poisoned");
        let ts = now_unix_ms();
        conn.execute(
            "INSERT INTO user_profiles (sec_uid, nickname, avatar_url, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(sec_uid) DO UPDATE SET
               nickname = CASE WHEN excluded.nickname != '' THEN excluded.nickname ELSE user_profiles.nickname END,
               avatar_url = CASE WHEN excluded.avatar_url != '' THEN excluded.avatar_url ELSE user_profiles.avatar_url END,
               updated_at = excluded.updated_at",
            params![sec, nickname.trim(), avatar_url.trim(), ts],
        )
        .map_err(map_sql)?;
        Ok(())
    }

    pub fn upsert_user_profiles_batch(&self, items: &[(String, String, String)]) -> AppResult<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().expect("db poisoned");
        let tx = conn.transaction().map_err(map_sql)?;
        let ts = now_unix_ms();
        for (sec_uid, nickname, avatar_url) in items {
            let sec = sec_uid.trim();
            if sec.is_empty() || avatar_url.trim().is_empty() {
                continue;
            }
            tx.execute(
                "INSERT INTO user_profiles (sec_uid, nickname, avatar_url, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(sec_uid) DO UPDATE SET
                   nickname = CASE WHEN excluded.nickname != '' THEN excluded.nickname ELSE user_profiles.nickname END,
                   avatar_url = excluded.avatar_url,
                   updated_at = excluded.updated_at",
                params![sec, nickname.trim(), avatar_url.trim(), ts],
            )
            .map_err(map_sql)?;
        }
        tx.commit().map_err(map_sql)?;
        Ok(())
    }

    pub fn list_user_avatars(&self) -> AppResult<std::collections::HashMap<String, String>> {
        let conn = self.conn.lock().expect("db poisoned");
        let mut stmt = conn
            .prepare("SELECT sec_uid, avatar_url FROM user_profiles WHERE avatar_url != ''")
            .map_err(map_sql)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(map_sql)?;
        let mut map = std::collections::HashMap::new();
        for row in rows {
            let (sec, url) = row.map_err(map_sql)?;
            map.insert(sec, url);
        }
        Ok(map)
    }

    pub fn list_user_nicknames(&self) -> AppResult<std::collections::HashMap<String, String>> {
        let conn = self.conn.lock().expect("db poisoned");
        let mut stmt = conn
            .prepare("SELECT sec_uid, nickname FROM user_profiles WHERE nickname != ''")
            .map_err(map_sql)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(map_sql)?;
        let mut map = std::collections::HashMap::new();
        for row in rows {
            let (sec, name) = row.map_err(map_sql)?;
            map.insert(sec, name);
        }
        Ok(map)
    }

    // ---------------- 存储统计与断点清理 ----------------

    pub fn storage_stats(&self, app_dir: &Path) -> (String, u64, usize, usize) {
        let path = app_dir.join(DB_FILENAME);
        let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let conn = self.conn.lock().expect("db poisoned");
        let history_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM history_users", [], |r| r.get(0))
            .unwrap_or(0);
        let checkpoint_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM fetch_checkpoints", [], |r| r.get(0))
            .unwrap_or(0);
        (
            path.to_string_lossy().to_string(),
            size_bytes,
            history_count.max(0) as usize,
            checkpoint_count.max(0) as usize,
        )
    }

    pub fn clear_checkpoints(&self) -> AppResult<usize> {
        let conn = self.conn.lock().expect("db poisoned");
        let n = conn
            .execute("DELETE FROM fetch_checkpoints", [])
            .map_err(map_sql)?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_settings_once_without_truncating() {
        let db = DataDb::open_in_memory().unwrap();
        let mut s = Settings::default();
        for i in 0..80 {
            s.users.push(UserEntry {
                username: format!("用户{i}"),
                sec_uid: format!("MS4wLjABAAAAsample_{i:04}"),
            });
        }
        s.following.push(FollowingGroup {
            account_id: "acc1".into(),
            account_nickname: "示例号".into(),
            updated_at: "2026-01-01 00:00:00".into(),
            total: 2,
            users: vec![
                UserEntry {
                    username: "关注A".into(),
                    sec_uid: "MS4wLjABAAAAsample_fa".into(),
                },
                UserEntry {
                    username: "关注B".into(),
                    sec_uid: "MS4wLjABAAAAsample_fb".into(),
                },
            ],
        });

        assert!(db.migrate_from_settings_if_needed(&s).unwrap());
        // 第二次调用直接跳过
        assert!(!db.migrate_from_settings_if_needed(&s).unwrap());

        let users = db.list_history_users().unwrap();
        assert_eq!(users.len(), 80, "不应受旧 50 条限制");
        assert_eq!(users[0].username, "用户0");
        assert_eq!(users[79].username, "用户79");

        let fg = db.get_following_group("acc1").unwrap();
        assert_eq!(fg.users.len(), 2);
        assert_eq!(fg.users[0].username, "关注A");
    }

    #[test]
    fn history_upsert_dedups_and_has_no_50_limit() {
        let db = DataDb::open_in_memory().unwrap();
        for i in 0..120 {
            db.upsert_history_user(&format!("u{i}"), &format!("sec_{i}"))
                .unwrap();
        }
        // 更新已有用户昵称
        db.upsert_history_user("新昵称", "sec_5").unwrap();
        let list = db.list_history_users().unwrap();
        assert_eq!(list.len(), 120);
        assert_eq!(
            list.iter().find(|u| u.sec_uid == "sec_5").unwrap().username,
            "新昵称"
        );
    }

    #[test]
    fn checkpoint_merges_latest_time_and_caps_ids() {
        let db = DataDb::open_in_memory().unwrap();
        db.update_checkpoint("post", "sec_x", 1000, &["a".into(), "b".into()])
            .unwrap();
        db.update_checkpoint("post", "sec_x", 2000, &["c".into(), "a".into()])
            .unwrap();
        let cp = db.get_checkpoint("post", "sec_x").unwrap().unwrap();
        assert_eq!(cp.latest_create_time, 2000);
        assert_eq!(cp.recent_ids, vec!["c", "a", "b"]);
    }
}
