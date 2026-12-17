//! 文件系统错误类型与稳定错误码（对齐旧 `shared/error-codes.js` 的分类口径）。

use std::fmt;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// 文件系统错误类别（可序列化给前端/命令层）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FsErrorKind {
    NotFound,
    PermissionDenied,
    AlreadyExists,
    InvalidInput,
    NotSupported,
    CrossDevice,
    Busy,
    PathTooLong,
    Io,
    Canceled,
    Security,
    PartialFailure,
}

impl FsErrorKind {
    /// 映射到旧 IPC 稳定错误码（`E_*`）。
    pub fn code(self) -> &'static str {
        match self {
            FsErrorKind::NotFound => "E_NOT_FOUND",
            FsErrorKind::PermissionDenied => "E_PERMISSION",
            FsErrorKind::AlreadyExists => "E_CONFLICT",
            FsErrorKind::InvalidInput => "E_VALIDATION",
            FsErrorKind::NotSupported => "E_UNSUPPORTED",
            FsErrorKind::CrossDevice => "E_UNSUPPORTED",
            FsErrorKind::Busy => "E_BUSY",
            FsErrorKind::PathTooLong => "E_LIMIT",
            FsErrorKind::Io => "E_IO",
            FsErrorKind::Canceled => "E_CANCELED",
            FsErrorKind::Security => "E_SECURITY",
            FsErrorKind::PartialFailure => "E_IO",
        }
    }
}

/// 结构化文件系统错误（携带操作、路径与操作系统错误码，禁止静默吞错）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsError {
    pub kind: FsErrorKind,
    pub code: String,
    pub operation: String,
    pub path: Option<String>,
    pub message: String,
    pub os_code: Option<i32>,
}

impl FsError {
    pub fn new(
        kind: FsErrorKind,
        operation: impl Into<String>,
        path: Option<&Path>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            code: kind.code().to_string(),
            operation: operation.into(),
            path: path.map(|p| p.to_string_lossy().into_owned()),
            message: message.into(),
            os_code: None,
        }
    }

    pub fn with_os_code(mut self, os_code: Option<i32>) -> Self {
        self.os_code = os_code;
        self
    }

    pub fn canceled(operation: impl Into<String>, path: Option<&Path>) -> Self {
        Self::new(FsErrorKind::Canceled, operation, path, "操作已取消")
    }

    pub fn security(operation: impl Into<String>, path: Option<&Path>, message: &str) -> Self {
        Self::new(FsErrorKind::Security, operation, path, message)
    }

    /// 由 `std::io::Error` 构造，按错误类型与原始错误码分类。
    pub fn from_io(operation: impl Into<String>, path: Option<&Path>, err: &io::Error) -> Self {
        let raw = err.raw_os_error();
        let kind = classify_io_error(err);
        let message = match kind {
            FsErrorKind::NotFound => format!("文件或目录不存在: {}", err),
            FsErrorKind::PermissionDenied => format!("权限不足或访问被拒绝: {}", err),
            FsErrorKind::AlreadyExists => format!("目标已存在: {}", err),
            FsErrorKind::CrossDevice => format!("不支持跨磁盘操作: {}", err),
            FsErrorKind::Busy => format!("文件被占用或资源繁忙: {}", err),
            FsErrorKind::PathTooLong => format!("路径过长: {}", err),
            FsErrorKind::InvalidInput => format!("路径或参数无效: {}", err),
            FsErrorKind::NotSupported => format!("不支持的操作: {}", err),
            FsErrorKind::Canceled => "操作已取消".to_string(),
            _ => format!("文件操作失败: {}", err),
        };
        Self::new(kind, operation, path, message).with_os_code(raw)
    }

    /// 是否为跨卷错误（rename 回退 copy+delete 的判定依据）。
    pub fn is_cross_device(&self) -> bool {
        self.kind == FsErrorKind::CrossDevice
    }
}

/// 底层 IO 错误分类（公开给服务层判断跨卷/冲突等情况）。
pub fn classify_io_error(err: &io::Error) -> FsErrorKind {
    if let Some(code) = err.raw_os_error() {
        // Windows: 32=ERROR_SHARING_VIOLATION, 33=ERROR_LOCK_VIOLATION
        if code == 32 || code == 33 {
            return FsErrorKind::Busy;
        }
        // Windows: 17=ERROR_NOT_SAME_DEVICE；Unix: 18=EXDEV
        if code == 17 || code == 18 {
            return FsErrorKind::CrossDevice;
        }
        // Windows: 206=ERROR_FILENAME_EXCED_RANGE
        if code == 206 {
            return FsErrorKind::PathTooLong;
        }
    }
    match err.kind() {
        io::ErrorKind::NotFound => FsErrorKind::NotFound,
        io::ErrorKind::PermissionDenied => FsErrorKind::PermissionDenied,
        io::ErrorKind::AlreadyExists => FsErrorKind::AlreadyExists,
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => FsErrorKind::InvalidInput,
        io::ErrorKind::Unsupported => FsErrorKind::NotSupported,
        _ => FsErrorKind::Io,
    }
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(
                f,
                "[{}] {}（{}）: {}",
                self.code, self.operation, path, self.message
            ),
            None => write!(f, "[{}] {}: {}", self.code, self.operation, self.message),
        }
    }
}

impl std::error::Error for FsError {}

pub type FsResult<T> = Result<T, FsError>;
