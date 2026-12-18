//! 网络错误分类（对齐旧 `net-fetch.js` / `utils/net.js` 的错误语义）。

use std::fmt;

/// 网络层错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetErrorKind {
    /// URL 非法或协议不被允许。
    InvalidUrl,
    /// 安全策略拒绝（白名单/重定向越界）。
    Policy,
    /// 重定向次数过多或 Location 缺失。
    Redirect,
    /// 请求/响应头/响应体读取超时。
    Timeout,
    /// 调用方主动取消。
    Canceled,
    /// 连接级瞬时错误（可安全重试）。
    Transient,
    /// 响应体超过大小上限。
    TooLarge,
    /// HTTP 非成功状态（由上层按业务语义处理，不自动重试）。
    HttpStatus,
    /// 本地 IO / 解码等其他错误。
    Io,
}

/// 结构化网络错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetError {
    pub kind: NetErrorKind,
    pub message: String,
}

impl NetError {
    pub fn new(kind: NetErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn policy(message: impl Into<String>) -> Self {
        Self::new(NetErrorKind::Policy, message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(NetErrorKind::Timeout, message)
    }

    pub fn canceled() -> Self {
        Self::new(NetErrorKind::Canceled, "操作已取消")
    }

    pub fn too_large(message: impl Into<String>) -> Self {
        Self::new(NetErrorKind::TooLarge, message)
    }

    /// 是否为连接级瞬时错误（可安全重试，不含超时与 4xx/5xx）。
    pub fn is_transient(&self) -> bool {
        self.kind == NetErrorKind::Transient
    }

    pub fn is_canceled(&self) -> bool {
        self.kind == NetErrorKind::Canceled
    }

    pub fn is_timeout(&self) -> bool {
        self.kind == NetErrorKind::Timeout
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NetError {}

/// 与参数/业务错误同一转换口径（用于 core 其他模块复用）。
impl From<reqwest::Error> for NetError {
    fn from(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            return NetError::timeout("请求超时");
        }
        // 连接建立/重置类错误视为瞬时错误；请求构建/解码/其他错误不自动重试
        if err.is_connect() {
            return NetError::new(NetErrorKind::Transient, format!("网络连接失败: {err}"));
        }
        let mut text = err.to_string();
        let mut source: Option<&(dyn std::error::Error + 'static)> =
            std::error::Error::source(&err);
        while let Some(cause) = source {
            text.push(' ');
            text.push_str(&cause.to_string());
            source = cause.source();
        }
        if let Some(mark) = transient_marker_in(&text) {
            return NetError::new(
                NetErrorKind::Transient,
                format!("网络连接失败（{mark}）: {err}"),
            );
        }
        NetError::new(NetErrorKind::Io, format!("网络请求失败: {err}"))
    }
}

/// 旧 `isTransientNetworkError` 的连接级错误特征集合（不含超时）。
pub const TRANSIENT_NET_MARKS: &[&str] = &[
    "ECONNRESET",
    "ECONNREFUSED",
    "ECONNABORTED",
    "EPIPE",
    "ENOTFOUND",
    "EAI_AGAIN",
    "ETIMEDOUT",
    "EHOSTUNREACH",
    "ENETUNREACH",
    "ERR_CONNECTION_RESET",
    "ERR_CONNECTION_REFUSED",
    "ERR_CONNECTION_CLOSED",
    "ERR_NAME_NOT_RESOLVED",
    "ERR_TIMED_OUT",
    "ERR_NETWORK_CHANGED",
    "ERR_ADDRESS_UNREACHABLE",
];

/// 在错误文本链中查找瞬时错误特征。
pub fn transient_marker_in(text: &str) -> Option<&'static str> {
    TRANSIENT_NET_MARKS
        .iter()
        .copied()
        .find(|mark| text.contains(mark))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_kind_is_not_timeout() {
        let transient = NetError::new(NetErrorKind::Transient, "ERR_CONNECTION_RESET");
        assert!(transient.is_transient());
        assert!(!transient.is_timeout());
        assert!(!transient.is_canceled());

        let timeout = NetError::timeout("超时");
        assert!(timeout.is_timeout());
        assert!(!timeout.is_transient());
    }

    #[test]
    fn detects_transient_markers() {
        assert_eq!(
            transient_marker_in("connect ECONNRESET"),
            Some("ECONNRESET")
        );
        assert!(transient_marker_in("HTTP 500 Internal Server Error").is_none());
        assert!(transient_marker_in("解码失败").is_none());
    }
}
