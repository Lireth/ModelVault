//! 可等待的取消令牌（支持节流等待、退避睡眠、请求发送与响应体读取中即时取消）。

use std::sync::Arc;

use tokio::sync::watch;

/// 克隆安全的取消令牌。
#[derive(Clone)]
pub struct CancelToken {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
}

impl CancelToken {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            tx: Arc::new(tx),
            rx,
        }
    }

    /// 触发取消（幂等）。
    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }

    /// 是否已取消。
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    /// 等待取消完成；已取消时立即返回。
    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let mut rx = self.rx.clone();
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn cancel_is_observable_and_idempotent() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        let cloned = token.clone();
        let handle = tokio::spawn(async move {
            cloned.cancelled().await;
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        token.cancel();
        token.cancel();
        assert!(token.is_cancelled());
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("cancelled should resolve")
            .expect("task joins");
    }

    #[tokio::test]
    async fn already_cancelled_resolves_immediately() {
        let token = CancelToken::new();
        token.cancel();
        tokio::time::timeout(Duration::from_millis(50), token.cancelled())
            .await
            .expect("immediate cancelled");
    }
}
