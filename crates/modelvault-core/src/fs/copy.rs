//! 大文件分块复制与移动（进度 / 取消 / 不覆盖 / 跨卷回退）。
//!
//! 语义与旧实现对齐：
//! - 不覆盖模式（默认）使用独占创建（`create_new`，等价 Node `wx` /
//!   COPYFILE_EXCL），目标已存在返回 `E_CONFLICT`，取消/失败时删除本次创建的
//!   半成品目标，绝不覆盖规划后被外部创建的文件；
//! - 覆盖模式先写同目录临时文件，成功后 rename 替换，取消/失败不破坏原目标；
//! - 移动（不覆盖）优先硬链接 + 删除源（同卷瞬时且天然排他），硬链接不可用
//!   或跨卷时回退“独占复制 + 删除源”，源删除失败以 `warning` 显式返回。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::paths::io_path;

use super::atomic_write::rename_replacing_async;
use super::error::{classify_io_error, FsError, FsErrorKind, FsResult};
use super::types::{CancelFlag, CopyOptions, CopyOutcome, CopyProgress, MoveOptions, MoveOutcome};

static COPY_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_tmp_id() -> u64 {
    COPY_TMP_SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

fn copy_tmp_path(dst: &Path) -> PathBuf {
    let mut os = dst.as_os_str().to_os_string();
    os.push(format!(".{}.{}.tmp", std::process::id(), next_tmp_id()));
    PathBuf::from(os)
}

fn map_create_err(err: &std::io::Error, dst: &Path) -> FsError {
    if classify_io_error(err) == FsErrorKind::AlreadyExists {
        FsError::new(
            FsErrorKind::AlreadyExists,
            "copy_file",
            Some(dst),
            "目标已存在，已拒绝覆盖".to_string(),
        )
        .with_os_code(err.raw_os_error())
    } else {
        FsError::from_io("copy_file_create", Some(dst), err)
    }
}

async fn copy_chunks<F>(
    src: &Path,
    dst: &Path,
    mut source: tokio::fs::File,
    mut target: tokio::fs::File,
    total_bytes: u64,
    chunk_size: usize,
    cancel: &CancelFlag,
    on_progress: &mut F,
) -> FsResult<u64>
where
    F: FnMut(CopyProgress),
{
    let mut buffer = vec![0u8; chunk_size];
    let mut copied: u64 = 0;
    loop {
        cancel.check("copy_file", Some(dst))?;
        let read = source
            .read(&mut buffer)
            .await
            .map_err(|err| FsError::from_io("copy_file_read", Some(src), &err))?;
        if read == 0 {
            break;
        }
        cancel.check("copy_file", Some(dst))?;
        target
            .write_all(&buffer[..read])
            .await
            .map_err(|err| FsError::from_io("copy_file_write", Some(dst), &err))?;
        copied += read as u64;
        on_progress(CopyProgress {
            bytes_copied: copied,
            total_bytes,
            chunk_bytes: read as u64,
        });
    }
    target
        .flush()
        .await
        .map_err(|err| FsError::from_io("copy_file_flush", Some(dst), &err))?;
    Ok(copied)
}

/// 分块复制文件，支持进度与取消。
pub async fn copy_file_with_progress<F>(
    src: &Path,
    dst: &Path,
    options: &CopyOptions,
    cancel: &CancelFlag,
    mut on_progress: F,
) -> FsResult<CopyOutcome>
where
    F: FnMut(CopyProgress),
{
    let src_io = io_path(src);
    let dst_io = io_path(dst);
    let src_meta = tokio::fs::metadata(&src_io)
        .await
        .map_err(|err| FsError::from_io("copy_file_stat_source", Some(src), &err))?;
    if !src_meta.is_file() {
        return Err(FsError::new(
            FsErrorKind::InvalidInput,
            "copy_file",
            Some(src),
            "源路径不是普通文件".to_string(),
        ));
    }
    if options.create_dirs {
        if let Some(parent) = dst_io.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|err| FsError::from_io("copy_file_mkdir", Some(dst), &err))?;
            }
        }
    }
    let chunk_size = options.chunk_size.clamp(1, 64 * 1024 * 1024);
    let total_bytes = src_meta.len();

    if options.overwrite {
        copy_file_replace(
            src,
            dst,
            &src_io,
            &dst_io,
            total_bytes,
            chunk_size,
            cancel,
            &mut on_progress,
        )
        .await
    } else {
        copy_file_exclusive(
            src,
            dst,
            &src_io,
            &dst_io,
            total_bytes,
            chunk_size,
            cancel,
            &mut on_progress,
        )
        .await
    }
}

async fn copy_file_exclusive<F>(
    src: &Path,
    dst: &Path,
    src_io: &Path,
    dst_io: &Path,
    total_bytes: u64,
    chunk_size: usize,
    cancel: &CancelFlag,
    on_progress: &mut F,
) -> FsResult<CopyOutcome>
where
    F: FnMut(CopyProgress),
{
    let source = tokio::fs::File::open(src_io)
        .await
        .map_err(|err| FsError::from_io("copy_file_open_source", Some(src), &err))?;
    let target = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst_io)
        .await
        .map_err(|err| map_create_err(&err, dst))?;
    match copy_chunks(
        src,
        dst,
        source,
        target,
        total_bytes,
        chunk_size,
        cancel,
        on_progress,
    )
    .await
    {
        Ok(bytes) => Ok(CopyOutcome {
            bytes,
            overwritten: false,
        }),
        Err(err) => {
            // 仅清理本次由 create_new 成功创建的目标（绝不删除已存在的他人文件）
            let _ = tokio::fs::remove_file(dst_io).await;
            Err(err)
        }
    }
}

async fn copy_file_replace<F>(
    src: &Path,
    dst: &Path,
    src_io: &Path,
    _dst_io: &Path,
    total_bytes: u64,
    chunk_size: usize,
    cancel: &CancelFlag,
    on_progress: &mut F,
) -> FsResult<CopyOutcome>
where
    F: FnMut(CopyProgress),
{
    let source = tokio::fs::File::open(src_io)
        .await
        .map_err(|err| FsError::from_io("copy_file_open_source", Some(src), &err))?;
    let tmp = copy_tmp_path(dst);
    let tmp_io = io_path(&tmp);
    let target = match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_io)
        .await
    {
        Ok(file) => file,
        Err(err) => return Err(FsError::from_io("copy_file_create_tmp", Some(dst), &err)),
    };
    let copy_result = copy_chunks(
        src,
        dst,
        source,
        target,
        total_bytes,
        chunk_size,
        cancel,
        on_progress,
    )
    .await;
    match copy_result {
        Ok(bytes) => match rename_replacing_async(&tmp, dst).await {
            Ok(()) => Ok(CopyOutcome {
                bytes,
                overwritten: true,
            }),
            Err(err) => {
                let _ = tokio::fs::remove_file(&tmp_io).await;
                Err(FsError::from_io("copy_file_commit", Some(dst), &err))
            }
        },
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp_io).await;
            Err(err)
        }
    }
}

/// 复制文件（无进度回调便捷入口）。
pub async fn copy_file(src: &Path, dst: &Path, options: &CopyOptions) -> FsResult<CopyOutcome> {
    let cancel = CancelFlag::new();
    copy_file_with_progress(src, dst, options, &cancel, |_| {}).await
}

/// 移动文件（支持进度/取消/跨卷回退）。
pub async fn move_file_with_progress<F>(
    src: &Path,
    dst: &Path,
    options: &MoveOptions,
    cancel: &CancelFlag,
    mut on_progress: F,
) -> FsResult<MoveOutcome>
where
    F: FnMut(CopyProgress),
{
    let src_io = io_path(src);
    let dst_io = io_path(dst);
    let src_meta = tokio::fs::metadata(&src_io)
        .await
        .map_err(|err| FsError::from_io("move_file_stat_source", Some(src), &err))?;
    if !src_meta.is_file() {
        return Err(FsError::new(
            FsErrorKind::InvalidInput,
            "move_file",
            Some(src),
            "源路径不是普通文件".to_string(),
        ));
    }
    if options.create_dirs {
        if let Some(parent) = dst_io.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|err| FsError::from_io("move_file_mkdir", Some(dst), &err))?;
            }
        }
    }
    let total_bytes = src_meta.len();
    cancel.check("move_file", Some(src))?;

    if !options.overwrite {
        if tokio::fs::try_exists(&dst_io).await.unwrap_or(false) {
            return Err(FsError::new(
                FsErrorKind::AlreadyExists,
                "move_file",
                Some(dst),
                "目标已存在，已拒绝覆盖".to_string(),
            ));
        }
        // 与旧 files-import 一致：硬链接优先（同卷、天然排他）；EEXIST 直接失败，
        // 其余错误回退独占复制 + 删除源
        match tokio::fs::hard_link(&src_io, &dst_io).await {
            Ok(()) => {
                on_progress(CopyProgress {
                    bytes_copied: total_bytes,
                    total_bytes,
                    chunk_bytes: total_bytes,
                });
                let outcome = remove_source_after_move(src, total_bytes).await;
                return Ok(outcome);
            }
            Err(err) if classify_io_error(&err) == FsErrorKind::AlreadyExists => {
                return Err(map_create_err(&err, dst));
            }
            Err(_) => {}
        }
        let copy_options = CopyOptions {
            chunk_size: options.chunk_size,
            overwrite: false,
            create_dirs: false,
        };
        let copy_outcome =
            copy_file_with_progress(src, dst, &copy_options, cancel, &mut on_progress).await?;
        let mut outcome = remove_source_after_move(src, copy_outcome.bytes).await;
        outcome.cross_device_fallback = true;
        return Ok(outcome);
    }

    // 覆盖模式：rename 失败且为跨卷时回退“覆盖复制 + 删除源”
    match rename_replacing_async(src, dst).await {
        Ok(()) => {
            on_progress(CopyProgress {
                bytes_copied: total_bytes,
                total_bytes,
                chunk_bytes: total_bytes,
            });
            Ok(MoveOutcome {
                source_removed: true,
                cross_device_fallback: false,
                warning: None,
                bytes: total_bytes,
            })
        }
        Err(err) => {
            let kind = classify_io_error(&err);
            if kind != FsErrorKind::CrossDevice {
                return Err(FsError::from_io("move_file_rename", Some(src), &err));
            }
            let copy_options = CopyOptions {
                chunk_size: options.chunk_size,
                overwrite: true,
                create_dirs: false,
            };
            let copy_outcome =
                copy_file_with_progress(src, dst, &copy_options, cancel, &mut on_progress).await?;
            let mut outcome = remove_source_after_move(src, copy_outcome.bytes).await;
            outcome.cross_device_fallback = true;
            Ok(outcome)
        }
    }
}

async fn remove_source_after_move(src: &Path, bytes: u64) -> MoveOutcome {
    let src_io = io_path(src);
    match tokio::fs::remove_file(&src_io).await {
        Ok(()) => MoveOutcome {
            source_removed: true,
            cross_device_fallback: false,
            warning: None,
            bytes,
        },
        Err(err) => MoveOutcome {
            source_removed: false,
            cross_device_fallback: false,
            warning: Some(format!(
                "移动已完成但删除源文件失败（源与目标各保留一份）: {err}"
            )),
            bytes,
        },
    }
}

/// 移动文件（无进度回调便捷入口）。
pub async fn move_file(src: &Path, dst: &Path, options: &MoveOptions) -> FsResult<MoveOutcome> {
    let cancel = CancelFlag::new();
    move_file_with_progress(src, dst, options, &cancel, |_| {}).await
}
