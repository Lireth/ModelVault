//! 请求节流与可取消睡眠（对齐旧 `civitai/throttle.js` 的全局节流语义）。

use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::cancel::CancelToken;
use super::error::NetError;

/// 可取消睡眠；取消时返回 `Canceled`。
pub async fn sleep_cancellable(
    duration: Duration,
    cancel: Option<&CancelToken>,
) -> Result<(), NetError> {
    if duration.is_zero() {
        if cancel.map(|token| token.is_cancelled()).unwrap_or(false) {
            return Err(NetError::canceled());
        }
        return Ok(());
    }
    let sleep = tokio::time::sleep(duration);
    match cancel {
        Some(token) => {
            tokio::select! {
                biased;
                _ = token.cancelled() => Err(NetError::canceled()),
                _ = sleep => Ok(()),
            }
        }
        None => {
            sleep.await;
            Ok(())
        }
    }
}

/// 固定最小间隔的 FIFO 串行节流器：并发调用按预约时间槽依次发起，
/// 保证相邻请求起点间隔不小于 `min_interval`（替代 JS Promise 串行链）。
pub struct RateLimiter {
    min_interval: Mutex<Duration>,
    next_slot: Mutex<Instant>,
}

impl RateLimiter {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval: Mutex::new(min_interval),
            next_slot: Mutex::new(Instant::now()),
        }
    }

    /// 更新最小间隔（测试/配置注入用）。
    pub fn set_interval(&self, interval: Duration) {
        *self
            .min_interval
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = interval;
    }

    pub fn interval(&self) -> Duration {
        *self
            .min_interval
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 预约一个发送槽位并等待到点；可被取消令牌中止。
    pub async fn acquire(&self, cancel: Option<&CancelToken>) -> Result<(), NetError> {
        let interval = self.interval();
        let target = {
            let now = Instant::now();
            let mut next = self
                .next_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let slot = if *next > now { *next } else { now };
            *next = slot + interval;
            slot
        };
        let wait = target.saturating_duration_since(Instant::now());
        sleep_cancellable(wait, cancel).await
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(Duration::ZERO)
    }
}

/// 解析 `Retry-After`（秒，可含小数）；非法返回 None。
pub fn parse_retry_after_seconds(value: &str) -> Option<f64> {
    let parsed = value.trim().parse::<f64>().ok()?;
    if parsed.is_finite() && parsed >= 0.0 {
        Some(parsed)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_parses_seconds_and_rejects_invalid() {
        assert_eq!(parse_retry_after_seconds("60"), Some(60.0));
        assert_eq!(parse_retry_after_seconds("0.05"), Some(0.05));
        assert_eq!(parse_retry_after_seconds("0"), Some(0.0));
        assert_eq!(parse_retry_after_seconds("-1"), None);
        assert_eq!(parse_retry_after_seconds("Wed, 21 Oct 2015"), None);
    }

    #[tokio::test]
    async fn zero_interval_does_not_wait() {
        let limiter = RateLimiter::new(Duration::ZERO);
        let started = Instant::now();
        for _ in 0..20 {
            limiter.acquire(None).await.unwrap();
        }
        assert!(started.elapsed() < Duration::from_millis(200));
    }

    #[tokio::test]
    async fn concurrent_acquires_are_spaced_by_interval() {
        let limiter = std::sync::Arc::new(RateLimiter::new(Duration::from_millis(40)));
        let started = Instant::now();
        let mut handles = Vec::new();
        for _ in 0..4 {
            let limiter = limiter.clone();
            handles.push(tokio::spawn(async move {
                limiter.acquire(None).await.unwrap();
                Instant::now()
            }));
        }
        let mut times = Vec::new();
        for handle in handles {
            times.push(handle.await.unwrap());
        }
        times.sort();
        assert!(times[0].duration_since(started) < Duration::from_millis(50));
        // 第 4 个槽位至少在第 3 个之后 40ms 到点（允许调度抖动）
        assert!(times[3].duration_since(times[0]) >= Duration::from_millis(100));
    }

    #[tokio::test]
    async fn acquire_is_cancellable() {
        let limiter = RateLimiter::new(Duration::from_secs(10));
        limiter.acquire(None).await.unwrap();
        let token = CancelToken::new();
        let cloned = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            cloned.cancel();
        });
        let started = Instant::now();
        let result = limiter.acquire(Some(&token)).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().is_canceled());
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
