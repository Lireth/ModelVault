//! 统一文件系统服务层（ModelVault FS Service）。
//!
//! 模块划分：
//! - `error`        结构化错误与稳定错误码（PermissionDenied/NotFound/Conflict/...）
//! - `types`        取消令牌、选项、文件属性、进度与遍历结果
//! - `filter`       扩展名识别、隐藏项/内置排除目录/用户排除规则
//! - `atomic_write` 原子写入与 rename 退避重试（对齐旧 atomic-write.js）
//! - `copy`         大文件分块复制/移动（进度、取消、不覆盖、跨卷回退）
//! - `walk`         有界并发目录遍历（错误隔离、进度、取消）
//! - `service`      `FileSystemService` 统一 facade
//! - `utils`        损坏文件备份与滚动清理（对齐旧 utils/fs.js）

pub mod atomic_write;
pub mod copy;
pub mod error;
pub mod filter;
pub mod service;
pub mod types;
pub mod utils;
pub mod walk;

pub use atomic_write::{
    atomic_write_file, atomic_write_file_async, atomic_write_file_with_options,
    rename_replacing_async, rename_replacing_sync,
};
pub use error::{FsError, FsErrorKind, FsResult};
pub use service::FileSystemService;
pub use types::{
    CancelFlag, CopyOptions, CopyOutcome, CopyProgress, FileInfo, MoveOptions, MoveOutcome,
    ReadTextResult, RemoveOptions, RenameOptions, WalkError, WalkOptions, WalkProgress, WalkResult,
    WriteOptions,
};
