//! Civitai API 节流与退避重试（对齐旧 `civitai/throttle.js`）。

use std::sync::Mutex;
use std::time::Duration;

use reqwest::header::HeaderMap;

use crate::net::cancel::CancelToken;
use crate::net::client::{FetchedResponse, HttpClient, REQUEST_TIMEOUT_MS};
use crate::net::error::NetError;
use crate::net::limit::header_text;
use crate::net::throttle::{parse_retry_after_seconds, sleep_cancellable, RateLimiter};

use super::hosts::is_allowed_civitai_api_url;

/// 关闭 Civitai 开关时统一拒绝文案（IPC 与 civimg 代理共用）。
pub const CIVITAI_DISABLED_ERROR: &str = "Civitai 功能已关闭";

/// 相邻 API 请求最小间隔（ms，实测稳定速率）。
pub const CIVITAI_API_MIN_INTERVAL_MS: u64 = 1200;
/// 429 退避重试次数上限。
pub const CIVITAI_429_MAX_RETRIES: u32 = 3;
/// 429 无 Retry-After 头时的兜底等待（秒）。
pub const CIVITAI_429_FALLBACK_WAIT_S: f64 = 60.0;
/// 429 Retry-After 等待上限（秒）。
pub const CIVITAI_429_MAX_WAIT_S: f64 = 90.0;
/// 连接级瞬时网络错误重试次数上限。
pub const CIVITAI_TRANSIENT_MAX_RETRIES: u32 = 1;
/// 瞬时错误重试默认退避间隔（ms）。
pub const CIVITAI_TRANSIENT_RETRY_DELAY_MS: u64 = 500;

/// Civitai API 专用节流器（全局串行限速 + 429/瞬时退避）。
pub struct CivitaiThrottle {
    limiter: RateLimiter,
    transient_retry_delay_ms: Mutex<u64>,
}

impl CivitaiThrottle {
    pub fn new() -> Self {
        Self {
            limiter: RateLimiter::new(Duration::from_millis(CIVITAI_API_MIN_INTERVAL_MS)),
            transient_retry_delay_ms: Mutex::new(CIVITAI_TRANSIENT_RETRY_DELAY_MS),
        }
    }

    /// 调整 API 最小间隔（测试/配置注入；非有限值恢复默认）。
    pub fn set_api_interval_ms(&self, ms: Option<u64>) {
        self.limiter.set_interval(Duration::from_millis(
            ms.unwrap_or(CIVITAI_API_MIN_INTERVAL_MS),
        ));
    }

    /// 注入瞬时错误重试退避时长（测试注入 0 避免真实等待）。
    pub fn set_transient_retry_delay_ms(&self, ms: Option<u64>) {
        *self
            .transient_retry_delay_ms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            ms.unwrap_or(CIVITAI_TRANSIENT_RETRY_DELAY_MS);
    }

    fn transient_delay(&self) -> Duration {
        Duration::from_millis(
            *self
                .transient_retry_delay_ms
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// 发起 Civitai API GET 请求：
    /// - 全局节流严格按间隔排队（等待可取消）；
    /// - 429 按 Retry-After（上限 90s）退避重试，最多 3 次；
    /// - 连接级瞬时错误退避重试 1 次，超时不重试；
    /// - 每次 attempt 独立 15s 头部超时；用户取消即时返回 Canceled。
    pub async fn fetch_api_get(
        &self,
        http: &HttpClient,
        url: &str,
        headers: &HeaderMap,
        cancel: Option<&CancelToken>,
    ) -> Result<FetchedResponse, NetError> {
        self.fetch_api_get_with_allowed(http, url, headers, &is_allowed_civitai_api_url, cancel)
            .await
    }

    /// 可注入白名单的 API GET（测试本地 mock 服务使用；生产入口保持固定白名单）。
    pub async fn fetch_api_get_with_allowed(
        &self,
        http: &HttpClient,
        url: &str,
        headers: &HeaderMap,
        is_allowed: &(dyn Fn(&str) -> bool + Sync),
        cancel: Option<&CancelToken>,
    ) -> Result<FetchedResponse, NetError> {
        let mut transient_retries = 0u32;
        let mut attempt = 0u32;
        loop {
            self.limiter.acquire(cancel).await?;
            if cancel.map(|token| token.is_cancelled()).unwrap_or(false) {
                return Err(NetError::canceled());
            }
            let result = http
                .fetch_get_validated(
                    url,
                    headers,
                    is_allowed,
                    "Civitai 请求",
                    Duration::from_millis(REQUEST_TIMEOUT_MS),
                    cancel,
                )
                .await;
            let response = match result {
                Ok(response) => response,
                Err(err) => {
                    if err.is_canceled()
                        || (err.is_timeout() && cancel.map(|t| t.is_cancelled()).unwrap_or(false))
                    {
                        return Err(NetError::canceled());
                    }
                    if err.is_transient() && transient_retries < CIVITAI_TRANSIENT_MAX_RETRIES {
                        transient_retries += 1;
                        eprintln!(
                            "[ModelVault] Civitai API 连接级失败，{}ms 后重试: {}",
                            self.transient_delay().as_millis(),
                            err
                        );
                        sleep_cancellable(self.transient_delay(), cancel).await?;
                        attempt += 1;
                        continue;
                    }
                    return Err(err);
                }
            };
            let status = response.response.status().as_u16();
            if status == 429 && attempt < CIVITAI_429_MAX_RETRIES {
                let retry_after = header_text(response.response.headers(), "retry-after");
                let wait_sec = parse_retry_after_seconds(&retry_after)
                    .map(|secs| secs.min(CIVITAI_429_MAX_WAIT_S))
                    .unwrap_or(CIVITAI_429_FALLBACK_WAIT_S);
                eprintln!(
                    "[ModelVault] Civitai API 限流（429），{}s 后重试（第 {}/{} 次）",
                    wait_sec,
                    attempt + 1,
                    CIVITAI_429_MAX_RETRIES
                );
                // 丢弃当前响应（释放连接）后等待重试
                drop(response);
                sleep_cancellable(Duration::from_secs_f64(wait_sec), cancel).await?;
                attempt += 1;
                continue;
            }
            return Ok(response);
        }
    }
}

impl Default for CivitaiThrottle {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_legacy_contract() {
        assert_eq!(CIVITAI_API_MIN_INTERVAL_MS, 1200);
        assert_eq!(CIVITAI_429_MAX_RETRIES, 3);
        assert_eq!(CIVITAI_429_FALLBACK_WAIT_S, 60.0);
        assert_eq!(CIVITAI_429_MAX_WAIT_S, 90.0);
        assert_eq!(CIVITAI_TRANSIENT_MAX_RETRIES, 1);
        assert_eq!(CIVITAI_DISABLED_ERROR, "Civitai 功能已关闭");
    }

    #[test]
    fn injectable_intervals_clamp_to_defaults() {
        let throttle = CivitaiThrottle::new();
        throttle.set_api_interval_ms(Some(0));
        assert_eq!(throttle.limiter.interval(), Duration::ZERO);
        throttle.set_api_interval_ms(None);
        assert_eq!(
            throttle.limiter.interval(),
            Duration::from_millis(CIVITAI_API_MIN_INTERVAL_MS)
        );
        throttle.set_transient_retry_delay_ms(Some(0));
        assert_eq!(throttle.transient_delay(), Duration::ZERO);
        throttle.set_transient_retry_delay_ms(None);
        assert_eq!(
            throttle.transient_delay(),
            Duration::from_millis(CIVITAI_TRANSIENT_RETRY_DELAY_MS)
        );
    }
}
