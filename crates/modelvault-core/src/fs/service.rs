//! 统一 Rust FileSystem Service（文件/目录读写、创建、删除、重命名、复制、
//! 移动、目录遍历、属性读取；所有接口统一异步、可取消、错误结构化）。

use std::path::{Path, PathBuf};

use tokio::io::AsyncReadExt;

use crate::paths::{io_path, normalize_path};

use super::atomic_write::{atomic_write_file_async, rename_replacing_async};
use super::copy::{copy_file, copy_file_with_progress, move_file, move_file_with_progress};
use super::error::{classify_io_error, FsError, FsErrorKind, FsResult};
use super::types::{
    CancelFlag, CopyOptions, CopyOutcome, CopyProgress, FileInfo, MoveOptions, MoveOutcome,
    ReadTextResult, RemoveOptions, RenameOptions, WalkOptions, WalkProgress, WalkResult,
    WriteOptions,
};
use super::walk::{walk_dir, walk_dir_with_progress};

/// 统一文件系统服务（无内部状态，可安全跨任务共享/按需构造）。
#[derive(Debug, Clone, Copy, Default)]
pub struct FileSystemService;

impl FileSystemService {
    pub fn new() -> Self {
        Self
    }

    // ---------------- 读取 ----------------

    /// 读取文本文件（UTF-8，非法编码返回 `E_VALIDATION`，不静默替换）。
    pub async fn read_text(&self, path: &Path) -> FsResult<ReadTextResult> {
        let bytes = self.read_bytes(path).await?;
        let size = bytes.len() as u64;
        let content = String::from_utf8(bytes).map_err(|err| {
            FsError::new(
                FsErrorKind::InvalidInput,
                "read_text",
                Some(path),
                format!("文件不是有效的 UTF-8 文本: {err}"),
            )
        })?;
        Ok(ReadTextResult {
            path: path.to_path_buf(),
            content,
            size,
        })
    }

    /// 读取文件全部字节。
    pub async fn read_bytes(&self, path: &Path) -> FsResult<Vec<u8>> {
        let mut file = tokio::fs::File::open(io_path(path))
            .await
            .map_err(|err| FsError::from_io("read_file_open", Some(path), &err))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .await
            .map_err(|err| FsError::from_io("read_file", Some(path), &err))?;
        Ok(bytes)
    }

    // ---------------- 写入 ----------------

    /// 写入字节内容（默认原子写：临时文件 + fsync + rename）。
    pub async fn write_bytes(
        &self,
        path: &Path,
        content: &[u8],
        options: &WriteOptions,
    ) -> FsResult<()> {
        if options.atomic {
            atomic_write_file_async(path, content, options.create_dirs).await
        } else {
            if options.create_dirs {
                if let Some(parent) = normalize_path(path).parent() {
                    if !parent.as_os_str().is_empty() {
                        tokio::fs::create_dir_all(io_path(parent))
                            .await
                            .map_err(|err| FsError::from_io("write_mkdir", Some(path), &err))?;
                    }
                }
            }
            tokio::fs::write(io_path(path), content)
                .await
                .map_err(|err| FsError::from_io("write_file", Some(path), &err))
        }
    }

    /// 写入文本内容（UTF-8）。
    pub async fn write_text(
        &self,
        path: &Path,
        content: &str,
        options: &WriteOptions,
    ) -> FsResult<()> {
        self.write_bytes(path, content.as_bytes(), options).await
    }

    // ---------------- 目录与删除 ----------------

    /// 创建目录（`recursive=true` 等价 mkdir -p，已存在不报错）。
    pub async fn create_dir(&self, path: &Path, recursive: bool) -> FsResult<()> {
        let io = io_path(path);
        if recursive {
            tokio::fs::create_dir_all(&io)
                .await
                .map_err(|err| FsError::from_io("create_dir_all", Some(path), &err))
        } else {
            tokio::fs::create_dir(&io)
                .await
                .map_err(|err| FsError::from_io("create_dir", Some(path), &err))
        }
    }

    /// 删除单个文件（`missing_ok` 显式允许目标不存在时返回成功）。
    pub async fn remove_file(&self, path: &Path, missing_ok: bool) -> FsResult<()> {
        match tokio::fs::remove_file(io_path(path)).await {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && missing_ok => Ok(()),
            Err(err) => Err(FsError::from_io("remove_file", Some(path), &err)),
        }
    }

    /// 删除路径（自动识别文件/目录/链接；目录需显式 recursive）。
    pub async fn remove_path(&self, path: &Path, options: &RemoveOptions) -> FsResult<()> {
        let meta = match tokio::fs::symlink_metadata(io_path(path)).await {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && options.missing_ok => {
                return Ok(())
            }
            Err(err) => return Err(FsError::from_io("remove_stat", Some(path), &err)),
        };
        if meta.file_type().is_symlink() {
            return self.remove_file(path, options.missing_ok).await;
        }
        if meta.is_dir() {
            if !options.recursive {
                return Err(FsError::new(
                    FsErrorKind::InvalidInput,
                    "remove_dir",
                    Some(path),
                    "目标是非空目录：需显式指定 recursive=true 才允许递归删除".to_string(),
                ));
            }
            return match tokio::fs::remove_dir_all(io_path(path)).await {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound && options.missing_ok => {
                    Ok(())
                }
                Err(err) => Err(FsError::from_io("remove_dir_all", Some(path), &err)),
            };
        }
        self.remove_file(path, options.missing_ok).await
    }

    // ---------------- 重命名 / 复制 / 移动 ----------------

    /// 重命名/移动单个路径（文件或目录）；不覆盖模式先查重，冲突返回 `E_CONFLICT`。
    pub async fn rename_path(
        &self,
        src: &Path,
        dst: &Path,
        options: &RenameOptions,
    ) -> FsResult<()> {
        let src_io = io_path(src);
        tokio::fs::symlink_metadata(&src_io)
            .await
            .map_err(|err| FsError::from_io("rename_stat_source", Some(src), &err))?;
        let dst_io = io_path(dst);
        if let Some(parent) = dst_io.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                return Err(FsError::new(
                    FsErrorKind::NotFound,
                    "rename",
                    Some(dst),
                    "目标父目录不存在".to_string(),
                ));
            }
        }
        let dst_exists = tokio::fs::try_exists(&dst_io).await.unwrap_or(false);
        if dst_exists && !options.overwrite {
            return Err(FsError::new(
                FsErrorKind::AlreadyExists,
                "rename",
                Some(dst),
                "目标已存在，已拒绝覆盖".to_string(),
            ));
        }
        if options.overwrite {
            rename_replacing_async(src, dst)
                .await
                .map_err(|err| FsError::from_io("rename", Some(src), &err))
        } else {
            tokio::fs::rename(&src_io, &dst_io)
                .await
                .map_err(|err| FsError::from_io("rename", Some(src), &err))
        }
    }

    /// 复制文件（无进度）。
    pub async fn copy_file(
        &self,
        src: &Path,
        dst: &Path,
        options: &CopyOptions,
    ) -> FsResult<CopyOutcome> {
        copy_file(src, dst, options).await
    }

    /// 复制文件（进度 + 取消）。
    pub async fn copy_file_with_progress<F>(
        &self,
        src: &Path,
        dst: &Path,
        options: &CopyOptions,
        cancel: &CancelFlag,
        on_progress: F,
    ) -> FsResult<CopyOutcome>
    where
        F: FnMut(CopyProgress),
    {
        copy_file_with_progress(src, dst, options, cancel, on_progress).await
    }

    /// 移动文件（无进度）。
    pub async fn move_file(
        &self,
        src: &Path,
        dst: &Path,
        options: &MoveOptions,
    ) -> FsResult<MoveOutcome> {
        move_file(src, dst, options).await
    }

    /// 移动文件（进度 + 取消）。
    pub async fn move_file_with_progress<F>(
        &self,
        src: &Path,
        dst: &Path,
        options: &MoveOptions,
        cancel: &CancelFlag,
        on_progress: F,
    ) -> FsResult<MoveOutcome>
    where
        F: FnMut(CopyProgress),
    {
        move_file_with_progress(src, dst, options, cancel, on_progress).await
    }

    /// 递归复制目录（不跟随符号链接；复用文件分块复制与取消/进度）。
    pub async fn copy_dir_with_progress<F>(
        &self,
        src: &Path,
        dst: &Path,
        options: &CopyOptions,
        cancel: &CancelFlag,
        mut on_progress: F,
    ) -> FsResult<u64>
    where
        F: FnMut(CopyProgress),
    {
        let src_meta = tokio::fs::symlink_metadata(io_path(src))
            .await
            .map_err(|err| FsError::from_io("copy_dir_stat_source", Some(src), &err))?;
        if !src_meta.is_dir() {
            return Err(FsError::new(
                FsErrorKind::InvalidInput,
                "copy_dir",
                Some(src),
                "源路径不是目录".to_string(),
            ));
        }
        if tokio::fs::try_exists(io_path(dst)).await.unwrap_or(false) && !options.overwrite {
            return Err(FsError::new(
                FsErrorKind::AlreadyExists,
                "copy_dir",
                Some(dst),
                "目标目录已存在，已拒绝覆盖".to_string(),
            ));
        }
        tokio::fs::create_dir_all(io_path(dst))
            .await
            .map_err(|err| FsError::from_io("copy_dir_mkdir", Some(dst), &err))?;
        let mut stack: Vec<(PathBuf, PathBuf)> = vec![(src.to_path_buf(), dst.to_path_buf())];
        let mut total_bytes: u64 = 0;
        let mut dirs_scanned = 0usize;
        while let Some((cur_src, cur_dst)) = stack.pop() {
            cancel.check("copy_dir", Some(&cur_src))?;
            dirs_scanned += 1;
            let mut reader = tokio::fs::read_dir(io_path(&cur_src))
                .await
                .map_err(|err| FsError::from_io("copy_dir_read_dir", Some(&cur_src), &err))?;
            while let Some(entry) = reader
                .next_entry()
                .await
                .map_err(|err| FsError::from_io("copy_dir_read_entry", Some(&cur_src), &err))?
            {
                let name = entry.file_name();
                let child_src = cur_src.join(&name);
                let child_dst = cur_dst.join(&name);
                let file_type = entry.file_type().await.map_err(|err| {
                    FsError::from_io("copy_dir_file_type", Some(&child_src), &err)
                })?;
                if file_type.is_symlink() {
                    // 不跟随链接（防目录环与库外逃逸），与旧扫描策略一致
                    continue;
                }
                if file_type.is_dir() {
                    tokio::fs::create_dir_all(io_path(&child_dst))
                        .await
                        .map_err(|err| {
                            FsError::from_io("copy_dir_mkdir", Some(&child_dst), &err)
                        })?;
                    stack.push((child_src, child_dst));
                    let _ = dirs_scanned;
                } else if file_type.is_file() {
                    let outcome = copy_file_with_progress(
                        &child_src,
                        &child_dst,
                        options,
                        cancel,
                        &mut on_progress,
                    )
                    .await?;
                    total_bytes += outcome.bytes;
                }
            }
        }
        Ok(total_bytes)
    }

    /// 复制路径（自动识别文件/目录）。
    pub async fn copy_path<F>(
        &self,
        src: &Path,
        dst: &Path,
        options: &CopyOptions,
        cancel: &CancelFlag,
        on_progress: F,
    ) -> FsResult<u64>
    where
        F: FnMut(CopyProgress),
    {
        let meta = tokio::fs::symlink_metadata(io_path(src))
            .await
            .map_err(|err| FsError::from_io("copy_path_stat", Some(src), &err))?;
        if meta.is_dir() {
            self.copy_dir_with_progress(src, dst, options, cancel, on_progress)
                .await
        } else {
            let outcome = copy_file_with_progress(src, dst, options, cancel, on_progress).await?;
            Ok(outcome.bytes)
        }
    }

    /// 移动路径（自动识别文件/目录；目录跨卷回退“复制后删除源”，源删除失败
    /// 以 warning 显式返回）。
    pub async fn move_path<F>(
        &self,
        src: &Path,
        dst: &Path,
        options: &MoveOptions,
        cancel: &CancelFlag,
        mut on_progress: F,
    ) -> FsResult<MoveOutcome>
    where
        F: FnMut(CopyProgress),
    {
        let meta = tokio::fs::symlink_metadata(io_path(src))
            .await
            .map_err(|err| FsError::from_io("move_path_stat", Some(src), &err))?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return move_file_with_progress(src, dst, options, cancel, on_progress).await;
        }
        let dst_io = io_path(dst);
        if tokio::fs::try_exists(&dst_io).await.unwrap_or(false) && !options.overwrite {
            return Err(FsError::new(
                FsErrorKind::AlreadyExists,
                "move_dir",
                Some(dst),
                "目标已存在，已拒绝覆盖".to_string(),
            ));
        }
        if options.create_dirs {
            if let Some(parent) = dst_io.parent() {
                if !parent.as_os_str().is_empty() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(|err| FsError::from_io("move_dir_mkdir", Some(dst), &err))?;
                }
            }
        }
        match rename_replacing_async(src, dst).await {
            Ok(()) => Ok(MoveOutcome {
                source_removed: true,
                cross_device_fallback: false,
                warning: None,
                bytes: 0,
            }),
            Err(err) if classify_io_error(&err) == FsErrorKind::CrossDevice => {
                let copy_options = CopyOptions {
                    chunk_size: options.chunk_size,
                    overwrite: options.overwrite,
                    create_dirs: false,
                };
                let bytes = self
                    .copy_dir_with_progress(src, dst, &copy_options, cancel, &mut on_progress)
                    .await?;
                match tokio::fs::remove_dir_all(io_path(src)).await {
                    Ok(()) => Ok(MoveOutcome {
                        source_removed: true,
                        cross_device_fallback: true,
                        warning: None,
                        bytes,
                    }),
                    Err(remove_err) => Ok(MoveOutcome {
                        source_removed: false,
                        cross_device_fallback: true,
                        warning: Some(format!(
                            "目录移动已完成但删除源目录失败（源与目标各保留一份）: {remove_err}"
                        )),
                        bytes,
                    }),
                }
            }
            Err(err) => Err(FsError::from_io("move_dir_rename", Some(src), &err)),
        }
    }

    // ---------------- 属性与遍历 ----------------

    /// 读取文件/目录属性（跟随符号链接读取目标属性，同时保留 is_symlink 标记）。
    pub async fn stat(&self, path: &Path) -> FsResult<FileInfo> {
        let link_meta = tokio::fs::symlink_metadata(io_path(path))
            .await
            .map_err(|err| FsError::from_io("stat", Some(path), &err))?;
        let is_symlink = link_meta.file_type().is_symlink();
        if is_symlink {
            let target_meta = tokio::fs::metadata(io_path(path))
                .await
                .map_err(|err| FsError::from_io("stat_target", Some(path), &err))?;
            Ok(FileInfo::from_metadata(path, &target_meta, true))
        } else {
            Ok(FileInfo::from_metadata(path, &link_meta, false))
        }
    }

    /// 路径是否存在（不跟随链接错误；IO 失败返回错误，不吞错）。
    pub async fn exists(&self, path: &Path) -> FsResult<bool> {
        tokio::fs::try_exists(io_path(path))
            .await
            .map_err(|err| FsError::from_io("exists", Some(path), &err))
    }

    /// 遍历目录（无进度回调）。
    pub async fn walk(
        &self,
        root: &Path,
        options: &WalkOptions,
        cancel: &CancelFlag,
    ) -> FsResult<WalkResult> {
        walk_dir(root, options, cancel).await
    }

    /// 遍历目录（进度回调）。
    pub async fn walk_with_progress<F>(
        &self,
        root: &Path,
        options: &WalkOptions,
        cancel: &CancelFlag,
        on_progress: F,
    ) -> FsResult<WalkResult>
    where
        F: FnMut(WalkProgress),
    {
        walk_dir_with_progress(root, options, cancel, on_progress).await
    }
}
