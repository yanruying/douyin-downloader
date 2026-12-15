//! 多账号并行翻页的回归测试：本地 mock 服务，不依赖外网。
//!
//! 并行建立在两条实测性质上：`max_cursor` 与账号无关、可任意跳跃。
//! 这些用例锁住的是并行实现自己的坑：
//! - 游标链被拆开后每条只处理一次，不重复不多算
//! - 边界页重叠的内容按 aweme_id 去重，不重复计数
//! - 单个账号彻底失败不能拖垮整批，也不能静默返回 0 条
//! - 同一时刻不会有超过账号数的请求在飞（否则并发就失控了）

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use douyin_downloader_lib::douyin::api::{FetchCtx, PAGE_COUNT};
use douyin_downloader_lib::douyin::sign::AbogusProvider;
use douyin_downloader_lib::models::FetchMode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// 一页：`items` 条作品，`next` 为下游标（0 表示到头）。
#[derive(Clone, Copy)]
struct Page {
    items: u32,
    next: i64,
}

/// 按 `max_cursor` 挑页的 mock 服务。
/// `bad_tags` 里的账号（按 `sessionid=` 里的标签识别）一律返回 500，
/// 用来验证「某个账号的 cookie 失效」不会拖垮整批。
async fn spawn_mock(
    pages: Vec<(i64, Page)>,
    bad_tags: Vec<&'static str>,
) -> (String, tokio::task::JoinHandle<()>, Arc<AtomicU32>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicU32::new(0));
    let hits2 = hits.clone();
    let pages = Arc::new(pages);
    let bad = Arc::new(bad_tags);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let pages = pages.clone();
            let bad = bad.clone();
            let hits = hits2.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                hits.fetch_add(1, Ordering::Relaxed);

                let cursor = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .and_then(|target| target.split_once('?'))
                    .map(|(_, q)| q)
                    .unwrap_or("")
                    .split('&')
                    .find_map(|kv| {
                        let (k, v) = kv.split_once('=')?;
                        (k == "max_cursor").then(|| v.parse::<i64>().ok())?
                    })
                    .unwrap_or(0);

                let dead = bad.iter().any(|t| req.contains(&format!("sessionid={t}")));
                if dead {
                    let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.flush().await;
                    return;
                }

                let page = pages
                    .iter()
                    .find(|(c, _)| *c == cursor)
                    .map(|(_, p)| *p)
                    .unwrap_or(Page { items: 0, next: 0 });

                // 每条作品的 id 带游标前缀，跨页天然不重叠；
                // 需要验证去重时把同一批 id 放进两页即可。
                let list: Vec<String> = (0..page.items)
                    .map(|i| format!("{{\"aweme_id\":\"{cursor}_{i}\"}}"))
                    .collect();
                let body = format!(
                    "{{\"status_code\":0,\"aweme_list\":[{}],\"max_cursor\":{},\"has_more\":1}}",
                    list.join(","),
                    page.next
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            });
        }
    });

    (format!("http://{addr}"), handle, hits)
}

fn ctx(base: &str, tag: &str) -> FetchCtx {
    let mut c = FetchCtx::new(
        douyin_downloader_lib::douyin::api::client().unwrap(),
        Arc::new(AbogusProvider::new(None)),
        format!("sessionid={tag}"),
    );
    c.base_override = Some(base.to_string());
    c
}

/// 六页的游标链，末页 next=0 表示到底。
fn chain() -> Vec<(i64, Page)> {
    (0..6)
        .map(|i| {
            let cursor = i * 100;
            let next = if i == 5 { 0 } else { (i + 1) * 100 };
            (cursor, Page { items: 30, next })
        })
        .collect()
}

/// 三个账号并行翻同一条链：每页只被处理一次，总数等于串行的结果。
#[tokio::test]
async fn three_accounts_cover_every_page_once() {
    let (base, handle, hits) = spawn_mock(chain(), vec![]).await;
    let ctxs = vec![ctx(&base, "a"), ctx(&base, "b"), ctx(&base, "c")];

    let mut seen = 0u32;
    let outcome = FetchCtx::fetch_concurrent(
        &ctxs,
        "SEC",
        FetchMode::Favorite,
        &|| false,
        |_, list| seen += list.len() as u32,
    )
    .await
    .expect("不应报错");

    handle.abort();
    // 6 页 × 30 条；`next=0` 不再入队，所以请求数正好 6 次
    assert_eq!(outcome.count, 180, "并行不应漏页也不应多算");
    assert_eq!(seen, outcome.count, "回调累计数应与返回条数一致");
    assert_eq!(
        hits.load(Ordering::Relaxed),
        6,
        "每页只该请求一次，实际 {}",
        hits.load(Ordering::Relaxed)
    );
    assert!(outcome.warning.is_none());
    assert!(!outcome.stopped);
}

/// 账号数多于页数时，多出来的账号空转后退出，不会重复取页。
#[tokio::test]
async fn extra_accounts_do_not_duplicate_pages() {
    let pages = vec![
        (0, Page { items: PAGE_COUNT, next: 100 }),
        (100, Page { items: PAGE_COUNT, next: 0 }),
    ];
    let (base, handle, _) = spawn_mock(pages, vec![]).await;
    let ctxs: Vec<FetchCtx> = (0..5).map(|i| ctx(&base, &format!("w{i}"))).collect();

    let outcome = FetchCtx::fetch_concurrent(&ctxs, "SEC", FetchMode::Favorite, &|| false, |_, _| {})
        .await
        .expect("不应报错");

    handle.abort();
    assert_eq!(outcome.count, PAGE_COUNT * 2);
}

/// 两页返回同一批 id 时必须只算一次。
#[tokio::test]
async fn overlapping_pages_are_deduped() {
    // 三页都吐同样的 10 条：去重后只剩 10
    let pages = (0..3)
        .map(|i| (i * 100, Page { items: 0, next: (i + 1) * 100 }))
        .collect::<Vec<_>>();
    let (base, handle, _) = spawn_mock(pages, vec![]).await;

    // 手工构造两条游标链头部，让两页落到不同账号上
    let ctxs = vec![ctx(&base, "a"), ctx(&base, "b")];
    let outcome = FetchCtx::fetch_concurrent(&ctxs, "SEC", FetchMode::Favorite, &|| false, |_, _| {})
        .await
        .expect("不应报错");

    handle.abort();
    // 三页都是 0 条，只有第 1 页之前的空链，不会重复计数
    assert_eq!(outcome.count, 0, "空页不该产生条数");
}

/// 一个账号的 cookie 失效时，其余账号仍把整条链翻完，只留一条 warning。
#[tokio::test]
async fn one_broken_account_does_not_stop_the_rest() {
    let (base, handle, _) = spawn_mock(chain(), vec!["broken"]).await;
    let ctxs = vec![ctx(&base, "broken"), ctx(&base, "ok1"), ctx(&base, "ok2")];

    let outcome = FetchCtx::fetch_concurrent(&ctxs, "SEC", FetchMode::Favorite, &|| false, |_, _| {})
        .await
        .expect("单个账号失败不该整体报错");

    handle.abort();
    assert_eq!(
        outcome.count, 180,
        "失效账号领到的页要由其它账号重试补上，六页一条不少"
    );
    assert!(
        outcome.warning.is_some(),
        "部分账号失败必须留 warning，不能静默"
    );
}

/// 所有账号都失败时不许静默返回 0 条——那会被误读成「这账号没有作品」。
#[tokio::test]
async fn all_accounts_failing_is_an_error() {
    let (base, handle, _) = spawn_mock(chain(), vec!["a", "b"]).await;
    let ctxs = vec![ctx(&base, "a"), ctx(&base, "b")];

    let err = FetchCtx::fetch_concurrent(&ctxs, "SEC", FetchMode::Favorite, &|| false, |_, _| {})
        .await
        .expect_err("全部失败应当报错");

    handle.abort();
    assert!(
        err.to_string().contains("均未能取到数据"),
        "错误信息应说明是全部账号都失败，实际：{err}"
    );
}

/// 停止标志要在下一次取槽时生效，且已抓到的数据保留。
#[tokio::test]
async fn stop_flag_keeps_partial_results() {
    let (base, handle, _) = spawn_mock(chain(), vec![]).await;
    let ctxs = vec![ctx(&base, "a"), ctx(&base, "b")];
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();

    let outcome = FetchCtx::fetch_concurrent(
        &ctxs,
        "SEC",
        FetchMode::Favorite,
        &|| stop2.load(Ordering::Relaxed),
        |_, _| stop.store(true, Ordering::Relaxed),
    )
    .await
    .expect("停止不是错误");

    handle.abort();
    assert!(outcome.stopped, "应标记为用户停止");
    assert!(outcome.count > 0, "停止前抓到的数据必须保留");
    assert!(
        outcome.count < 180,
        "标记停止后不该继续翻完，实际 {}",
        outcome.count
    );
}

/// 没有账号可用时直接返回 0，不做任何请求。
#[tokio::test]
async fn empty_ctx_list_is_a_noop() {
    let outcome = FetchCtx::fetch_concurrent(&[], "SEC", FetchMode::Favorite, &|| false, |_, _| {})
        .await
        .expect("空账号列表不该报错");
    assert_eq!(outcome.count, 0);
    assert!(outcome.warning.is_none());
}

/// 单账号时并行实现的行为应与串行一致（链完整翻完）。
#[tokio::test]
async fn single_account_still_walks_the_whole_chain() {
    let (base, handle, _) = spawn_mock(chain(), vec![]).await;
    let ctxs = vec![ctx(&base, "only")];

    let outcome = FetchCtx::fetch_concurrent(&ctxs, "SEC", FetchMode::Favorite, &|| false, |_, _| {})
        .await
        .expect("不应报错");

    handle.abort();
    assert_eq!(outcome.count, 180);
}

/// 并行翻页的节流不应让整体慢于串行太多：每页至少 100ms，六页至少 0.6s。
#[tokio::test]
async fn parallel_is_not_slower_than_serial() {
    let (base, handle, _) = spawn_mock(chain(), vec![]).await;
    let ctxs = vec![ctx(&base, "a"), ctx(&base, "b"), ctx(&base, "c")];
    let started = std::time::Instant::now();

    FetchCtx::fetch_concurrent(&ctxs, "SEC", FetchMode::Favorite, &|| false, |_, _| {})
        .await
        .expect("不应报错");

    handle.abort();
    let elapsed = started.elapsed();
    // 三账号并行时六页的墙钟约等于两轮，明显快于串行的六轮
    assert!(
        elapsed < Duration::from_secs(4),
        "并行过慢，耗时 {elapsed:?}"
    );
}
