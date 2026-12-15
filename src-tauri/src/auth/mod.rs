//! 登录窗口 + Cookie 提取。
//!
//! 使用 Tauri 子 WebviewWindow 打开 douyin.com，
//! 由 Rust 侧读 cookie 存储（sessionid 是 HttpOnly，`document.cookie` 读不到）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::error::{AppError, AppResult};

pub const LOGIN_LABEL: &str = "login";
pub const LOGIN_URL: &str = "https://www.douyin.com/";

/// 登录窗口尺寸：模拟一个正常浏览器窗，扫码页需要足够宽。
const LOGIN_W: f64 = 1000.0;
const LOGIN_H: f64 = 720.0;

pub struct LoginState {
    pub polling: Arc<AtomicBool>,
}

impl Default for LoginState {
    fn default() -> Self {
        Self {
            polling: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// 创建（或重建）登录窗口。
///
/// 两件事共同保证「退出登录后再点登录一定回到扫码页」：
///
/// 1. 窗口总是重建，绝不复用——复用会带回上一次的页面与内存态 cookie。
/// 2. 窗口跑在隐私模式（InPrivate）下，cookie 只存在内存里、窗口一关就没了，
///    不会给下一次登录留下残留会话。
///
/// 注意隐私模式只能尽力而为：wry 在拿不到 ICoreWebView2Environment10 的旧运行时上
/// 会静默退回普通窗口（不报错），所以这里没法断言它一定生效。真正兜底的是
/// `clear_douyin_cookies`——它在开窗之前就把磁盘 profile 上的旧 sessionid 删掉了。
pub fn open_login_window(app: &AppHandle) -> AppResult<()> {
    if let Some(w) = app.get_webview_window(LOGIN_LABEL) {
        let _ = w.close();
        wait_window_gone(app, LOGIN_LABEL, Duration::from_secs(2));
    }

    // 隐私模式建窗失败就退回普通窗口：拿不到 ICoreWebView2Environment10 的老运行时
    // wry 会静默降级，但真报错时（例如 label 冲突）也值得再试一次普通模式。
    if let Err(first) = build_login_window(app, true) {
        if let Some(w) = app.get_webview_window(LOGIN_LABEL) {
            let _ = w.destroy();
        }
        wait_window_gone(app, LOGIN_LABEL, Duration::from_secs(2));
        if let Err(_second) = build_login_window(app, false) {
            if let Some(w) = app.get_webview_window(LOGIN_LABEL) {
                let _ = w.destroy();
            }
            return Err(AppError::from(first));
        }
    }
    Ok(())
}

fn build_login_window(app: &AppHandle, incognito: bool) -> Result<WebviewWindow, tauri::Error> {
    let url = Url::parse(LOGIN_URL).expect("LOGIN_URL 是常量，不可能解析失败");
    WebviewWindowBuilder::new(app, LOGIN_LABEL, WebviewUrl::External(url))
        .title("抖音登录 - 扫码后自动获取 Cookie")
        .inner_size(LOGIN_W, LOGIN_H)
        .min_inner_size(800.0, 600.0)
        .center()
        .user_agent(crate::douyin::api::UA)
        .incognito(incognito)
        .build()
}

/// 轮询等待窗口从窗口表里消失（Windows 上销毁是走消息循环的，不是同步的）。
fn wait_window_gone(app: &AppHandle, label: &str, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if app.get_webview_window(label).is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 从窗口 cookie 存储读取并拼成 `k=v; k=v` 串。
pub fn read_cookie_string(window: &WebviewWindow) -> AppResult<String> {
    let url = Url::parse(LOGIN_URL).map_err(|e| AppError::msg(format!("URL 非法: {e}")))?;
    let cookies = window.cookies_for_url(url).map_err(AppError::from)?;

    let mut parts: Vec<String> = cookies
        .iter()
        .map(|c| format!("{}={}", c.name(), c.value()))
        .collect();
    // 稳定输出，便于日志比对
    parts.sort();
    Ok(parts.join("; "))
}

/// 判断某个 cookie domain 是否属于抖音。
/// WebView2 里存的是 `.douyin.com` 这样的带前导点的形式，也可能带端口或子域。
fn is_douyin_domain(domain: &str) -> bool {
    let d = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    let d = d.split(':').next().unwrap_or("").to_string();
    let d = d.as_str();
    d == "douyin.com"
        || d.ends_with(".douyin.com")
        || d == "iesdouyin.com"
        || d.ends_with(".iesdouyin.com")
}

/// 清掉 WebView2 cookie 存储里属于抖音的条目，返回删除成功的条数。
///
/// 退出登录时只清 settings.json 里的 cookie 串是不够的：登录窗口用的是
/// 同一份 WebView2 user data folder，cookie 存在磁盘上，新建的窗口一加载
/// douyin.com 就能读到上次的 sessionid，表现为「刚退出登录又自动登回原账号」。
///
/// 返回删掉的 cookie 条数。删除在 Windows 上是异步落盘的，所以这里轮询复查，
/// 直到读不到抖音 cookie 或尝试次数用尽。
pub async fn clear_douyin_cookies(app: &AppHandle) -> AppResult<usize> {
    // 必须用主窗口，不能用登录窗口：登录窗口跑在隐私模式下，它的 cookie 存在
    // 内存里、随窗口销毁消失，看不见磁盘 profile 上那份旧 sessionid。要清的正是
    // 后者。主窗口用默认 user data folder，读到的就是磁盘 profile。
    let Some(win) = app.get_webview_window("main").or_else(|| app.get_webview_window(LOGIN_LABEL))
    else {
        return Ok(0);
    };

    let mut removed = 0usize;
    for _ in 0..10 {
        let cookies = win.cookies().map_err(AppError::from)?;
        let douyin: Vec<_> = cookies
            .into_iter()
            .filter(|c| c.domain().map(is_douyin_domain).unwrap_or(false))
            .collect();
        if douyin.is_empty() {
            break;
        }
        for c in douyin {
            if win.delete_cookie(c).is_ok() {
                removed += 1;
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    // localStorage / IndexedDB / service worker 里也可能缓存登录态。
    // Windows 上这个调用作用于整个 WebView2 profile（同一 user data folder 的所有窗口），
    // 正好覆盖登录窗与主窗共享的那一份。本应用前端不用 localStorage，代价可以忽略。
    let _ = win.clear_all_browsing_data();

    Ok(removed)
}

pub fn has_session(cookie: &str) -> bool {
    cookie.split(';').any(|kv| {
        let k = kv.split('=').next().unwrap_or("").trim();
        k == "sessionid" || k == "sessionid_ss"
    })
}

/// 轮询登录窗口直到命中 sessionid 或超时。
/// 返回 `Some(cookie)` 表示拿到，`None` 表示超时/用户关闭。
pub async fn wait_for_login(
    app: AppHandle,
    timeout: Duration,
    should_cancel: impl Fn() -> bool,
) -> AppResult<Option<String>> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if std::time::Instant::now() > deadline {
            return Ok(None);
        }
        if should_cancel() {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(1200)).await;

        let Some(win) = app.get_webview_window(LOGIN_LABEL) else {
            // 窗口被用户关了：最后再试一次读 cookie（已拿到就返回）
            return Ok(None);
        };
        if let Ok(cookie) = read_cookie_string(&win) {
            if has_session(&cookie) {
                let _ = win.close();
                return Ok(Some(cookie));
            }
        }
    }
}

/// 关闭登录窗口（用户取消时调用）。
pub fn close_login_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(LOGIN_LABEL) {
        let _ = w.close();
    }
}

/// 登录成功后确保主窗口回到前台。
pub fn focus_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// 显式存活性检查，防止编译器把 `Ordering` 优化掉的同时给调用方一个清晰的语义。
pub fn is_polling(state: &LoginState) -> bool {
    state.polling.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_douyin_root_and_subdomains() {
        assert!(is_douyin_domain("douyin.com"));
        assert!(is_douyin_domain(".douyin.com"));
        assert!(is_douyin_domain(".www.douyin.com"));
        assert!(is_douyin_domain("WWW.DOUYIN.COM"));
        assert!(is_douyin_domain(" .douyin.com "));
    }

    #[test]
    fn matches_iesdouyin_mirror() {
        assert!(is_douyin_domain("iesdouyin.com"));
        assert!(is_douyin_domain(".iesdouyin.com"));
    }

    #[test]
    fn rejects_lookalike_domains() {
        // 结尾相同但根域不同的不能误删
        assert!(!is_douyin_domain("notdouyin.com"));
        assert!(!is_douyin_domain("douyin.com.evil.test"));
        assert!(!is_douyin_domain("douyin.co"));
        assert!(!is_douyin_domain(""));
    }

    /// 登录态相关的 cookie 全部落在 `.douyin.com` 上，必须被过滤器命中。
    /// 这组域名取自 WebView2 实际写盘的 cookie 库，防止过滤规则悄悄失效。
    #[test]
    fn covers_domains_that_carry_login_state() {
        for d in [".douyin.com", "www.douyin.com", ".www.douyin.com"] {
            assert!(is_douyin_domain(d), "{d} 应被判定为抖音域");
        }
        // 这些是图片/静态资源域，与登录态无关，不必删
        for d in ["douyinpic.com", "douyinstatic.com"] {
            assert!(!is_douyin_domain(d), "{d} 不该被删");
        }
    }
}
