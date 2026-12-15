//! 本机流式媒体预览代理：让 WebView 内 `<video>` / `<img>` 稳定直播抖音 CDN，
//! 彻底解决防盗链 Referer 403，同时透传 `Range` / `206` 支持拖动进度条。
//!
//! 安全设计：
//! - 仅绑定 `127.0.0.1:0` 回环随机端口，局域网不可访问；
//! - 每次启动生成随机 128-bit 路径 token；
//! - 采用不透明短票据（ticket_id → 已校验的抖音/CDN URL），不从 HTTP query 读取任意目标地址，
//!   杜绝 SSRF 与查询串二次编码错乱。

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use crate::error::{AppError, AppResult};

const MAX_TICKETS: usize = 4096;
const MAX_THUMB_CACHE: usize = 512;
const MAX_THUMB_CONCURRENCY: usize = 4;
const THUMB_MAX_EDGE: i32 = 384;
const MAX_REQ_BYTES: usize = 16 * 1024;

#[derive(Clone)]
enum TicketTarget {
    Remote(String),
    Local(PathBuf),
}

#[derive(Default)]
struct TicketStore {
    map: HashMap<u64, TicketTarget>,
    order: VecDeque<u64>,
}

impl TicketStore {
    fn insert(&mut self, id: u64, target: TicketTarget) {
        self.map.insert(id, target);
        self.order.push_back(id);
        while self.order.len() > MAX_TICKETS {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }

    fn get(&self, id: u64) -> Option<TicketTarget> {
        self.map.get(&id).cloned()
    }
}

#[derive(Default)]
struct ThumbCache {
    map: HashMap<(PathBuf, u64), Arc<Vec<u8>>>,
    order: VecDeque<(PathBuf, u64)>,
}

impl ThumbCache {
    fn get(&self, key: &(PathBuf, u64)) -> Option<Arc<Vec<u8>>> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: (PathBuf, u64), png: Arc<Vec<u8>>) {
        if self.map.contains_key(&key) {
            return;
        }
        self.map.insert(key.clone(), png);
        self.order.push_back(key);
        while self.order.len() > MAX_THUMB_CACHE {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }
}

#[derive(Clone)]
pub struct PreviewProxy {
    addr: SocketAddr,
    token: String,
    next_id: Arc<AtomicU64>,
    store: Arc<Mutex<TicketStore>>,
    library_root: Arc<Mutex<Option<PathBuf>>>,
}

impl PreviewProxy {
    /// 启动仅监听本机回环的流式预览代理。
    pub async fn start(client: reqwest::Client) -> AppResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let token = format!("{:032x}", rand::random::<u128>());
        let store = Arc::new(Mutex::new(TicketStore::default()));
        let library_root = Arc::new(Mutex::new(None));
        let thumb_cache = Arc::new(Mutex::new(ThumbCache::default()));
        let thumb_sem = Arc::new(Semaphore::new(MAX_THUMB_CONCURRENCY));

        let token_srv = token.clone();
        let store_srv = store.clone();
        let root_srv = library_root.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                let client = client.clone();
                let token = token_srv.clone();
                let store = store_srv.clone();
                let root = root_srv.clone();
                let cache = thumb_cache.clone();
                let sem = thumb_sem.clone();
                tokio::spawn(async move {
                    let _ = handle_conn(sock, client, token, store, root, cache, sem).await;
                });
            }
        });

        Ok(Self {
            addr,
            token,
            next_id: Arc::new(AtomicU64::new(1)),
            store,
            library_root,
        })
    }

    /// 登记当前扫描的已下载作品根目录，供 `/t/<token>` 缩略图接口安全寻址。
    pub fn set_library_root(&self, root: PathBuf) {
        *self.library_root.lock().expect("library root poisoned") = Some(root);
    }

    /// 返回缩略图基础地址（形如 `http://127.0.0.1:<port>/t/<token>`）。
    pub fn thumb_base_url(&self) -> String {
        format!("http://{}/t/{}", self.addr, self.token)
    }

    /// 登记一条已经过域名白名单校验的远端媒体地址，返回供 WebView 加载的本机代理 URL。
    pub fn register(&self, upstream_url: String) -> String {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.store
            .lock()
            .expect("preview store poisoned")
            .insert(id, TicketTarget::Remote(upstream_url));
        format!("http://{}/m/{}/{}", self.addr, self.token, id)
    }

    /// 登记一个已经过下载根目录边界校验的本地媒体文件，供 WebView 流式播放（支持 Range 拖动）。
    pub fn register_local(&self, path: PathBuf) -> String {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.store
            .lock()
            .expect("preview store poisoned")
            .insert(id, TicketTarget::Local(path));
        format!("http://{}/m/{}/{}", self.addr, self.token, id)
    }
}

fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp4") | Some("m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        _ => "application/octet-stream",
    }
}

fn parse_byte_range(raw: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = raw.trim().strip_prefix("bytes=")?.split(',').next()?.trim();
    let (s, e) = spec.split_once('-')?;
    if s.is_empty() {
        let suffix: u64 = e.trim().parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = s.trim().parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if e.trim().is_empty() {
        total - 1
    } else {
        e.trim().parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

async fn serve_local(
    sock: &mut TcpStream,
    method: &str,
    path: &Path,
    range: Option<String>,
) -> AppResult<()> {
    let mut file = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(_) => {
            write_simple(sock, "404 Not Found", "file not found").await;
            return Ok(());
        }
    };
    let total = file.metadata().await?.len();
    let content_type = mime_for_path(path);

    let (status_line, start, end) = match range {
        Some(ref r) => match parse_byte_range(r, total) {
            Some((s, e)) => ("206 Partial Content", s, e),
            None => {
                let resp = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
                return Ok(());
            }
        },
        None => ("200 OK", 0, total.saturating_sub(1)),
    };

    let len = if total == 0 { 0 } else { end - start + 1 };
    let mut head = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\n"
    );
    if status_line.starts_with("206") {
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
    }
    head.push_str("Access-Control-Allow-Origin: *\r\n");
    head.push_str("Access-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Type\r\n");
    head.push_str("Cache-Control: private, max-age=300\r\n");
    head.push_str("Connection: close\r\n\r\n");

    if sock.write_all(head.as_bytes()).await.is_err() {
        return Ok(());
    }
    if method == "HEAD" || len == 0 {
        let _ = sock.flush().await;
        return Ok(());
    }

    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start)).await?;
    }
    let mut remaining = len;
    let mut buf = vec![0u8; 64 * 1024];
    while remaining > 0 {
        let want = (buf.len() as u64).min(remaining) as usize;
        let n = file.read(&mut buf[..want]).await?;
        if n == 0 {
            break;
        }
        if sock.write_all(&buf[..n]).await.is_err() {
            break;
        }
        remaining -= n as u64;
    }
    let _ = sock.flush().await;
    Ok(())
}

async fn write_simple(sock: &mut TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.flush().await;
}

async fn serve_thumb(
    sock: &mut TcpStream,
    method: &str,
    query: &str,
    library_root: &Arc<Mutex<Option<PathBuf>>>,
    thumb_cache: &Arc<Mutex<ThumbCache>>,
    thumb_sem: &Arc<Semaphore>,
) -> AppResult<()> {
    let mut rel_path: Option<String> = None;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if k == "p" {
            rel_path = Some(v.into_owned());
            break;
        }
    }
    let Some(rel) = rel_path.filter(|s| !s.is_empty()) else {
        write_simple(sock, "400 Bad Request", "missing p").await;
        return Ok(());
    };

    let root = library_root.lock().expect("library root poisoned").clone();
    let Some(root) = root else {
        write_simple(sock, "404 Not Found", "library root not set").await;
        return Ok(());
    };

    let candidate = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    let canon = match crate::download::library::resolve_inside_root(&root, &candidate) {
        Ok(p) => p,
        Err(_) => {
            write_simple(sock, "403 Forbidden", "forbidden").await;
            return Ok(());
        }
    };

    let mtime_ms = std::fs::metadata(&canon)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let cache_key = (canon.clone(), mtime_ms);

    let cached = thumb_cache
        .lock()
        .expect("thumb cache poisoned")
        .get(&cache_key);
    if let Some(png) = cached {
        return write_png(sock, method, &png).await;
    }

    let _permit = match thumb_sem.acquire().await {
        Ok(p) => p,
        Err(_) => {
            write_simple(sock, "503 Service Unavailable", "busy").await;
            return Ok(());
        }
    };

    let cached = thumb_cache
        .lock()
        .expect("thumb cache poisoned")
        .get(&cache_key);
    if let Some(png) = cached {
        return write_png(sock, method, &png).await;
    }

    let extract_path = canon.clone();
    let extracted = tokio::task::spawn_blocking(move || {
        crate::download::thumb::extract_thumbnail_png(&extract_path, THUMB_MAX_EDGE)
    })
    .await
    .ok()
    .flatten();

    if let Some(bytes) = extracted {
        let arc = Arc::new(bytes);
        thumb_cache
            .lock()
            .expect("thumb cache poisoned")
            .insert(cache_key, arc.clone());
        return write_png(sock, method, &arc).await;
    }

    // 若图片文件无法由 Shell 生成缩略图，直接回退输出原图字节
    if mime_for_path(&canon).starts_with("image/") {
        return serve_local(sock, method, &canon, None).await;
    }

    write_simple(sock, "404 Not Found", "no thumbnail").await;
    Ok(())
}

async fn write_png(sock: &mut TcpStream, method: &str, png: &[u8]) -> AppResult<()> {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: private, max-age=3600\r\nConnection: close\r\n\r\n",
        png.len()
    );
    if sock.write_all(head.as_bytes()).await.is_err() {
        return Ok(());
    }
    if method != "HEAD" {
        let _ = sock.write_all(png).await;
    }
    let _ = sock.flush().await;
    Ok(())
}

async fn handle_conn(
    mut sock: TcpStream,
    client: reqwest::Client,
    expected_token: String,
    store: Arc<Mutex<TicketStore>>,
    library_root: Arc<Mutex<Option<PathBuf>>>,
    thumb_cache: Arc<Mutex<ThumbCache>>,
    thumb_sem: Arc<Semaphore>,
) -> AppResult<()> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    loop {
        let n = sock.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_REQ_BYTES {
            break;
        }
    }

    let req_text = String::from_utf8_lossy(&buf);
    let mut lines = req_text.lines();
    let Some(first) = lines.next() else {
        write_simple(&mut sock, "400 Bad Request", "bad request").await;
        return Ok(());
    };
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("");
    let (path, query) = raw_path
        .split_once('?')
        .map(|(p, q)| (p, q))
        .unwrap_or((raw_path, ""));

    if method == "OPTIONS" {
        let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Type\r\nConnection: close\r\n\r\n";
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.flush().await;
        return Ok(());
    }

    if method != "GET" && method != "HEAD" {
        write_simple(&mut sock, "405 Method Not Allowed", "method not allowed").await;
        return Ok(());
    }

    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    // 缩略图路由：/t/<token>?p=<rel_path>
    if segs.len() == 2 && segs[0] == "t" {
        if segs[1] != expected_token {
            write_simple(&mut sock, "403 Forbidden", "forbidden").await;
            return Ok(());
        }
        return serve_thumb(&mut sock, method, query, &library_root, &thumb_cache, &thumb_sem).await;
    }

    // 媒体流路由：/m/<token>/<ticket_id>
    if segs.len() != 3 || segs[0] != "m" || segs[1] != expected_token {
        write_simple(&mut sock, "403 Forbidden", "forbidden").await;
        return Ok(());
    }
    let Ok(ticket_id) = segs[2].parse::<u64>() else {
        write_simple(&mut sock, "400 Bad Request", "invalid ticket").await;
        return Ok(());
    };
    let Some(target) = store.lock().expect("preview store poisoned").get(ticket_id) else {
        write_simple(&mut sock, "404 Not Found", "ticket expired").await;
        return Ok(());
    };

    let range = lines.find_map(|line| {
        let (k, v) = line.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("range") {
            Some(v.trim().to_string())
        } else {
            None
        }
    });

    let upstream = match target {
        TicketTarget::Local(path) => {
            return serve_local(&mut sock, method, &path, range).await;
        }
        TicketTarget::Remote(u) => u,
    };

    let mut req = if method == "HEAD" {
        client.head(&upstream)
    } else {
        client.get(&upstream)
    }
    .header("Referer", "https://www.douyin.com/")
    .header("User-Agent", crate::douyin::api::UA);
    if let Some(r) = range {
        req = req.header("Range", r);
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            write_simple(&mut sock, "502 Bad Gateway", &format!("upstream error: {e}")).await;
            return Err(AppError::from(e));
        }
    };

    let status = resp.status();
    let reason = status.canonical_reason().unwrap_or("OK");
    let mut head = format!("HTTP/1.1 {} {}\r\n", status.as_u16(), reason);

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream");
    head.push_str(&format!("Content-Type: {content_type}\r\n"));

    if let Some(len) = resp
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
    {
        head.push_str(&format!("Content-Length: {len}\r\n"));
    }
    if let Some(cr) = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
    {
        head.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    if let Some(ar) = resp
        .headers()
        .get(reqwest::header::ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
    {
        head.push_str(&format!("Accept-Ranges: {ar}\r\n"));
    } else {
        head.push_str("Accept-Ranges: bytes\r\n");
    }

    head.push_str("Access-Control-Allow-Origin: *\r\n");
    head.push_str("Access-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges, Content-Type\r\n");
    head.push_str("Cache-Control: no-store\r\n");
    head.push_str("Connection: close\r\n\r\n");

    if sock.write_all(head.as_bytes()).await.is_err() {
        return Ok(());
    }

    if method == "HEAD" {
        let _ = sock.flush().await;
        return Ok(());
    }

    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(bytes) = chunk else {
            break;
        };
        if !bytes.is_empty() && sock.write_all(&bytes).await.is_err() {
            // 浏览器关闭弹窗或拖动进度条取消旧请求时会主动关连接，立刻退出释放上游流
            break;
        }
    }
    let _ = sock.flush().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proxy_injects_referer_and_forwards_range() {
        let body = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = upstream.local_addr().unwrap();

        let _srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let has_ref = req
                        .lines()
                        .any(|l| l.to_ascii_lowercase().starts_with("referer:") && l.contains("douyin.com"));
                    if !has_ref {
                        let _ = sock
                            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                    let range = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split('=').nth(1))
                        .and_then(|v| v.split_once('-'));
                    if let Some((s, e)) = range {
                        let start: usize = s.trim().parse().unwrap_or(0);
                        let end: usize = e.trim().parse().unwrap_or(body.len() - 1).min(body.len() - 1);
                        let slice = &body[start..=end];
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            body.len()
                        );
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(slice).await;
                    } else {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(body).await;
                    }
                    let _ = sock.flush().await;
                });
            }
        });

        let client = crate::download::download_client().unwrap();
        let proxy = PreviewProxy::start(client.clone()).await.unwrap();
        let url = proxy.register(format!("http://{up_addr}/demo.mp4"));

        // 1) 全量请求：上游要求 Referer，代理补齐后应 200 返回完整内容
        let r1 = client.get(&url).send().await.unwrap();
        assert_eq!(r1.status().as_u16(), 200);
        assert_eq!(r1.bytes().await.unwrap().as_ref(), body);

        // 2) Range 请求：应透传并返回 206 及精确分片
        let r2 = client.get(&url).header("Range", "bytes=10-19").send().await.unwrap();
        assert_eq!(r2.status().as_u16(), 206);
        assert_eq!(r2.bytes().await.unwrap().as_ref(), &body[10..=19]);

        // 3) 非法 token 应被 403 拒绝
        let bad = url.replace(&proxy.token, "00000000000000000000000000000000");
        let r3 = client.get(&bad).send().await.unwrap();
        assert_eq!(r3.status().as_u16(), 403);

        // 4) 本地文件 Range 预览
        let local_path = std::env::temp_dir().join("dy_preview_local_test.mp4");
        std::fs::write(&local_path, body).unwrap();
        let local_url = proxy.register_local(local_path.clone());
        let r4 = client
            .get(&local_url)
            .header("Range", "bytes=5-14")
            .send()
            .await
            .unwrap();
        assert_eq!(r4.status().as_u16(), 206);
        assert_eq!(r4.bytes().await.unwrap().as_ref(), &body[5..=14]);
        let _ = std::fs::remove_file(&local_path);

        // 5) 缩略图路由越权拦截
        let lib_dir = std::env::temp_dir().join("dy_preview_thumb_root");
        let _ = std::fs::create_dir_all(&lib_dir);
        proxy.set_library_root(lib_dir.clone());
        let bad_thumb = format!("{}?p=..%2Foutside.mp4", proxy.thumb_base_url());
        let r5 = client.get(&bad_thumb).send().await.unwrap();
        assert_eq!(r5.status().as_u16(), 403);
        let _ = std::fs::remove_dir_all(&lib_dir);
    }
}
