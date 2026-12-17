//! 目录遍历、过滤与并发控制（对齐旧 scanner/watcher 的排除策略与
//! 有界并发语义）。

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::task::JoinSet;

use crate::paths::io_path;

use super::error::{FsError, FsErrorKind, FsResult};
use super::filter::{
    is_excluded_dir_name, is_hidden_or_temp_name, matches_extensions, normalize_extensions,
};
use super::types::{CancelFlag, FileInfo, WalkError, WalkOptions, WalkProgress, WalkResult};

struct DirScanOutcome {
    dir: PathBuf,
    files: Vec<FileInfo>,
    dirs: Vec<FileInfo>,
    child_dirs: Vec<(PathBuf, usize)>,
    errors: Vec<WalkError>,
    canceled: bool,
}

fn walk_error(dir: &Path, err: &FsError) -> WalkError {
    WalkError {
        dir: dir.to_path_buf(),
        message: err.message.clone(),
        code: err.code.clone(),
    }
}

fn io_walk_error(dir: &Path, err: &std::io::Error) -> WalkError {
    let fs_err = FsError::from_io("walk_dir", Some(dir), err);
    walk_error(dir, &fs_err)
}

#[cfg(windows)]
async fn is_reparse_dir(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    match tokio::fs::symlink_metadata(io_path(path)).await {
        Ok(meta) => meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0,
        Err(_) => false,
    }
}

#[cfg(not(windows))]
async fn is_reparse_dir(_path: &Path) -> bool {
    false
}

async fn scan_directory(
    dir: PathBuf,
    depth: usize,
    options: Arc<WalkOptions>,
    user_excludes: Arc<HashSet<String>>,
    extension_set: Arc<HashSet<String>>,
    cancel: CancelFlag,
) -> DirScanOutcome {
    let mut outcome = DirScanOutcome {
        dir: dir.clone(),
        files: Vec::new(),
        dirs: Vec::new(),
        child_dirs: Vec::new(),
        errors: Vec::new(),
        canceled: false,
    };
    let dir_io = io_path(&dir);
    let mut reader = match tokio::fs::read_dir(&dir_io).await {
        Ok(reader) => reader,
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                outcome.errors.push(io_walk_error(&dir, &err));
            }
            return outcome;
        }
    };

    loop {
        if cancel.is_cancelled() {
            outcome.canceled = true;
            return outcome;
        }
        let entry = match reader.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(err) => {
                outcome.errors.push(io_walk_error(&dir, &err));
                break;
            }
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !options.include_hidden && is_hidden_or_temp_name(&name) {
            continue;
        }
        let path = dir.join(&name);
        let file_type = match entry.file_type().await {
            Ok(ft) => ft,
            Err(err) => {
                outcome.errors.push(io_walk_error(&dir, &err));
                continue;
            }
        };
        let is_symlink = file_type.is_symlink();
        if is_symlink && !options.follow_symlinks {
            continue;
        }
        if file_type.is_dir() {
            // Windows junction / reparse point 复判：不跟随链接形态目录
            if !options.follow_symlinks && is_reparse_dir(&path).await {
                continue;
            }
            if is_excluded_dir_name(&name, &user_excludes) {
                continue;
            }
            let meta = match tokio::fs::symlink_metadata(io_path(&path)).await {
                Ok(meta) => meta,
                Err(err) => {
                    outcome.errors.push(io_walk_error(&path, &err));
                    continue;
                }
            };
            outcome
                .dirs
                .push(FileInfo::from_metadata(&path, &meta, is_symlink));
            if depth < options.max_depth {
                outcome.child_dirs.push((path, depth + 1));
            }
        } else if file_type.is_file() {
            if !extension_set.is_empty() && !matches_extensions(&path, &extension_set) {
                continue;
            }
            let meta = match entry.metadata().await {
                Ok(meta) => meta,
                Err(err) => {
                    outcome.errors.push(io_walk_error(&path, &err));
                    continue;
                }
            };
            outcome
                .files
                .push(FileInfo::from_metadata(&path, &meta, is_symlink));
        }
    }
    outcome
}

/// 带进度/取消/有界并发的目录遍历。
///
/// - 默认不跟随符号链接/junction、不进入 `.modelvault`/`node_modules` 等内置排除目录；
/// - 隐藏项与 `put_*` 默认跳过；用户排除目录按目录名大小写不敏感匹配；
/// - 单个目录读取失败记入 `errors`，不中断其余目录；
/// - 取消时返回 `E_CANCELED` 错误（不返回不完整结果）。
pub async fn walk_dir_with_progress<F>(
    root: &Path,
    options: &WalkOptions,
    cancel: &CancelFlag,
    mut on_progress: F,
) -> FsResult<WalkResult>
where
    F: FnMut(WalkProgress),
{
    let root_meta = tokio::fs::symlink_metadata(io_path(root))
        .await
        .map_err(|err| FsError::from_io("walk_dir_stat_root", Some(root), &err))?;
    if !root_meta.is_dir() {
        return Err(FsError::new(
            FsErrorKind::InvalidInput,
            "walk_dir",
            Some(root),
            "遍历根路径不是目录".to_string(),
        ));
    }

    let options = Arc::new(options.clone());
    let user_excludes: Arc<HashSet<String>> = Arc::new(
        options
            .exclude_dirs
            .iter()
            .map(|name| name.trim().to_lowercase())
            .filter(|name| !name.is_empty())
            .collect(),
    );
    let extension_set: Arc<HashSet<String>> = Arc::new(
        normalize_extensions(&options.extensions)
            .into_iter()
            .collect(),
    );
    let concurrency = options.concurrency.clamp(1, 64);

    let mut pending: VecDeque<(PathBuf, usize)> = VecDeque::new();
    pending.push_back((root.to_path_buf(), 0));
    let mut join_set: JoinSet<DirScanOutcome> = JoinSet::new();

    let mut result = WalkResult {
        root: root.to_path_buf(),
        ..WalkResult::default()
    };

    while !pending.is_empty() || !join_set.is_empty() {
        if cancel.is_cancelled() {
            join_set.abort_all();
            return Err(FsError::canceled("walk_dir", Some(root)));
        }
        while join_set.len() < concurrency {
            let Some((dir, depth)) = pending.pop_front() else {
                break;
            };
            let opts = Arc::clone(&options);
            let excludes = Arc::clone(&user_excludes);
            let exts = Arc::clone(&extension_set);
            let token = cancel.clone();
            join_set.spawn(
                async move { scan_directory(dir, depth, opts, excludes, exts, token).await },
            );
        }
        let Some(joined) = join_set.join_next().await else {
            break;
        };
        match joined {
            Ok(outcome) => {
                if outcome.canceled || cancel.is_cancelled() {
                    join_set.abort_all();
                    return Err(FsError::canceled("walk_dir", Some(root)));
                }
                result.directories_scanned += 1;
                result.files.extend(outcome.files);
                result.directories.extend(outcome.dirs);
                result.errors.extend(outcome.errors);
                pending.extend(outcome.child_dirs);
                let files_found = result.files.len();
                on_progress(WalkProgress {
                    dirs_scanned: result.directories_scanned,
                    files_found,
                    current_dir: outcome.dir,
                });
            }
            Err(join_err) => {
                result.errors.push(WalkError {
                    dir: root.to_path_buf(),
                    message: format!("目录遍历任务异常: {join_err}"),
                    code: FsErrorKind::Io.code().to_string(),
                });
            }
        }
    }

    result
        .files
        .sort_by(|a, b| a.path.to_string_lossy().cmp(&b.path.to_string_lossy()));
    result
        .directories
        .sort_by(|a, b| a.path.to_string_lossy().cmp(&b.path.to_string_lossy()));
    result.total_bytes = result.files.iter().map(|f| f.size).sum();
    Ok(result)
}

/// 目录遍历便捷入口（无进度回调）。
pub async fn walk_dir(
    root: &Path,
    options: &WalkOptions,
    cancel: &CancelFlag,
) -> FsResult<WalkResult> {
    walk_dir_with_progress(root, options, cancel, |_| {}).await
}
