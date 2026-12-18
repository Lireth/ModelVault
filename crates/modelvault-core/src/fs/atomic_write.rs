//! 原子写入（对应旧 `src/main/services/atomic-write.js`）：
//! 临时文件 → 写入 → fsync → 带退避重试的 rename 覆盖。
//!
//! 语义保持一致：
//! - 临时名 `${file}.${pid}.${seq}.tmp`（并发写互不截断）；
//! - `create_dirs=false` 时要求父目录已存在（避免离线库被重建目录树）；
//! - rename 遇到 Windows 占用/替换竞争（EPERM/EEXIST/EBUSY/EACCES）按
//!   25→50→100→200ms 线性指数退避重试，最多 5 次；
//! - 失败清理临时文件（失败时短暂退避再试一次）。

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crate::paths::io_path;

use super::error::{FsError, FsErrorKind, FsResult};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const RENAME_MAX_ATTEMPTS: usize = 5;

fn next_seq() -> u64 {
    TMP_SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

fn tmp_path_for(file: &Path) -> PathBuf {
    let os = file.as_os_str();
    let mut out = os.to_os_string();
    out.push(format!(".{}.{}.tmp", std::process::id(), next_seq()));
    PathBuf::from(out)
}

fn is_retriable_rename_error(err: &io::Error) -> bool {
    if let Some(code) = err.raw_os_error() {
        // Windows: 5=ACCESS_DENIED, 32=SHARING_VIOLATION, 33=LOCK_VIOLATION, 183=ALREADY_EXISTS
        if matches!(code, 5 | 32 | 33 | 183) {
            return true;
        }
    }
    matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::AlreadyExists
    )
}

/// 重命名覆盖目标文件，带 Windows 并发替换竞争退避重试（同步路径）。
pub fn rename_replacing_sync(tmp: &Path, file: &Path) -> io::Result<()> {
    let tmp_io = io_path(tmp);
    let file_io = io_path(file);
    for attempt in 1..=RENAME_MAX_ATTEMPTS {
        match fs::rename(&tmp_io, &file_io) {
            Ok(()) => return Ok(()),
            Err(err) => {
                if !is_retriable_rename_error(&err) || attempt == RENAME_MAX_ATTEMPTS {
                    return Err(err);
                }
                let delay_ms = 25u64 << (attempt - 1); // 25, 50, 100, 200
                thread::sleep(Duration::from_millis(delay_ms));
            }
        }
    }
    unreachable!("rename_replacing_sync loop always returns")
}

/// 重命名覆盖目标文件（异步路径，退避等待不阻塞运行时线程）。
pub async fn rename_replacing_async(tmp: &Path, file: &Path) -> io::Result<()> {
    let tmp_io = io_path(tmp);
    let file_io = io_path(file);
    for attempt in 1..=RENAME_MAX_ATTEMPTS {
        match tokio::fs::rename(&tmp_io, &file_io).await {
            Ok(()) => return Ok(()),
            Err(err) => {
                if !is_retriable_rename_error(&err) || attempt == RENAME_MAX_ATTEMPTS {
                    return Err(err);
                }
                let delay_ms = 25u64 << (attempt - 1);
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
        }
    }
    unreachable!("rename_replacing_async loop always returns")
}

/// 原子写入文本/字节（同步基础实现，默认 create_dirs=true）。
pub fn atomic_write_file_with_options(
    path: &Path,
    content: &[u8],
    create_dirs: bool,
) -> FsResult<()> {
    let target = io_path(path);
    if create_dirs {
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|err| FsError::from_io("create_dir_all", Some(path), &err))?;
            }
        }
    }
    let tmp = tmp_path_for(path);
    let tmp_io = io_path(&tmp);
    let result = (|| -> FsResult<()> {
        let mut file = fs::File::create(&tmp_io)
            .map_err(|err| FsError::from_io("atomic_write_create_tmp", Some(path), &err))?;
        file.write_all(content)
            .map_err(|err| FsError::from_io("atomic_write_write", Some(path), &err))?;
        file.sync_all()
            .map_err(|err| FsError::from_io("atomic_write_fsync", Some(path), &err))?;
        drop(file);
        rename_replacing_sync(&tmp, path)
            .map_err(|err| FsError::from_io("atomic_write_rename", Some(path), &err))?;
        Ok(())
    })();

    if result.is_err() {
        if fs::remove_file(&tmp_io).is_err() {
            thread::sleep(Duration::from_millis(50));
            let _ = fs::remove_file(&tmp_io);
        }
    }
    result
}

/// 原子写入（同步，默认 create_dirs=true）。
pub fn atomic_write_file(path: &Path, content: &[u8]) -> FsResult<()> {
    atomic_write_file_with_options(path, content, true)
}

/// 原子写入（异步，供 FileSystemService 使用）。
pub async fn atomic_write_file_async(
    path: &Path,
    content: &[u8],
    create_dirs: bool,
) -> FsResult<()> {
    use tokio::io::AsyncWriteExt;

    let target = io_path(path);
    if create_dirs {
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|err| FsError::from_io("create_dir_all", Some(path), &err))?;
            }
        }
    }
    let tmp = tmp_path_for(path);
    let tmp_io = io_path(&tmp);
    let result = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_io)
            .await
            .map_err(|err| FsError::from_io("atomic_write_create_tmp", Some(path), &err))?;
        file.write_all(content)
            .await
            .map_err(|err| FsError::from_io("atomic_write_write", Some(path), &err))?;
        file.sync_all()
            .await
            .map_err(|err| FsError::from_io("atomic_write_fsync", Some(path), &err))?;
        drop(file);
        rename_replacing_async(&tmp, path)
            .await
            .map_err(|err| FsError::from_io("atomic_write_rename", Some(path), &err))?;
        Ok(())
    }
    .await;

    if result.is_err() {
        if tokio::fs::remove_file(&tmp_io).await.is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = tokio::fs::remove_file(&tmp_io).await;
        }
    }
    result
}

/// 将底层 IO 错误统一映射（供服务层复用）。
pub fn io_error_kind(err: &io::Error) -> FsErrorKind {
    super::error::classify_io_error(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "modelvault-atomic-{tag}-{}-{}",
            std::process::id(),
            next_seq()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_and_replaces_atomically() {
        let dir = temp_dir("replace");
        let target = dir.join("settings.json");
        atomic_write_file(&target, b"{\"a\":1}").expect("first write");
        assert_eq!(fs::read(&target).unwrap(), b"{\"a\":1}");
        atomic_write_file(&target, b"{\"a\":2}").expect("replace write");
        assert_eq!(fs::read(&target).unwrap(), b"{\"a\":2}");
        let left_tmp: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(left_tmp.is_empty(), "不应残留临时文件");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_dirs_false_fails_without_parent() {
        let dir = temp_dir("no-parent");
        let target = dir.join("missing-sub").join("settings.json");
        let err = atomic_write_file_with_options(&target, b"x", false).unwrap_err();
        assert_eq!(err.code, "E_NOT_FOUND");
        assert!(!target.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_preserves_chinese_and_spaces_in_path() {
        let dir = temp_dir("chinese");
        let target = dir.join("中文 目录 (测试) [#]").join("配置 文件.json");
        atomic_write_file(&target, "中文内容".as_bytes()).expect("write");
        assert_eq!(fs::read_to_string(&target).unwrap(), "中文内容");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_atomic_write_roundtrip() {
        let dir = temp_dir("async");
        let target = dir.join("store.json");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            atomic_write_file_async(&target, b"{\"ok\":true}", true)
                .await
                .unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"{\"ok\":true}");
        });
        let _ = fs::remove_dir_all(&dir);
    }
}
