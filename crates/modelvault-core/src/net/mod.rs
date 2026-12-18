//! 统一网络层模块入口（HTTP 客户端、代理、重定向白名单、响应体限制、取消与节流）。

pub mod cancel;
pub mod client;
pub mod error;
pub mod limit;
pub mod proxy;
pub mod redirect;
pub mod throttle;

/// Civitai 在线服务（白名单、API 反查、示例图/视频获取、节流退避）。
pub mod civitai;

pub use cancel::CancelToken;
pub use client::{FetchedResponse, HttpClient, NetworkRuntime, MAX_REDIRECTS, REQUEST_TIMEOUT_MS};
pub use error::{NetError, NetErrorKind};
pub use proxy::{resolve_proxy, ProxyConfig, ProxyMode, PROXY_MODES};
pub use throttle::{parse_retry_after_seconds, sleep_cancellable, RateLimiter};

/// 单行日志净化：控制字符转义，避免渲染层可控 URL/路径伪造日志行
/// （与旧 `sanitizeLogText` 逐码点语义一致，供网络/图片模块复用）。
pub fn sanitize_log_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}
