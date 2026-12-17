//! 统一网络层模块入口（HTTP 客户端、代理、重定向白名单、响应体限制）。

/// 通用请求超时（ms，与旧 `net-fetch.js` 一致）。
pub const REQUEST_TIMEOUT_MS: u64 = 15_000;
/// 手动重定向最大跳数（与旧实现一致）。
pub const MAX_REDIRECTS: usize = 5;
/// 网络代理模式（与 `src/shared/app-enums.js` 一致）。
pub const PROXY_MODES: &[&str] = &["system", "direct", "manual"];
