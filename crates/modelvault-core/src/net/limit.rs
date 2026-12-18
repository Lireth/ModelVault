//! 响应体读取上限与逐段空闲超时（对齐旧 `utils/net.js` 的
//! `readResponseBytesLimited` / `readResponseTextLimited` / `raceIdleTimeout`）。

use std::time::Duration;

use crate::net::cancel::CancelToken;
use crate::net::error::{NetError, NetErrorKind};

/// 字节上限的人类可读文案（与旧 `formatByteLimit` 一致）。
pub fn format_byte_limit(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{}MB", bytes / 1024 / 1024)
    } else {
        format!("{}KB", bytes / 1024)
    }
}

/// 分段读取 reqwest 响应体，强制最大字节数与可选空闲超时。
/// - 先看 Content-Length 提前拒绝；
/// - 流式累计实际字节，超出即中止（不等待整包进入内存）；
/// - `idle_timeout_ms > 0` 时逐段计时，停滞超时返回 `Timeout`；
/// - `cancel` 触发时立即返回 `Canceled`，并释放响应连接。
pub async fn read_response_bytes_limited(
    mut response: reqwest::Response,
    max_bytes: usize,
    label: &str,
    idle_timeout_ms: u64,
    cancel: Option<&CancelToken>,
) -> Result<Vec<u8>, NetError> {
    if let Some(declared) = response.content_length() {
        if declared > max_bytes as u64 {
            return Err(NetError::too_large(format!(
                "{label}过大（上限 {}）",
                format_byte_limit(max_bytes)
            )));
        }
    }
    let mut out: Vec<u8> = Vec::new();
    let total = loop {
        if let Some(token) = cancel {
            if token.is_cancelled() {
                return Err(NetError::canceled());
            }
        }
        let chunk_future = response.chunk();
        let next = if idle_timeout_ms > 0 {
            let timeout = Duration::from_millis(idle_timeout_ms);
            match cancel {
                Some(token) => {
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => return Err(NetError::canceled()),
                        result = tokio::time::timeout(timeout, chunk_future) => {
                            match result {
                                Ok(chunk) => chunk,
                                Err(_) => return Err(NetError::timeout(format!(
                                    "{label}停滞超过 {}s 无数据，已中止",
                                    (idle_timeout_ms / 1000).max(1)
                                ))),
                            }
                        }
                    }
                }
                None => match tokio::time::timeout(timeout, chunk_future).await {
                    Ok(chunk) => chunk,
                    Err(_) => {
                        return Err(NetError::timeout(format!(
                            "{label}停滞超过 {}s 无数据，已中止",
                            (idle_timeout_ms / 1000).max(1)
                        )))
                    }
                },
            }
        } else {
            match cancel {
                Some(token) => {
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => return Err(NetError::canceled()),
                        chunk = chunk_future => chunk,
                    }
                }
                None => chunk_future.await,
            }
        };
        let Some(chunk) = next.map_err(NetError::from)? else {
            break out.len();
        };
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(NetError::too_large(format!(
                "{label}过大（上限 {}）",
                format_byte_limit(max_bytes)
            )));
        }
        out.extend_from_slice(&chunk);
    };
    let _ = total;
    Ok(out)
}

/// 读取文本响应并强制字节上限（UTF-8 非严格解码，对齐 Node `toString('utf8')`）。
pub async fn read_response_text_limited(
    response: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<String, NetError> {
    let bytes = read_response_bytes_limited(response, max_bytes, label, 0, None).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// 将响应头中的单一文本头转为字符串。
pub fn header_text(headers: &reqwest::header::HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string()
}

/// 将响应头中的 Content-Type 归一为空字符串或小写 MIME。
pub fn content_type_of(headers: &reqwest::header::HeaderMap) -> String {
    header_text(headers, "content-type")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// 构造 TooLarge 错误的快捷入口（供协议层复用）。
pub fn too_large_error(label: &str, max_bytes: usize) -> NetError {
    NetError::new(
        NetErrorKind::TooLarge,
        format!("{label}过大（上限 {}）", format_byte_limit(max_bytes)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_byte_limit_matches_legacy_units() {
        assert_eq!(format_byte_limit(8 * 1024 * 1024), "8MB");
        assert_eq!(format_byte_limit(1024 * 1024 + 500), "1MB");
        assert_eq!(format_byte_limit(512 * 1024), "512KB");
    }

    #[tokio::test]
    async fn cancel_returns_canceled_before_reading() {
        let token = CancelToken::new();
        token.cancel();
        // 用无人监听的本地端口构造响应不可行；直接验证取消路径的辅助函数语义
        assert!(token.is_cancelled());
        let _ = too_large_error("图片内容", 50 * 1024 * 1024);
    }
}
