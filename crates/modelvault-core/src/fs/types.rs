//! 文件系统服务的数据类型：取消令牌、操作结果、文件属性、遍历/进度类型。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::error::{FsError, FsResult};
use super::filter::extension_lower;

/// 协作式取消令牌（克隆共享同一状态，对应旧 `AbortSignal` 的取消语义）。
#[derive(Debug, Clone, Default)]
pub struct CancelFlag {
    inner: Arc<AtomicBool>,
}

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }

    /// 发出取消信号。
    pub fn cancel(&self) {
        self.inner.store(true, Ordering::SeqCst);
    }

    /// 是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.inner.load(Ordering::SeqCst)
    }

    /// 检查取消状态，已取消时返回 `E_CANCELED` 错误。
    pub fn check(&self, operation: &str, path: Option<&std::path::Path>) -> FsResult<()> {
        if self.is_cancelled() {
            Err(FsError::canceled(operation, path))
        } else {
            Ok(())
        }
    }
}

/// 写入选项（对齐旧 `atomicWriteFile` 的 `createDirs` 语义）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteOptions {
    /// 是否使用临时文件 + fsync + rename 原子写入（默认 true）。
    pub atomic: bool,
    /// 是否自动创建目标父目录（默认 true；离线库场景调用方可传 false）。
    pub create_dirs: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            atomic: true,
            create_dirs: true,
        }
    }
}

/// 复制选项。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyOptions {
    /// 分块大小（字节），默认 4MB（与旧导入分块复制常量一致）。
    pub chunk_size: usize,
    /// 目标存在时是否覆盖；默认 false（保持旧导入 `wx` / COPYFILE_EXCL 语义）。
    pub overwrite: bool,
    /// 是否自动创建目标父目录；默认 false。
    pub create_dirs: bool,
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            chunk_size: 4 * 1024 * 1024,
            overwrite: false,
            create_dirs: false,
        }
    }
}

/// 移动选项。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveOptions {
    pub overwrite: bool,
    pub chunk_size: usize,
    pub create_dirs: bool,
}

impl Default for MoveOptions {
    fn default() -> Self {
        Self {
            overwrite: false,
            chunk_size: 4 * 1024 * 1024,
            create_dirs: false,
        }
    }
}

/// 删除选项（`missing_ok` 仅用于显式允许缺失的清理场景，默认 false 不静默忽略）。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveOptions {
    pub recursive: bool,
    pub missing_ok: bool,
}

/// 重命名选项。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameOptions {
    /// 目标已存在时是否覆盖；默认 false。
    pub overwrite: bool,
}

/// 复制进度（字节级）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyProgress {
    pub bytes_copied: u64,
    pub total_bytes: u64,
    pub chunk_bytes: u64,
}

/// 复制结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyOutcome {
    pub bytes: u64,
    pub overwritten: bool,
}

/// 移动结果：若复制/硬链接成功但源删除失败，以 warning 显式返回，不静默忽略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveOutcome {
    pub source_removed: bool,
    pub cross_device_fallback: bool,
    pub warning: Option<String>,
    pub bytes: u64,
}

/// 文件/目录属性（前端可读）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub path: PathBuf,
    pub name: String,
    pub is_file: bool,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub readonly: bool,
    pub modified_ms: Option<u64>,
    pub created_ms: Option<u64>,
    /// 小写扩展名（含点，无扩展名为空串）。
    pub extension: String,
}

impl FileInfo {
    /// 由标准库 `Metadata` 构造文件属性（不跟随符号链接的元数据由调用方保证）。
    pub fn from_metadata(path: &Path, meta: &std::fs::Metadata, is_symlink: bool) -> Self {
        let file_type = meta.file_type();
        Self {
            path: path.to_path_buf(),
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            is_file: file_type.is_file(),
            is_dir: file_type.is_dir(),
            is_symlink: is_symlink || file_type.is_symlink(),
            size: meta.len(),
            readonly: meta.permissions().readonly(),
            modified_ms: meta.modified().ok().and_then(system_time_to_ms),
            created_ms: meta.created().ok().and_then(system_time_to_ms),
            extension: extension_lower(path),
        }
    }
}

fn system_time_to_ms(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

/// 目录遍历选项（对齐旧 scanner 的排除/深度/扩展名语义）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalkOptions {
    /// 最大递归深度（根目录为 0，默认 8，与 `MAX_SCAN_DEPTH` 一致）。
    pub max_depth: usize,
    /// 用户排除目录名（按名称大小写不敏感匹配）。
    pub exclude_dirs: Vec<String>,
    /// 扩展名过滤（如 `[".safetensors", ".ckpt"]`）；空表示不过滤。
    pub extensions: Vec<String>,
    /// 是否包含隐藏项/`put_*` 临时项（默认 false，与 scanner 一致）。
    pub include_hidden: bool,
    /// 是否跟随符号链接/junction（默认 false；模型库安全策略不跟随）。
    pub follow_symlinks: bool,
    /// 目录读取并发上限（默认 8，clamp 1..=64）。
    pub concurrency: usize,
}

impl Default for WalkOptions {
    fn default() -> Self {
        Self {
            max_depth: 8,
            exclude_dirs: Vec::new(),
            extensions: Vec::new(),
            include_hidden: false,
            follow_symlinks: false,
            concurrency: 8,
        }
    }
}

/// 遍历过程中的目录读取错误（不中断其余目录）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalkError {
    pub dir: PathBuf,
    pub message: String,
    pub code: String,
}

/// 目录遍历进度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalkProgress {
    pub dirs_scanned: usize,
    pub files_found: usize,
    pub current_dir: PathBuf,
}

/// 目录遍历结果。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalkResult {
    pub root: PathBuf,
    pub files: Vec<FileInfo>,
    pub directories: Vec<FileInfo>,
    pub errors: Vec<WalkError>,
    pub directories_scanned: usize,
    pub total_bytes: u64,
}

/// 读取文本结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadTextResult {
    pub path: PathBuf,
    pub content: String,
    pub size: u64,
}
