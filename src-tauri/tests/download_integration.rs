//! 下载与队列的端到端集成测试：本地起 HTTP 服务，不依赖外网。
//!
//! 覆盖下载器的关键行为：
//! - 完整下载 + 原子落盘（.tmp 消失、目标文件存在）
//! - Range 断点续传（已有 .tmp 时只补剩余字节）
//! - 416 视为已完成
//! - 服务器不支持 Range（返回 200）时丢弃旧 .tmp 重写
//! - 队列并发 + 进度节流 + 已完成数正确

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use douyin_downloader_lib::download::single::{
    download_one, download_with_retry, DownloadOpts, Outcome,
};
use douyin_downloader_lib::download::{
    marker, plan_downloads, run_planned_queue, run_queue, DownloadCtx,
};
use douyin_downloader_lib::models::TaskRow;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const BODY: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// 极简 HTTP 服务：支持 Range，也可切到 no-range 模式。
async fn spawn_server(support_range: bool) -> (SocketAddr, Arc<AtomicU32>, tokio::task::JoinHandle<()>) {
    spawn_server_opts(support_range, 0).await
}

/// `delay_ms` 让响应变慢，用于验证停止/取消确实能中断在途任务。
async fn spawn_server_opts(
    support_range: bool,
    delay_ms: u64,
) -> (SocketAddr, Arc<AtomicU32>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicU32::new(0));
    let hits2 = hits.clone();

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let hits = hits2.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                // 只统计真正的下载请求；HEAD 是「大小预检」，不计入
                if req.starts_with("GET") {
                    hits.fetch_add(1, Ordering::Relaxed);
                }

                let total = BODY.len() as u64;
                let range_start = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .and_then(|l| {
                        l.split('=')
                            .nth(1)
                            .and_then(|v| v.split('-').next())
                            .and_then(|v| v.trim().parse::<u64>().ok())
                    });

                // HEAD：只回头部（大小预检用）
                if req.starts_with("HEAD") {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        BODY.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.flush().await;
                    return;
                }

                let (head, payload): (String, &[u8]) = match (support_range, range_start) {
                    (true, Some(start)) if start >= total => (
                        format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                        &[],
                    ),
                    (true, Some(start)) => {
                        let slice = &BODY[start as usize..];
                        (
                            format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                                slice.len(),
                                start,
                                total - 1,
                                total
                            ),
                            slice,
                        )
                    }
                    _ => (
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                        ),
                        BODY,
                    ),
                };

                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(payload).await;
                let _ = sock.flush().await;
            });
        }
    });

    (addr, hits, handle)
}

fn tmp_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dy_it_{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn opts<'a>(url: &'a str, folder: &'a std::path::Path, ext: &'a str) -> DownloadOpts<'a> {
    DownloadOpts {
        url,
        folder,
        base_name: "测试文件",
        ext,
        url_hash: "deadbeef",
        referer: "https://www.douyin.com/",
        cookie: "",
        exact_path: None,
        expected_size: None,
        cancel: None,
        on_progress: None,
    }
}

#[tokio::test]
async fn full_download_writes_atomically() {
    let (addr, _hits, _srv) = spawn_server(true).await;
    let dir = tmp_dir("full");
    let url = format!("http://{addr}/v.mp4");
    let client = reqwest::Client::new();

    let out = download_one(&client, &opts(&url, &dir, ".mp4"), &|| false)
        .await
        .unwrap();
    let path = match out {
        Outcome::Saved(p) => p,
        Outcome::Stopped => panic!("不应被停止"),
    };

    assert_eq!(std::fs::read(&path).unwrap(), BODY);
    assert_eq!(path.file_name().unwrap().to_string_lossy(), "测试文件.mp4");
    assert!(!path.with_extension("mp4.tmp").exists(), ".tmp 应已清理");
}

#[tokio::test]
async fn resumes_from_existing_tmp_with_range() {
    let (addr, _hits, _srv) = spawn_server(true).await;
    let dir = tmp_dir("resume");
    let url = format!("http://{addr}/v.mp4");
    let client = reqwest::Client::new();

    // 预置半截 .tmp
    let half = &BODY[..20];
    std::fs::write(dir.join("测试文件.mp4.tmp"), half).unwrap();

    let out = download_one(&client, &opts(&url, &dir, ".mp4"), &|| false)
        .await
        .unwrap();
    let path = match out {
        Outcome::Saved(p) => p,
        Outcome::Stopped => panic!(),
    };

    // 关键：内容必须是完整且正确的（续传不能重复写入前 20 字节）
    assert_eq!(std::fs::read(&path).unwrap(), BODY);
    assert_eq!(BODY.len(), 62);
}

#[tokio::test]
async fn range_beyond_eof_treated_as_complete() {
    let (addr, _hits, _srv) = spawn_server(true).await;
    let dir = tmp_dir("416");
    let url = format!("http://{addr}/v.mp4");
    let client = reqwest::Client::new();

    // .tmp 大小恰好等于服务端文件总长 → 服务端回 416，核对 Content-Range 后原子落盘
    std::fs::write(dir.join("测试文件.mp4.tmp"), BODY).unwrap();

    let out = download_one(&client, &opts(&url, &dir, ".mp4"), &|| false)
        .await
        .unwrap();

    match out {
        Outcome::Saved(p) => {
            assert_eq!(std::fs::read(&p).unwrap(), BODY);
        }
        Outcome::Stopped => panic!("416 应走完成分支"),
    }
}

#[tokio::test]
async fn oversized_tmp_416_recovers_by_restarting() {
    let (addr, _hits, _srv) = spawn_server(true).await;
    let dir = tmp_dir("416_oversized");
    let url = format!("http://{addr}/v.mp4");
    let client = reqwest::Client::new();

    // .tmp 比服务端真实文件还大（损坏的临时文件）→ 416 校验发现不一致后应清理并重下完整文件
    std::fs::write(dir.join("测试文件.mp4.tmp"), vec![b'x'; 200]).unwrap();

    let saved = download_with_retry(&client, &opts(&url, &dir, ".mp4"), &[], 3, &|| false)
        .await
        .unwrap()
        .expect("应自动清理超长 .tmp 并重新下载成功");

    assert_eq!(std::fs::read(&saved).unwrap(), BODY);
}

#[tokio::test]
async fn server_without_range_restarts_cleanly() {
    let (addr, _hits, _srv) = spawn_server(false).await;
    let dir = tmp_dir("norange");
    let url = format!("http://{addr}/v.mp4");
    let client = reqwest::Client::new();

    std::fs::write(dir.join("测试文件.mp4.tmp"), &BODY[..20]).unwrap();

    let out = download_one(&client, &opts(&url, &dir, ".mp4"), &|| false)
        .await
        .unwrap();
    let path = match out {
        Outcome::Saved(p) => p,
        Outcome::Stopped => panic!(),
    };

    // 服务端忽略 Range 返回 200 → 必须丢弃旧 .tmp 重写，不能拼接
    assert_eq!(std::fs::read(&path).unwrap(), BODY);
}

#[tokio::test]
async fn stop_flag_keeps_tmp_for_next_time() {
    let (addr, _hits, _srv) = spawn_server(true).await;
    let dir = tmp_dir("stop");
    let url = format!("http://{addr}/v.mp4");
    let client = reqwest::Client::new();

    // 立刻置停止 → 应在写盘前或写入中返回 Stopped
    let out = download_one(&client, &opts(&url, &dir, ".mp4"), &|| true)
        .await
        .unwrap();

    match out {
        Outcome::Stopped => {
            // .tmp 若已建则保留，供下次续传；关键是不要产出最终文件
            assert!(!dir.join("测试文件.mp4").exists(), "停止后不应有最终文件");
        }
        Outcome::Saved(_) => {
            // 极快完成时也允许（数据量很小）；此时同样验证内容完整
            assert_eq!(std::fs::read(dir.join("测试文件.mp4")).unwrap(), BODY);
        }
    }
}

fn task(n: usize, url: String) -> TaskRow {
    TaskRow {
        id: format!("t{n}"),
        aweme_id: format!("a{n}"),
        owner_nickname: String::new(),
        owner_unique_id: String::new(),
        owner_sec_uid: String::new(),
date: "2025-01-01".into(),
        desc: format!("任务{n}"),
        mix: String::new(),
        kind: "video".into(),
        url,
        play_url: String::new(),
        preview_url: String::new(),
        cover_url: String::new(),
        live_photo_url: String::new(),
        folders: Vec::new(),
        ext: ".mp4".into(),
        is_image: false,
        url_hash: format!("h{n}"),
        data_size: 0,
    }
}

#[tokio::test]
async fn queue_runs_all_and_throttles_progress() {
    let (addr, hits, _srv) = spawn_server(true).await;
    let base = tmp_dir("queue");
    let client = reqwest::Client::new();

    let rows: Vec<TaskRow> = (0..12)
        .map(|i| task(i, format!("http://{addr}/f{i}.mp4")))
        .collect();

    let ctx = Arc::new(DownloadCtx {
        client,
        cookie: String::new(),
        referer: "https://www.douyin.com/".into(),
        concurrency: 3,
        include_date: true,
        use_mix_folder: false,
        root: base.clone(),
        folder_suffix: String::new(),
        live_photo_mode: "mp4".into(),
    });

    let events = Arc::new(std::sync::Mutex::new(Vec::<(u32, u32)>::new()));
    let ev2 = events.clone();

    let started = std::time::Instant::now();
    let summary = run_queue(rows, ctx, || false, move |p| {
        ev2.lock().unwrap().push((p.completed, p.total));
    })
    .await
    .unwrap();
    let elapsed = started.elapsed();

    // 这个测试服务端对任何 URL 都返回同一份 BODY（大小恒定），
    // 所以「大小预检」会把后续任务判为同一作品并复用 —— 这是设计行为。
    // ok 含复用；reused 是其中被复用的条数；failed 必须为 0。
    assert_eq!(summary.ok, 12, "12 条都应成功处理: {summary:?}");
    assert_eq!(summary.failed, 0, "不应有失败: {summary:?}");
    println!("复用 {} 条，实际 HTTP 请求 {} 次",
        summary.reused, hits.load(Ordering::Relaxed));

    // 大小预检复用后，磁盘上只保留被复用的那一份（同大小视为同一作品）
    fn count_mp4(dir: &std::path::Path) -> usize {
        let mut n = 0;
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    n += count_mp4(&p);
                } else if p.extension().map(|x| x == "mp4").unwrap_or(false) {
                    n += 1;
                }
            }
        }
        n
    }
    let n = count_mp4(&base);
    assert!(n >= 1, "至少应有一个文件落盘: {n}");
    // 文件名应带日期前缀（在用户目录下）
    let user_dir = base.join("Douyin_User");
    let has_dated = std::fs::read_dir(&user_dir)
        .map(|rd| {
            rd.flatten().any(|e| {
                e.file_name().to_string_lossy().starts_with("2025-01-01_")
            })
        })
        .unwrap_or(false);
    assert!(has_dated, "落盘文件名应带日期前缀");

    let evs = events.lock().unwrap().clone();
    assert!(!evs.is_empty());
    assert_eq!(evs[0], (0, 12), "首个事件应是 0/12");
    assert_eq!(*evs.last().unwrap(), (12, 12), "末个事件应是 12/12");

    // 节流生效：12 个任务在 300ms 内跑完，中间事件数应远少于 12
    assert!(
        evs.len() <= 6,
        "节流应把事件数压到个位，实际 {} 条: {:?}（耗时 {:?}）",
        evs.len(),
        evs,
        elapsed
    );

    // 进度单调不减
    let mut prev = 0;
    for (c, _) in &evs {
        assert!(*c >= prev, "进度不应回退: {evs:?}");
        prev = *c;
    }
}

#[tokio::test]
async fn queue_respects_stop() {
    // 每个响应延迟 150ms，保证停止信号落在在途任务中间
    let (addr, _hits, _srv) = spawn_server_opts(true, 150).await;
    let base = tmp_dir("queue_stop");
    let client = reqwest::Client::new();

    let rows: Vec<TaskRow> = (0..30)
        .map(|i| task(i, format!("http://{addr}/f{i}.mp4")))
        .collect();

    let ctx = Arc::new(DownloadCtx {
        client,
        cookie: String::new(),
        referer: String::new(),
        concurrency: 2,
        include_date: false,
        use_mix_folder: false,
        root: base.clone(),
        folder_suffix: String::new(),
        live_photo_mode: "mp4".into(),
    });

    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let f2 = flag.clone();
    let stop_trigger = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        f2.store(true, Ordering::Relaxed);
    });

    let summary = run_queue(rows, ctx, move || flag.load(Ordering::Relaxed), |_| {})
        .await
        .unwrap();
    let _ = stop_trigger.await;

    assert!(summary.ok < 30, "停止后不应全部完成，实际完成 {}", summary.ok);
    // 已完成的文件必须完整可用
    for entry in std::fs::read_dir(&base).unwrap().filter_map(|e| e.ok()) {
        if entry.path().extension().map(|x| x == "mp4").unwrap_or(false) {
            assert_eq!(std::fs::read(entry.path()).unwrap(), BODY);
        }
    }
}

#[tokio::test]
async fn queue_skips_existing_files() {
    let (addr, hits, _srv) = spawn_server(true).await;
    let base = tmp_dir("queue_skip");
    let client = reqwest::Client::new();

    // 预置一个与预期路径同名的文件（在用户目录下），
    // 内容长度刻意不同于服务端 BODY，避免被大小预检误判为同作品
    let user_dir = base.join("Douyin_User");
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::write(user_dir.join("2025-01-01_任务0.mp4"), b"already-here-different-length").unwrap();

    let rows = vec![
        task(0, format!("http://{addr}/f0.mp4")),
        task(1, format!("http://{addr}/f1.mp4")),
    ];

    let ctx = Arc::new(DownloadCtx {
        client,
        cookie: String::new(),
        referer: String::new(),
        concurrency: 2,
        include_date: true,
        use_mix_folder: false,
        root: base.clone(),
        folder_suffix: String::new(),
        live_photo_mode: "mp4".into(),
    });

    let (todo, already) = douyin_downloader_lib::download::plan_targets(&rows, &ctx);
    assert_eq!(already.len(), 1, "应识别出 1 个已存在");
    assert_eq!(todo.len(), 1);

    let summary = run_queue(todo, ctx, || false, |_| {}).await.unwrap();
    assert_eq!(summary.ok, 1);
    assert_eq!(hits.load(Ordering::Relaxed), 1, "只应为新文件发请求");

    // 已存在文件不被覆盖
    assert_eq!(
        std::fs::read(base.join("Douyin_User").join("2025-01-01_任务0.mp4")).unwrap(),
        b"already-here-different-length"
    );
}

/// 模拟大文件下载途中被 CDN 频繁断流（断 6 次，超过 max_retries=3）：
/// 只要每次断流前都有新字节落入 .tmp，应自动沿 Range 续传直至完整落盘。
#[tokio::test]
async fn resumes_through_multiple_midstream_disconnects() {
    let payload: Arc<Vec<u8>> = Arc::new((0..(512 * 1024)).map(|i| (i % 251) as u8).collect());
    let chunk_cap = 90 * 1024usize; // 每次连接只发 90KB 就强断，512KB 需要 6 次连接
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let p_srv = payload.clone();

    let _srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let data = p_srv.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let total = data.len();
                let start = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .and_then(|l| {
                        l.split('=')
                            .nth(1)
                            .and_then(|v| v.split('-').next())
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);

                let remain = total.saturating_sub(start);
                let head = if start > 0 {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {remain}\r\nContent-Range: bytes {start}-{}/{total}\r\nConnection: close\r\n\r\n",
                        total - 1
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                    )
                };
                let _ = sock.write_all(head.as_bytes()).await;
                let end = (start + chunk_cap).min(total);
                let _ = sock.write_all(&data[start..end]).await;
                let _ = sock.flush().await;
                // 刻意提前关闭连接，模拟大文件拉流中途断链
            });
        }
    });

    let dir = tmp_dir("midstream_resume");
    let url = format!("http://{addr}/big.mp4");
    let client = douyin_downloader_lib::download::download_client().unwrap();
    let mut o = opts(&url, &dir, ".mp4");
    o.expected_size = Some(payload.len() as u64);

    let saved = download_with_retry(&client, &o, &[], 3, &|| false)
        .await
        .unwrap()
        .expect("大文件多次断流后应续传成功");

    assert_eq!(std::fs::read(&saved).unwrap(), *payload);
    assert!(!saved.with_extension("mp4.tmp").exists(), ".tmp 应清理干净");
}

/// 本地多文件服务器：按路径返回不同内容（用于验证同文案不同作品不覆盖）。
async fn spawn_multi_server(
    files: Vec<(&'static str, Vec<u8>)>,
) -> (SocketAddr, Arc<AtomicU32>, tokio::task::JoinHandle<()>) {
    let map: Arc<std::collections::HashMap<String, Vec<u8>>> = Arc::new(
        files
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    );
    let head_hits = Arc::new(AtomicU32::new(0));
    let head_hits2 = head_hits.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let map = map.clone();
            let head_hits = head_hits2.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first = req.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("/");
                if method == "HEAD" {
                    head_hits.fetch_add(1, Ordering::Relaxed);
                }
                let Some(body) = map.get(path) else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                if method != "HEAD" {
                    let _ = sock.write_all(body).await;
                }
                let _ = sock.flush().await;
            });
        }
    });

    (addr, head_hits, handle)
}

#[tokio::test]
async fn same_desc_works_in_same_batch_do_not_overwrite() {
    let data_a = vec![b'A'; 120];
    let data_b = vec![b'B'; 180];
    let (addr, head_hits, _srv) =
        spawn_multi_server(vec![("/a.mp4", data_a.clone()), ("/b.mp4", data_b.clone())]).await;

    let base = tmp_dir("same_desc_batch");
    let ctx = Arc::new(DownloadCtx {
        client: douyin_downloader_lib::download::download_client().unwrap(),
        cookie: String::new(),
        referer: "https://www.douyin.com/".into(),
        concurrency: 2,
        include_date: true,
        use_mix_folder: false,
        root: base.clone(),
        folder_suffix: String::new(),
        live_photo_mode: "mp4".into(),
    });

    let mut r1 = task(1, format!("http://{addr}/a.mp4"));
    r1.aweme_id = "7712823165698000001".into();
    r1.desc = "早安打卡".into();
    r1.data_size = data_a.len() as u64;

    let mut r2 = task(2, format!("http://{addr}/b.mp4"));
    r2.aweme_id = "7712823165698000002".into();
    r2.desc = "早安打卡".into();
    r2.data_size = data_b.len() as u64;

    let rows = vec![r1, r2];
    let (todo, already) = plan_downloads(&rows, &ctx);
    assert_eq!(todo.len(), 2, "同文案两作品都应进入待下载，不能互相覆盖");
    assert_eq!(already.len(), 0);
    assert_ne!(todo[0].target, todo[1].target, "两个作品目标路径必须不同");

    let summary = run_planned_queue(
        todo.clone(),
        std::collections::HashSet::new(),
        ctx.clone(),
        || false,
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(summary.ok, 2);
    assert_eq!(summary.failed, 0);
    assert_eq!(head_hits.load(Ordering::Relaxed), 0, "已有 data_size 时不应发 HEAD");

    // 两个文件均完整落盘且互不覆盖
    assert_eq!(std::fs::read(&todo[0].target).unwrap(), data_a);
    assert_eq!(std::fs::read(&todo[1].target).unwrap(), data_b);

    // 再次规划同一批次：应精确命中已存在并全部跳过
    let (todo2, already2) = plan_downloads(&rows, &ctx);
    assert_eq!(todo2.len(), 0, "二次下载应全部识别为已存在");
    assert_eq!(already2.len(), 2);
}

#[tokio::test]
async fn same_desc_cross_batch_preserves_old_and_downloads_new() {
    let data_a = vec![b'A'; 120];
    let data_b = vec![b'B'; 180];
    let (addr, _head_hits, _srv) =
        spawn_multi_server(vec![("/a.mp4", data_a.clone()), ("/b.mp4", data_b.clone())]).await;

    let base = tmp_dir("same_desc_cross");
    let user_dir = base.join("Douyin_User");
    std::fs::create_dir_all(&user_dir).unwrap();
    // 昨天已下载作品 A（干净无后缀名）
    let old_path = user_dir.join("2025-01-01_早安打卡.mp4");
    std::fs::write(&old_path, &data_a).unwrap();

    let ctx = Arc::new(DownloadCtx {
        client: douyin_downloader_lib::download::download_client().unwrap(),
        cookie: String::new(),
        referer: "https://www.douyin.com/".into(),
        concurrency: 2,
        include_date: true,
        use_mix_folder: false,
        root: base.clone(),
        folder_suffix: String::new(),
        live_photo_mode: "mp4".into(),
    });

    let mut r_a = task(1, format!("http://{addr}/a.mp4"));
    r_a.aweme_id = "7712823165698000001".into();
    r_a.desc = "早安打卡".into();
    r_a.data_size = data_a.len() as u64;

    let mut r_b = task(2, format!("http://{addr}/b.mp4"));
    r_b.aweme_id = "7712823165698000002".into();
    r_b.desc = "早安打卡".into();
    r_b.data_size = data_b.len() as u64;

    // 场景 1：仅单独下载新作品 B（跨批次碰撞）
    let (todo_single, already_single) = plan_downloads(std::slice::from_ref(&r_b), &ctx);
    assert_eq!(already_single.len(), 0, "磁盘大小不同，不能误判为已存在");
    assert_eq!(todo_single.len(), 1);
    assert_ne!(todo_single[0].target, old_path, "必须分配消歧路径，不覆盖作品 A");

    // 场景 2：一起抓主页（新作品 B 排在前面，旧作品 A 排在后面）
    let (todo_both, already_both) = plan_downloads(&[r_b.clone(), r_a.clone()], &ctx);
    assert_eq!(already_both.len(), 1, "旧作品 A 应继续认领原文件并跳过");
    assert_eq!(already_both[0].target, old_path);
    assert_eq!(todo_both.len(), 1, "只需下载新作品 B");
    assert_ne!(todo_both[0].target, old_path);

    let protected = already_both.iter().map(|p| p.target.clone()).collect();
    let summary = run_planned_queue(todo_both.clone(), protected, ctx, || false, |_| {})
        .await
        .unwrap();
    assert_eq!(summary.ok, 1);
    assert_eq!(std::fs::read(&old_path).unwrap(), data_a, "旧作品 A 保持原样");
    assert_eq!(std::fs::read(&todo_both[0].target).unwrap(), data_b, "新作品 B 完整落盘");
}

#[test]
fn renamed_author_reuses_old_dir_respecting_mode_suffix() {
    let base = tmp_dir("rename_dir");
    let sec = "MS4wLjABAAAA_RENAME_TEST";
    let old_post = base.join("旧昵称-1001");
    let old_like = base.join("旧昵称-1001-like");
    marker::ensure(&old_post, sec).unwrap();
    marker::ensure(&old_like, sec).unwrap();

    let mut row = task(1, "http://example.invalid/a.mp4".into());
    row.owner_nickname = "新昵称".into();
    row.owner_unique_id = "1001".into();
    row.owner_sec_uid = sec.into();

    let ctx_post = DownloadCtx {
        client: reqwest::Client::new(),
        cookie: String::new(),
        referer: String::new(),
        concurrency: 1,
        include_date: true,
        use_mix_folder: false,
        root: base.clone(),
        folder_suffix: String::new(),
        live_photo_mode: "mp4".into(),
    };
    let ctx_like = DownloadCtx {
        client: reqwest::Client::new(),
        cookie: String::new(),
        referer: String::new(),
        concurrency: 1,
        include_date: true,
        use_mix_folder: false,
        root: base.clone(),
        folder_suffix: "-like".into(),
        live_photo_mode: "mp4".into(),
    };

    assert_eq!(ctx_post.user_dir(&row), old_post, "主页模式应复用旧主页目录而非 -like");
    assert_eq!(ctx_like.user_dir(&row), old_like, "点赞模式应复用旧 -like 目录");
}

/// 回归测试：当所有并发槽位都占满且在途连接卡住（模拟大文件慢速下载/服务端挂起）时，
/// 触发停止信号必须在极短时间内（< 1s）立即中断所有在途任务并返回 stopped=true，
/// 不能卡在 acquire_owned().await 上等大文件下完。
#[tokio::test]
async fn stop_cancels_immediately_even_when_all_slots_stalled() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // 模拟极慢/挂起的大文件响应：发完 1KB 后保持连接 30 秒不关
    let _srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let head = "HTTP/1.1 200 OK\r\nContent-Length: 10485760\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&vec![b'Z'; 1024]).await;
                let _ = sock.flush().await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
        }
    });

    let base = tmp_dir("instant_stop");
    let rows: Vec<TaskRow> = (0..10)
        .map(|i| task(i, format!("http://{addr}/slow{i}.mp4")))
        .collect();

    let ctx = Arc::new(DownloadCtx {
        client: douyin_downloader_lib::download::download_client().unwrap(),
        cookie: String::new(),
        referer: String::new(),
        concurrency: 3, // 3 个槽位全部被占满，剩下 7 个卡在等待信号量
        include_date: false,
        use_mix_folder: false,
        root: base,
        folder_suffix: String::new(),
        live_photo_mode: "mp4".into(),
    });

    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let f2 = flag.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(180)).await;
        f2.store(true, Ordering::Relaxed);
    });

    let started = std::time::Instant::now();
    let summary = run_queue(rows, ctx, move || flag.load(Ordering::Relaxed), |_| {})
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert!(summary.stopped, "应标记为 stopped: {summary:?}");
    assert_eq!(summary.failed, 0, "用户主动停止不应计入失败: {summary:?}");
    assert!(
        elapsed < Duration::from_secs(2),
        "停止下载必须在 2 秒内响应，实际耗时 {:?}",
        elapsed
    );
}
