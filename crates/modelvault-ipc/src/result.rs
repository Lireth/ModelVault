//! IPC 统一返回结构。
//!
//! 保持与旧 Electron 契约一致的响应形状：
//! - 成功：业务响应体本身（不包一层 data）
//! - 业务失败：`{ error, code }`
//! - 用户取消：`{ canceled: true, code }`
//!
//! `ApiResult<T>` 使用 `#[serde(untagged)]`，Tauri command 始终以 resolve 返回，
//! 由前端兼容层按既有方式读取 `res.error` / `res.canceled`。

use serde::Serialize;

/// 稳定错误码（与 `src/shared/error-codes.js` 的 `IPC_ERROR` 一致）。
pub mod codes {
    pub const VALIDATION: &str = "E_VALIDATION";
    pub const INVALID_ID: &str = "E_INVALID_ID";
    pub const NOT_IN_ROOT: &str = "E_NOT_IN_ROOT";
    pub const NOT_FOUND: &str = "E_NOT_FOUND";
    pub const OFFLINE: &str = "E_OFFLINE";
    pub const BUSY: &str = "E_BUSY";
    pub const CONFLICT: &str = "E_CONFLICT";
    pub const LIMIT: &str = "E_LIMIT";
    pub const UNSUPPORTED: &str = "E_UNSUPPORTED";
    pub const PERMISSION: &str = "E_PERMISSION";
    pub const IO: &str = "E_IO";
    pub const NETWORK: &str = "E_NETWORK";
    pub const DISABLED: &str = "E_DISABLED";
    pub const SECURITY: &str = "E_SECURITY";
    pub const CANCELED: &str = "E_CANCELED";
    pub const BUSINESS: &str = "E_BUSINESS";
    pub const INTERNAL: &str = "E_INTERNAL";
    /// 通信层已建立但业务后端尚未迁移（Tauri 过渡期专用；旧 Electron 不产生该码）
    pub const NOT_IMPLEMENTED: &str = "E_NOT_IMPLEMENTED";
}

/// 业务失败响应。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct IpcError {
    pub error: String,
    pub code: String,
}

impl IpcError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            error: message.into(),
            code: code.into(),
        }
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new(codes::VALIDATION, message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(codes::UNSUPPORTED, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(codes::INTERNAL, message)
    }

    pub fn not_implemented(channel: &str, reason: &str) -> Self {
        Self::new(
            codes::NOT_IMPLEMENTED,
            format!("接口 {channel} 已完成通信层映射，业务后端尚未迁移：{reason}"),
        )
    }
}

/// 用户取消响应。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Canceled {
    pub canceled: bool,
    pub code: String,
}

impl Default for Canceled {
    fn default() -> Self {
        Self {
            canceled: true,
            code: codes::CANCELED.to_string(),
        }
    }
}

/// IPC 统一结果。
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ApiResult<T> {
    Ok(T),
    Err(IpcError),
    Canceled(Canceled),
}

impl<T> ApiResult<T> {
    pub fn ok(value: T) -> Self {
        Self::Ok(value)
    }

    pub fn err(error: IpcError) -> Self {
        Self::Err(error)
    }
}
