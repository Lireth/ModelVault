//! 后台任务运行时：目录监控轮询（autoRescan）、自动定期元数据备份、
//! 后台哈希预热（Civitai 识别加速）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use tokio::sync::Notify;

use modelvault_core::backup::{build_backup_parts, write_backup_zip};
use modelvault_core::fs::CancelFlag;
use modelvault_core::media::hash::sha256_file_hex;
use modelvault_core::paths::{io_path, relative_within};
use modelvault_core::scan::{is_excluded_scan_entry_name, is_excluded_scan_name, MAX_SCAN_DEPTH};
use modelvault_core::store::{BACKUPS_DIR, DATA_DIR};

use crate::state::AppState;

/* ---------------- 目录监控（轮询快照） ---------------- */

/// 内容快照条目（size/mtime 用于检出同名覆盖写入；对齐旧 watcher-snapshot.js）。
#[derive(Debug, Clone, PartialEq)]
struct StatEntry {
    name: String,
    is_dir: bool,
    size: Option<u64>,
    mtime_ms: Option<f64>,
}

#[derive(Default)]
struct WatcherBaseline {
    /// 名称快照：目录绝对路径 → 排序后的条目名列表。
    names: HashMap<String, Vec<String>>,
    /// 内容快照（None 表示需在下次内容校验时重建基线）。
    stats: Option<HashMap<String, Vec<StatEntry>>>,
    /// 每目录最近一次内容校验时间（渐进分桶轮转依据）。
    checked_at: HashMap<String, Instant>,
}

struct ActiveWatcher {
    root: String,
    cancel: CancelFlag,
    baseline: Arc<Mutex<WatcherBaseline>>,
}

#[derive(Default)]
pub struct WatcherRuntime {
    inner: Mutex<Option<ActiveWatcher>>,
}

impl WatcherRuntime {
    /// 同步目录监控状态（开/关/换根/改排除名单；baseline 为扫描目录快照）。
    pub fn sync(
        &self,
        app: &AppHandle,
        root: &str,
        enabled: bool,
        exclude_dirs: Vec<String>,
        baseline: Option<HashMap<String, Vec<String>>>,
    ) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = inner.take() {
            active.cancel.cancel();
        }
        if !enabled || root.is_empty() {
            return;
        }
        let baseline = Arc::new(Mutex::new(WatcherBaseline {
            names: baseline.unwrap_or_default(),
            stats: None,
            checked_at: HashMap::new(),
        }));
        let cancel = CancelFlag::new();
        let wake = Arc::new(Notify::new());
        spawn_native_watch(root.to_string(), cancel.clone(), wake.clone());
        let app_clone = app.clone();
        let root_owned = root.to_string();
        let excludes: HashSet<String> = exclude_dirs.iter().map(|d| d.to_lowercase()).collect();
        let baseline_for_task = baseline.clone();
        let cancel_for_task = cancel.clone();
        let wake_for_task = wake.clone();
        tauri::async_runtime::spawn(async move {
            watcher_loop(
                app_clone,
                root_owned,
                excludes,
                baseline_for_task,
                cancel_for_task,
                wake_for_task,
            )
            .await;
        });
        *inner = Some(ActiveWatcher {
            root: root.to_string(),
            cancel,
            baseline,
        });
    }

    /// 局部扫描完成后回填受影响子树的监控基线。
    pub fn update_baseline_partial(
        &self,
        root: &str,
        sub_dirs: &[String],
        scanned: &HashMap<String, Vec<String>>,
        failed_dirs: &[String],
    ) {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(active) = inner.as_ref() else {
            return;
        };
        if !active.root.eq_ignore_ascii_case(root) {
            return;
        }
        let mut baseline = active
            .baseline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 清除受影响子树内旧条目（失败子树保留）
        baseline.names.retain(|dir, _| {
            let Some(rel) = dir_rel(root, dir) else {
                return false;
            };
            let in_scope = modelvault_core::store::is_rel_dir_in_scope(&rel, sub_dirs);
            let failed = modelvault_core::store::is_rel_dir_in_scope(&rel, failed_dirs);
            !(in_scope && !failed)
        });
        // 写入本次扫描快照（失败子树条目不在 scanned 中）
        for (dir, names) in scanned {
            let Some(rel) = dir_rel(root, dir) else {
                continue;
            };
            if modelvault_core::store::is_rel_dir_in_scope(&rel, failed_dirs) {
                continue;
            }
            baseline.names.insert(dir.clone(), names.clone());
        }
        // 内容基线随基线更新失效，下一次内容校验整树重建
        baseline.stats = None;
        baseline.checked_at.clear();
    }

    /// 停止目录监控（退出/换根/关闭时调用）：取消巡检任务并清空活动句柄。
    pub fn stop(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = inner.take() {
            active.cancel.cancel();
        }
    }
}

/// Windows 原生目录变更监听（OP-05 加速触发）：仅在事件到达时提前唤醒
/// 轮询巡检，漏事件/失败由 2s→30s 轮询兜底（快照差异仍是唯一正确性来源）。
/// 自身写入（.modelvault）由快照排除策略过滤；1s 节流避免写入风暴频繁唤醒。
#[cfg(windows)]
fn spawn_native_watch(root: String, cancel: CancelFlag, wake: Arc<Notify>) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
        FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        FILE_NOTIFY_CHANGE_SIZE,
    };
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    std::thread::spawn(move || {
        let wide: Vec<u16> = std::ffi::OsStr::new(&root)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_SIZE;
        unsafe {
            let handle: HANDLE = FindFirstChangeNotificationW(wide.as_ptr(), 1, filter);
            if handle.is_null() || handle == usize::MAX as HANDLE {
                return;
            }
            let mut last_notify = Instant::now() - Duration::from_secs(2);
            while !cancel.is_cancelled() {
                let wait = WaitForSingleObject(handle, 250);
                if cancel.is_cancelled() {
                    break;
                }
                if wait == 0 {
                    if last_notify.elapsed() >= Duration::from_millis(1000) {
                        last_notify = Instant::now();
                        wake.notify_one();
                    }
                    if FindNextChangeNotification(handle) == 0 {
                        break;
                    }
                }
            }
            FindCloseChangeNotification(handle);
        }
    });
}

#[cfg(not(windows))]
fn spawn_native_watch(_root: String, _cancel: CancelFlag, _wake: Arc<Notify>) {}

fn dir_rel(root: &str, dir: &str) -> Option<String> {
    if dir.eq_ignore_ascii_case(root) {
        return Some(String::new());
    }
    relative_within(Path::new(dir), Path::new(root))
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
}

async fn collect_snapshot(root: &str, excludes: &HashSet<String>) -> HashMap<String, Vec<String>> {
    let mut snapshot: HashMap<String, Vec<String>> = HashMap::new();
    let root_path = Path::new(root);
    let mut queue: Vec<(PathBuf, usize)> = vec![(root_path.to_path_buf(), 0)];
    let mut cursor = 0usize;
    while cursor < queue.len() {
        let (dir, depth) = queue[cursor].clone();
        cursor += 1;
        if depth > MAX_SCAN_DEPTH {
            continue;
        }
        let Ok(mut reader) = tokio::fs::read_dir(io_path(&dir)).await else {
            continue;
        };
        let mut names: Vec<String> = Vec::new();
        let mut children: Vec<PathBuf> = Vec::new();
        while let Ok(Some(entry)) = reader.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(file_type) = entry.file_type().await else {
                continue;
            };
            if is_excluded_scan_entry_name(&name) || file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if is_excluded_scan_name(&name, excludes) {
                    continue;
                }
                let path = entry.path();
                // Windows junction/reparse point 复核
                let link_like = tokio::fs::symlink_metadata(io_path(&path))
                    .await
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(false);
                if link_like {
                    continue;
                }
                names.push(name);
                if depth < MAX_SCAN_DEPTH {
                    children.push(path);
                }
            } else if file_type.is_file() {
                names.push(name);
            }
        }
        names.sort();
        snapshot.insert(dir.to_string_lossy().into_owned(), names);
        queue.extend(children.into_iter().map(|path| (path, depth + 1)));
    }
    snapshot
}

fn prune_descendants(dirs: &mut Vec<String>) {
    let mut unique: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for dir in dirs.drain(..) {
        if seen.insert(dir.clone()) {
            unique.push(dir);
        }
    }
    let mut sorted = unique.clone();
    sorted.sort();
    let mut kept: HashSet<String> = HashSet::new();
    let mut last_ancestor = String::new();
    for item in sorted {
        if !last_ancestor.is_empty()
            && item != last_ancestor
            && item.starts_with(&format!("{last_ancestor}/"))
        {
            continue;
        }
        kept.insert(item.clone());
        last_ancestor = if item.is_empty() { String::new() } else { item };
    }
    *dirs = unique.into_iter().filter(|d| kept.contains(d)).collect();
}

fn snapshot_diff(
    root: &str,
    old: &HashMap<String, Vec<String>>,
    new: &HashMap<String, Vec<String>>,
) -> Vec<String> {
    let mut keys: HashSet<&String> = old.keys().collect();
    keys.extend(new.keys());
    let mut changed: Vec<String> = Vec::new();
    for key in keys {
        if old.get(key) == new.get(key) {
            continue;
        }
        if let Some(rel) = dir_rel(root, key) {
            changed.push(rel);
        }
    }
    prune_descendants(&mut changed);
    changed.sort();
    changed
}

/// 内容校验间隔（ms，对齐旧 `DEFAULT_CONTENT_CHECK_INTERVAL`）。
const WATCHER_CONTENT_CHECK_INTERVAL_MS: u64 = 60_000;
/// 活跃期全量回扫周期（每 N 轮一次全树遍历，其余轮次只巡热点子树）。
const WATCHER_FULL_WALK_INTERVAL: u32 = 5;
const WATCHER_STAT_CONCURRENCY: usize = 8;
const WATCHER_ROTATION_MIN_DIRS: usize = 32;

fn rel_is_root_or_hot(root: &str, dir: &str, hot_dirs: &[String]) -> bool {
    let Some(rel) = dir_rel(root, dir) else {
        return false;
    };
    if rel.is_empty() {
        return true;
    }
    hot_dirs.iter().any(|hot| {
        if hot.is_empty() {
            true
        } else {
            rel == *hot || rel.starts_with(&format!("{hot}/"))
        }
    })
}

fn stat_mtime_ms(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// 采集单目录内条目的 size/mtime（目录仅记 is_dir；文件 stat 有界并发）。
async fn stat_dir_entries(dir: &str, names: &[String]) -> Vec<StatEntry> {
    let mut set: tokio::task::JoinSet<(usize, StatEntry)> = tokio::task::JoinSet::new();
    let mut results: Vec<Option<StatEntry>> = vec![None; names.len()];
    let mut iter = names.iter().cloned().enumerate();
    let mut next = iter.next();
    loop {
        while set.len() < WATCHER_STAT_CONCURRENCY {
            let Some((index, name)) = next else {
                break;
            };
            next = iter.next();
            let dir_owned = dir.to_string();
            set.spawn(async move {
                let path = Path::new(&dir_owned).join(&name);
                let entry = match tokio::fs::metadata(io_path(&path)).await {
                    Ok(meta) => {
                        let is_dir = meta.is_dir();
                        StatEntry {
                            name,
                            is_dir,
                            size: if is_dir { None } else { Some(meta.len()) },
                            mtime_ms: if is_dir {
                                None
                            } else {
                                Some(stat_mtime_ms(&meta))
                            },
                        }
                    }
                    Err(_) => StatEntry {
                        name,
                        is_dir: false,
                        size: None,
                        mtime_ms: None,
                    },
                };
                (index, entry)
            });
        }
        let Some(joined) = set.join_next().await else {
            break;
        };
        if let Ok((index, entry)) = joined {
            if let Some(slot) = results.get_mut(index) {
                *slot = Some(entry);
            }
        }
    }
    let mut out: Vec<StatEntry> = results.into_iter().flatten().collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn stat_snapshot_diff(
    root: &str,
    old: &HashMap<String, Vec<StatEntry>>,
    new: &HashMap<String, Vec<StatEntry>>,
) -> Vec<String> {
    let mut keys: HashSet<&String> = old.keys().collect();
    keys.extend(new.keys());
    let mut changed: Vec<String> = Vec::new();
    for key in keys {
        if old.get(key) == new.get(key) {
            continue;
        }
        if let Some(rel) = dir_rel(root, key) {
            changed.push(rel);
        }
    }
    prune_descendants(&mut changed);
    changed.sort();
    changed
}

/// 统计选中目录的新内容条目：热点/名称变化目录必检，其余按上次校验时间
/// 最旧优先轮转（全量覆盖窗口 ≈ fullWalkInterval × 内容校验间隔）。
fn select_content_check_dirs(
    root: &str,
    full_names: &HashMap<String, Vec<String>>,
    name_changed: &[String],
    hot_dirs: &[String],
    checked_at: &HashMap<String, Instant>,
) -> Vec<String> {
    let mut selected: HashSet<String> = HashSet::new();
    for dir in full_names.keys() {
        if rel_is_root_or_hot(root, dir, name_changed) || rel_is_root_or_hot(root, dir, hot_dirs) {
            selected.insert(dir.clone());
        }
    }
    let budget = WATCHER_ROTATION_MIN_DIRS.max(
        (full_names.len() + WATCHER_FULL_WALK_INTERVAL as usize - 1)
            / WATCHER_FULL_WALK_INTERVAL as usize,
    );
    if selected.len() < budget {
        let mut rest: Vec<&String> = full_names
            .keys()
            .filter(|dir| !selected.contains(*dir))
            .collect();
        rest.sort_by_key(|dir| checked_at.get(*dir).copied());
        for dir in rest {
            if selected.len() >= budget {
                break;
            }
            selected.insert(dir.clone());
        }
    }
    selected.into_iter().collect()
}

/// 递归采集一个子树（热点回填使用；深度上限与全树一致）。
async fn collect_subtree_from(
    start: PathBuf,
    start_depth: usize,
    excludes: &HashSet<String>,
    out: &mut HashMap<String, Vec<String>>,
) {
    let mut queue: Vec<(PathBuf, usize)> = vec![(start, start_depth)];
    let mut cursor = 0usize;
    while cursor < queue.len() {
        let (dir, depth) = queue[cursor].clone();
        cursor += 1;
        if depth > MAX_SCAN_DEPTH {
            continue;
        }
        let Ok(mut reader) = tokio::fs::read_dir(io_path(&dir)).await else {
            continue;
        };
        let mut names: Vec<String> = Vec::new();
        let mut children: Vec<PathBuf> = Vec::new();
        while let Ok(Some(entry)) = reader.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(file_type) = entry.file_type().await else {
                continue;
            };
            if is_excluded_scan_entry_name(&name) || file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if is_excluded_scan_name(&name, excludes) {
                    continue;
                }
                let path = entry.path();
                let link_like = tokio::fs::symlink_metadata(io_path(&path))
                    .await
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(false);
                if link_like {
                    continue;
                }
                names.push(name);
                if depth < MAX_SCAN_DEPTH {
                    children.push(path);
                }
            } else if file_type.is_file() {
                names.push(name);
            }
        }
        names.sort();
        out.insert(dir.to_string_lossy().into_owned(), names);
        queue.extend(children.into_iter().map(|path| (path, depth + 1)));
    }
}

/// 热点轮快照：根目录直属条目 + 热点子树（对齐旧 PERF-4 热点巡检）。
async fn collect_snapshot_subset(
    root: &str,
    excludes: &HashSet<String>,
    hot_dirs: &[String],
) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let root_path = Path::new(root);
    if let Ok(mut reader) = tokio::fs::read_dir(io_path(root_path)).await {
        let mut names: Vec<String> = Vec::new();
        while let Ok(Some(entry)) = reader.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(file_type) = entry.file_type().await else {
                continue;
            };
            if is_excluded_scan_entry_name(&name) || file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if is_excluded_scan_name(&name, excludes) {
                    continue;
                }
                let path = entry.path();
                let link_like = tokio::fs::symlink_metadata(io_path(&path))
                    .await
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(false);
                if link_like {
                    continue;
                }
            }
            names.push(name);
        }
        names.sort();
        out.insert(root_path.to_string_lossy().into_owned(), names);
    }
    let mut rels: Vec<String> = hot_dirs
        .iter()
        .filter(|rel| !rel.is_empty())
        .cloned()
        .collect();
    prune_descendants(&mut rels);
    for rel in rels {
        let os_rel = rel.replace('/', std::path::MAIN_SEPARATOR_STR);
        let start = root_path.join(os_rel);
        let depth = rel.split('/').count();
        collect_subtree_from(start, depth, excludes, &mut out).await;
    }
    out
}

async fn watcher_loop(
    app: AppHandle,
    root: String,
    excludes: HashSet<String>,
    baseline: Arc<Mutex<WatcherBaseline>>,
    cancel: CancelFlag,
    wake: Arc<Notify>,
) {
    // 首次建立基线（若扫描未提供）：只播种不广播
    {
        let empty = baseline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .names
            .is_empty();
        if empty {
            let seeded = collect_snapshot(&root, &excludes).await;
            let mut guard = baseline
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.names = seeded;
            guard.stats = None;
            guard.checked_at.clear();
        }
    }
    let mut pending: Vec<String> = Vec::new();
    let mut deadline: Option<Instant> = None;
    let mut idle_rounds: usize = 0;
    let mut error_retries: usize = 0;
    let mut hot_dirs: Vec<String> = Vec::new();
    let mut walk_count: u32 = 0;
    let mut last_content_check = Instant::now();
    loop {
        if cancel.is_cancelled() {
            return;
        }
        if let Some(at) = deadline {
            if Instant::now() >= at {
                if !pending.is_empty() {
                    let dirs = std::mem::take(&mut pending);
                    let _ = crate::events::emit_to_main(
                        &app,
                        "models:fsChanged",
                        json!({"root": root, "dirs": dirs}),
                    );
                }
                deadline = None;
            }
        }
        let sleep = if deadline.is_some() {
            Duration::from_millis(100)
        } else {
            Duration::from_millis(WATCHER_IDLE_BACKOFF_MS[idle_rounds.min(3)])
        };
        tokio::select! {
            _ = tokio::time::sleep(sleep) => {}
            _ = wake.notified() => {}
        }
        if cancel.is_cancelled() {
            return;
        }
        // 与旧 O8/A-07b 一致：主窗口不可见或最小化时不做目录树读取
        let visible = app
            .get_webview_window("main")
            .map(|window| {
                window.is_visible().unwrap_or(true) && !window.is_minimized().unwrap_or(false)
            })
            .unwrap_or(true);
        if !visible {
            continue;
        }
        let busy = app
            .state::<AppState>()
            .maintenance
            .current_kind()
            .map(|kind| {
                matches!(
                    kind,
                    "scan" | "partial-scan" | "restore" | "import" | "backup" | "load" | "switch"
                )
            })
            .unwrap_or(false);
        if busy {
            continue;
        }
        // 根目录可达性异常：退避重探，连续超限后停止并通知渲染层（OPT-16）
        let root_err: Option<String> = match tokio::fs::metadata(io_path(Path::new(&root))).await {
            Ok(meta) if meta.is_dir() => None,
            Ok(_) => Some("模型库路径不是目录".to_string()),
            Err(err) => Some(err.to_string()),
        };
        if let Some(reason) = root_err {
            error_retries += 1;
            if error_retries > WATCHER_MAX_ERROR_RETRIES {
                let _ = crate::events::emit_to_main(
                    &app,
                    "models:watcherStopped",
                    json!({"root": root, "reason": reason}),
                );
                return;
            }
            let delay = WATCHER_ERROR_RETRY_LADDER_MS[(error_retries - 1).min(3)];
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(delay) {
                if cancel.is_cancelled() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            continue;
        }
        error_retries = 0;

        // 低频内容校验轮（60s）：整树名称 + 渐进分桶 stat，检出同名覆盖写入
        if last_content_check.elapsed() >= Duration::from_millis(WATCHER_CONTENT_CHECK_INTERVAL_MS)
        {
            last_content_check = Instant::now();
            let full_names = collect_snapshot(&root, &excludes).await;
            let (old_names, old_stats, need_rebuild, old_checked) = {
                let guard = baseline
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                (
                    guard.names.clone(),
                    guard.stats.clone(),
                    guard.stats.is_none(),
                    guard.checked_at.clone(),
                )
            };
            let name_changed = snapshot_diff(&root, &old_names, &full_names);
            let mut changed_dirs = name_changed.clone();
            let (new_stats, new_checked): (
                HashMap<String, Vec<StatEntry>>,
                HashMap<String, Instant>,
            ) = if need_rebuild {
                let mut all_stats = HashMap::new();
                for (dir, names) in &full_names {
                    all_stats.insert(dir.clone(), stat_dir_entries(dir, names).await);
                }
                let now_instant = Instant::now();
                let checked = full_names
                    .keys()
                    .map(|dir| (dir.clone(), now_instant))
                    .collect();
                (all_stats, checked)
            } else {
                let old_stats_map = old_stats.unwrap_or_default();
                let selected = select_content_check_dirs(
                    &root,
                    &full_names,
                    &name_changed,
                    &hot_dirs,
                    &old_checked,
                );
                let mut fresh: HashMap<String, Vec<StatEntry>> = HashMap::new();
                for dir in &selected {
                    if let Some(names) = full_names.get(dir) {
                        fresh.insert(dir.clone(), stat_dir_entries(dir, names).await);
                    }
                }
                let now_instant = Instant::now();
                let mut merged: HashMap<String, Vec<StatEntry>> = HashMap::new();
                let mut checked = old_checked;
                checked.retain(|dir, _| full_names.contains_key(dir));
                for dir in full_names.keys() {
                    if let Some(entries) = fresh.get(dir) {
                        merged.insert(dir.clone(), entries.clone());
                        checked.insert(dir.clone(), now_instant);
                    } else if let Some(entries) = old_stats_map.get(dir) {
                        merged.insert(dir.clone(), entries.clone());
                    }
                }
                changed_dirs.extend(stat_snapshot_diff(&root, &old_stats_map, &merged));
                (merged, checked)
            };
            prune_descendants(&mut changed_dirs);
            changed_dirs.sort();
            {
                let mut guard = baseline
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.names = full_names;
                guard.stats = Some(new_stats);
                guard.checked_at = new_checked;
            }
            if !changed_dirs.is_empty() {
                pending.extend(changed_dirs.clone());
                prune_descendants(&mut pending);
                pending.sort();
                idle_rounds = 0;
                hot_dirs = changed_dirs;
                if deadline.is_none() {
                    deadline =
                        Some(Instant::now() + Duration::from_millis(WATCHER_BROADCAST_DEBOUNCE_MS));
                }
            } else if deadline.is_none() {
                idle_rounds += 1;
                hot_dirs.clear();
            }
            continue;
        }

        walk_count = walk_count.wrapping_add(1);
        let use_hot = !hot_dirs.is_empty()
            && !hot_dirs.iter().any(|rel| rel.is_empty())
            && walk_count % WATCHER_FULL_WALK_INTERVAL != 0;
        if use_hot {
            let collected = collect_snapshot_subset(&root, &excludes, &hot_dirs).await;
            let changed = {
                let guard = baseline
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let old_sub: HashMap<String, Vec<String>> = guard
                    .names
                    .iter()
                    .filter(|(dir, _)| rel_is_root_or_hot(&root, dir, &hot_dirs))
                    .map(|(dir, names)| (dir.clone(), names.clone()))
                    .collect();
                snapshot_diff(&root, &old_sub, &collected)
            };
            if !changed.is_empty() {
                {
                    let mut guard = baseline
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard
                        .names
                        .retain(|dir, _| !rel_is_root_or_hot(&root, dir, &hot_dirs));
                    for (dir, names) in &collected {
                        guard.names.insert(dir.clone(), names.clone());
                    }
                }
                pending.extend(changed.clone());
                prune_descendants(&mut pending);
                pending.sort();
                idle_rounds = 0;
                hot_dirs = changed;
                if deadline.is_none() {
                    deadline =
                        Some(Instant::now() + Duration::from_millis(WATCHER_BROADCAST_DEBOUNCE_MS));
                }
            } else if deadline.is_none() {
                idle_rounds += 1;
            }
        } else {
            let current = collect_snapshot(&root, &excludes).await;
            let changed = {
                let guard = baseline
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                snapshot_diff(&root, &guard.names, &current)
            };
            if !changed.is_empty() {
                {
                    let mut guard = baseline
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.names = current;
                }
                pending.extend(changed.clone());
                prune_descendants(&mut pending);
                pending.sort();
                idle_rounds = 0;
                hot_dirs = changed;
                if deadline.is_none() {
                    deadline =
                        Some(Instant::now() + Duration::from_millis(WATCHER_BROADCAST_DEBOUNCE_MS));
                }
            } else if deadline.is_none() {
                idle_rounds += 1;
                hot_dirs.clear();
            }
        }
    }
}

/* ---------------- 自动定期元数据备份 ---------------- */

const AUTO_BACKUP_KEEP: usize = 5;
const AUTO_BACKUP_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;
/// 空闲巡检退避阶梯（与旧 watcher-state.js DEFAULT_BACKOFF 一致）。
const WATCHER_IDLE_BACKOFF_MS: [u64; 4] = [2000, 5000, 10000, 30000];
/// 变更广播防抖（与旧 watcher-state.js DEFAULT_BROADCAST_DEBOUNCE 一致）。
const WATCHER_BROADCAST_DEBOUNCE_MS: u64 = 3000;
/// 监控异常重试阶梯/上限（与旧 watcher-state.js OPT-16 一致）。
const WATCHER_ERROR_RETRY_LADDER_MS: [u64; 4] = [30000, 60000, 120000, 300000];
const WATCHER_MAX_ERROR_RETRIES: usize = 5;

/// 启动元数据落盘失败事件广播（models:storeError）：
/// Electron 在异步落盘失败时跨窗口通知渲染层；Tauri 保存失败会记录在
/// MetaStore 的持久化状态中，这里统一轮询新错误并推送，恢复后复位。
pub fn schedule_store_error_watch(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last_seen: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_millis(800)).await;
            let (at, message) = {
                let state = app.state::<AppState>();
                let meta = state.meta.lock().await;
                let status = meta.persistence_status();
                (status.last_error_at, status.last_error_message)
            };
            if at == 0 {
                last_seen = 0;
                continue;
            }
            if at > last_seen && !message.is_empty() {
                last_seen = at;
                let _ = crate::events::emit_to_main(
                    &app,
                    "models:storeError",
                    json!({ "message": message }),
                );
            }
        }
    });
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn check_zip_complete(path: &Path) -> Option<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(io_path(path)).ok()?;
    let len = file.metadata().ok()?.len();
    if len < 22 {
        return Some(false);
    }
    file.seek(SeekFrom::Start(len - 22)).ok()?;
    let mut tail = [0u8; 22];
    file.read_exact(&mut tail).ok()?;
    Some(&tail[0..4] == b"PK\x05\x06")
}

async fn last_auto_backup_at(dir: &Path, now: u64) -> u64 {
    let Ok(mut reader) = tokio::fs::read_dir(io_path(dir)).await else {
        return 0;
    };
    let mut latest = 0u64;
    while let Ok(Some(entry)) = reader.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(raw) = name
            .strip_prefix("auto-")
            .and_then(|rest| rest.strip_suffix(".zip"))
        else {
            continue;
        };
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stamp) = raw.parse::<u64>() else {
            continue;
        };
        if stamp <= latest || stamp > now {
            continue;
        }
        let path = dir.join(&name);
        if check_zip_complete(&path) == Some(true) {
            latest = stamp;
        }
    }
    latest
}

async fn prune_auto_backups(dir: &Path) {
    let Ok(mut reader) = tokio::fs::read_dir(io_path(dir)).await else {
        return;
    };
    let mut names: Vec<String> = Vec::new();
    while let Ok(Some(entry)) = reader.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("auto-") && name.ends_with(".zip") {
            names.push(name);
        }
    }
    names.sort();
    let mut intact: Vec<String> = Vec::new();
    for name in names {
        let path = dir.join(&name);
        if check_zip_complete(&path) == Some(false) {
            let _ = tokio::fs::remove_file(io_path(&path)).await;
            continue;
        }
        intact.push(name);
    }
    let remove_count = intact.len().saturating_sub(AUTO_BACKUP_KEEP);
    for name in intact.into_iter().take(remove_count) {
        let _ = tokio::fs::remove_file(io_path(&dir.join(name))).await;
    }
}

async fn sweep_stale_tmp(dir: &Path) {
    let Ok(mut reader) = tokio::fs::read_dir(io_path(dir)).await else {
        return;
    };
    while let Ok(Some(entry)) = reader.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("auto-") && name.ends_with(".tmp") {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// 执行一次到期判定与自动备份（返回跳过/结果原因，供测试/调度）。
pub async fn run_auto_backup_if_due(app: &AppHandle) -> Value {
    let settings = crate::business::load_settings()
        .await
        .unwrap_or_else(|_| json!({}));
    if settings.get("autoBackup").and_then(|v| v.as_bool()) != Some(true) {
        return json!({"skipped": "disabled"});
    }
    let state = app.state::<AppState>();
    let Some(root) = state.current_root() else {
        return json!({"skipped": "no-root"});
    };
    let root_text = root.to_string_lossy().into_owned();
    let Some(_guard) = state.maintenance.try_acquire("backup", Some(&root_text)) else {
        return json!({"skipped": "maintenance"});
    };
    let dir = root.join(DATA_DIR).join(BACKUPS_DIR);
    let now = now_ms();
    let last = last_auto_backup_at(&dir, now).await;
    if now.saturating_sub(last) < AUTO_BACKUP_INTERVAL_MS {
        return json!({"skipped": "recent", "last": last});
    }
    let app_version = crate::platform::app_version();
    let parts = {
        let mut meta = state.meta.lock().await;
        match build_backup_parts(
            Some(&root),
            &mut meta,
            &settings,
            "metadata",
            &[],
            app_version,
        )
        .await
        {
            Ok(parts) => parts,
            Err(reason) => {
                println!("[ModelVault] 自动备份跳过: {reason}");
                return json!({"skipped": "empty", "reason": reason});
            }
        }
    };
    let current_after = state.current_root();
    let same_root = current_after
        .as_deref()
        .map(|cur| cur.to_string_lossy().eq_ignore_ascii_case(&root_text))
        .unwrap_or(false);
    if !same_root {
        return json!({"skipped": "root-switched"});
    }
    if let Err(err) = tokio::fs::create_dir_all(io_path(&dir)).await {
        return json!({"error": format!("自动备份写入失败: {err}")});
    }
    let target = dir.join(format!("auto-{now}.zip"));
    sweep_stale_tmp(&dir).await;
    let models = parts.models;
    match write_backup_zip(&target, &parts).await {
        Ok(_) => {
            prune_auto_backups(&dir).await;
            println!(
                "[ModelVault] 自动元数据备份完成: {}（{models} 模型）",
                target.display()
            );
            json!({"path": target.to_string_lossy(), "models": models})
        }
        Err(err) => json!({"error": format!("自动备份写入失败: {err}")}),
    }
}

/// 启动自动备份调度（延迟 60s 首次检查，此后每 6h 检查一次）。
pub fn schedule_auto_backup(app: AppHandle) {
    if crate::platform::is_dev() || std::env::var("MODELVAULT_SMOKE").ok().as_deref() == Some("1") {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60_000)).await;
        loop {
            let _ = run_auto_backup_if_due(&app).await;
            tokio::time::sleep(Duration::from_millis(6 * 60 * 60 * 1000)).await;
        }
    });
}

/* ---------------- 后台哈希预热 ---------------- */

/* ---------------- 后台哈希预热（队列/优先级/两阶段快筛/失败退避/磁盘画像） ---------------- */

/// 失败负缓存基础静默期（对齐旧 `HASH_FAIL_RETRY_BASE_MS`）。
pub const HASH_FAIL_RETRY_BASE_MS: u64 = 5 * 60 * 1000;
const HASH_FAIL_RETRY_MAX_MS: u64 = 24 * 60 * 60 * 1000;
const HASH_FAIL_BACKOFF_FACTOR: u64 = 4;
const HASH_FAIL_MAX_ENTRIES: usize = 10_000;
/// 普通后台入队延迟（避开扫描/缩略图 I/O 高峰）。
const WARMUP_DELAY_MS: u64 = 3_000;
const WARMUP_SCAN_PAUSE_POLL_MS: u64 = 500;
/// 快指纹采样大小（头尾各 1MB，对齐旧 quick-fingerprint.js）。
const QUICK_SAMPLE_BYTES: u64 = 1024 * 1024;
const DISK_PROBE_CHUNK_BYTES: u64 = 64 * 1024;
const DISK_PROBE_MIN_FILE_BYTES: u64 = 16 * 1024 * 1024;
const SSD_FAST_MEDIAN_MS: f64 = 2.0;
const SSD_SLOW_MEDIAN_MS: f64 = 8.0;

#[derive(Debug, Clone)]
struct WarmupTask {
    id: String,
    force: bool,
    mode: String,
}

#[derive(Debug, Clone)]
struct HashFailure {
    mtime_ms: f64,
    retry_at_ms: u64,
    attempts: u32,
}

#[derive(Debug, Clone)]
struct GroupSweep {
    members: Vec<String>,
    fps: HashMap<String, Option<String>>,
    buckets: HashMap<String, Vec<String>>,
}

#[derive(Default)]
struct WarmupInner {
    queue: VecDeque<WarmupTask>,
    queued: HashSet<String>,
    inflight: HashSet<String>,
    failures: HashMap<String, HashFailure>,
    known_info: HashMap<String, (u64, f64)>,
    size_index: HashMap<u64, HashSet<String>>,
    group_sweeps: HashMap<u64, GroupSweep>,
    disk_profiles: HashMap<String, usize>,
    draining: bool,
    concurrency: i64,
    done: usize,
}

/// 后台哈希预热运行时。
pub struct WarmupRuntime {
    inner: Mutex<WarmupInner>,
    wake: Arc<Notify>,
}

impl Default for WarmupRuntime {
    fn default() -> Self {
        Self {
            inner: Mutex::new(WarmupInner::default()),
            wake: Arc::new(Notify::new()),
        }
    }
}

impl WarmupRuntime {
    /// 切库/换根时作废旧根派生态：清空队列、体积索引、快筛缓存与失败负缓存
    /// （在途任务完成后写入元数据时会被当前根校验拒绝，不会污染新库）。
    pub fn clear_for_library_switch(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.queue.clear();
        inner.queued.clear();
        inner.failures.clear();
        inner.known_info.clear();
        inner.size_index.clear();
        inner.group_sweeps.clear();
        inner.done = 0;
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn mtime_ms_of(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn normalize_warmup_mode(mode: &str) -> &'static str {
    match mode {
        "candidates" => "candidates",
        "off" => "off",
        _ => "full",
    }
}

fn hash_cache_valid(meta: Option<&Value>, mtime_ms: f64) -> bool {
    let Some(meta) = meta else {
        return false;
    };
    let hash = meta.get("hash").and_then(|v| v.as_str()).unwrap_or("");
    if hash.is_empty() || mtime_ms <= 0.0 {
        return false;
    }
    let hash_mtime = meta
        .get("hashMtime")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    (hash_mtime - mtime_ms).abs() < 0.001
}

fn warmup_backoff_ms(attempts: u32) -> u64 {
    let mut delay = HASH_FAIL_RETRY_BASE_MS;
    for _ in 1..attempts.max(1) {
        delay = delay.saturating_mul(HASH_FAIL_BACKOFF_FACTOR);
        if delay >= HASH_FAIL_RETRY_MAX_MS {
            return HASH_FAIL_RETRY_MAX_MS;
        }
    }
    delay.min(HASH_FAIL_RETRY_MAX_MS)
}

fn is_hash_fail_suppressed(
    inner: &mut WarmupInner,
    id: &str,
    mtime_ms: Option<f64>,
    now_ms: u64,
) -> bool {
    let Some(record) = inner.failures.get(id).cloned() else {
        return false;
    };
    if let Some(current) = mtime_ms {
        if record.mtime_ms > 0.0 && (record.mtime_ms - current).abs() >= 0.001 {
            inner.failures.remove(id);
            return false;
        }
    }
    now_ms < record.retry_at_ms
}

fn record_hash_failure(inner: &mut WarmupInner, id: &str, mtime_ms: Option<f64>, error: &str) {
    let mtime = mtime_ms.filter(|value| *value > 0.0).unwrap_or(0.0);
    let prev = inner.failures.get(id).cloned();
    let same_version = prev
        .as_ref()
        .map(|record| (record.mtime_ms - mtime).abs() < 0.001)
        .unwrap_or(false);
    let attempts = if same_version {
        prev.as_ref().map(|record| record.attempts + 1).unwrap_or(1)
    } else {
        1
    };
    let backoff = warmup_backoff_ms(attempts);
    if inner.failures.len() >= HASH_FAIL_MAX_ENTRIES && prev.is_none() {
        if let Some(oldest) = inner.failures.keys().next().cloned() {
            inner.failures.remove(&oldest);
        }
    }
    inner.failures.insert(
        id.to_string(),
        HashFailure {
            mtime_ms: mtime,
            retry_at_ms: now_epoch_ms() + backoff,
            attempts,
        },
    );
    eprintln!(
        "[ModelVault] 后台哈希预热失败，已记入负缓存（第 {attempts} 次，{}s 内批量预热跳过）: {id} {error}",
        backoff / 1000
    );
}

fn remember_info(inner: &mut WarmupInner, id: &str, size: u64, mtime_ms: f64) {
    let prev = inner.known_info.get(id).copied();
    let next_size = if size > 0 {
        size
    } else {
        prev.map(|(value, _)| value).unwrap_or(0)
    };
    let next_mtime = if mtime_ms > 0.0 {
        mtime_ms
    } else {
        prev.map(|(_, value)| value).unwrap_or(0.0)
    };
    match prev {
        Some((old_size, _)) => {
            if old_size != next_size {
                if old_size > 0 {
                    let mut remove_key = false;
                    if let Some(set) = inner.size_index.get_mut(&old_size) {
                        set.remove(id);
                        remove_key = set.is_empty();
                    }
                    if remove_key {
                        inner.size_index.remove(&old_size);
                    }
                    inner.group_sweeps.remove(&old_size);
                }
                inner.group_sweeps.remove(&next_size);
            }
            inner
                .known_info
                .insert(id.to_string(), (next_size, next_mtime));
            if next_size > 0 {
                inner
                    .size_index
                    .entry(next_size)
                    .or_default()
                    .insert(id.to_string());
            }
        }
        None => {
            inner
                .known_info
                .insert(id.to_string(), (next_size, next_mtime));
            if next_size > 0 {
                inner
                    .size_index
                    .entry(next_size)
                    .or_default()
                    .insert(id.to_string());
                inner.group_sweeps.remove(&next_size);
            }
        }
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 文件快指纹：头尾各 1MB 的 SHA256（小文件退化为整读一次）。
async fn compute_quick_fingerprint(path: &str, size: u64) -> std::io::Result<String> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::open(io_path(Path::new(path))).await?;
    let file_size = if size > 0 {
        size
    } else {
        file.metadata().await?.len()
    };
    let head_len = QUICK_SAMPLE_BYTES.min(file_size);
    let tail_start = file_size.saturating_sub(QUICK_SAMPLE_BYTES).max(head_len);
    let tail_len = file_size - tail_start;
    let mut hasher = Sha256::new();
    if head_len > 0 {
        let mut buffer = vec![0u8; head_len as usize];
        file.read_exact(&mut buffer).await?;
        hasher.update(&buffer);
    }
    if tail_len > 0 {
        file.seek(std::io::SeekFrom::Start(tail_start)).await?;
        let mut buffer = vec![0u8; tail_len as usize];
        file.read_exact(&mut buffer).await?;
        hasher.update(&buffer);
    }
    Ok(hex_digest(&hasher.finalize()))
}

fn drive_key(id: &str) -> String {
    let path = Path::new(id);
    #[cfg(windows)]
    {
        if let Some(first) = path.components().next() {
            return first.as_os_str().to_string_lossy().to_lowercase();
        }
    }
    path.parent()
        .map(|parent| parent.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn classify_random_read_latency(median_ms: f64) -> usize {
    if !median_ms.is_finite() || median_ms < 0.0 {
        return 1;
    }
    if median_ms < SSD_FAST_MEDIAN_MS {
        4
    } else if median_ms < SSD_SLOW_MEDIAN_MS {
        2
    } else {
        1
    }
}

async fn probe_disk_concurrency(path: &str, size: u64) -> usize {
    if size < DISK_PROBE_MIN_FILE_BYTES || size <= DISK_PROBE_CHUNK_BYTES {
        return 1;
    }
    let path_owned = path.to_string();
    let probe = tokio::time::timeout(
        Duration::from_millis(5000),
        tokio::task::spawn_blocking(move || -> Option<f64> {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(io_path(Path::new(&path_owned))).ok()?;
            let max_offset = size - DISK_PROBE_CHUNK_BYTES;
            let mut buffer = vec![0u8; DISK_PROBE_CHUNK_BYTES as usize];
            let ratios = [0.02_f64, 0.25, 0.5, 0.75, 0.98];
            let mut samples: Vec<f64> = Vec::with_capacity(ratios.len());
            for (index, ratio) in ratios.iter().enumerate() {
                let jitter = ((index as u64 * 7919 + now_epoch_ms()) % DISK_PROBE_CHUNK_BYTES)
                    .min(max_offset);
                let offset = ((ratio * max_offset as f64) as u64 + jitter).min(max_offset);
                file.seek(SeekFrom::Start(offset)).ok()?;
                let started = Instant::now();
                let read = file.read(&mut buffer).ok()?;
                if read == 0 {
                    return None;
                }
                samples.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            samples.get(samples.len() / 2).copied()
        }),
    )
    .await;
    match probe {
        Ok(Ok(Some(median))) => classify_random_read_latency(median),
        _ => 1,
    }
}

async fn load_meta_value(app: &AppHandle, id: &str) -> Value {
    let state = app.state::<AppState>();
    let meta = state.meta.lock().await;
    meta.get_model_meta(id).unwrap_or_else(|| json!({}))
}

/// 快指纹缓存（mtime 键控）；返回 `(指纹, 是否写回了新的缓存字段)`。
async fn ensure_quick_fingerprint(
    app: &AppHandle,
    id: &str,
    size: u64,
    mtime_ms: f64,
) -> Option<(String, bool)> {
    let current = load_meta_value(app, id).await;
    if let Some(fp) = current
        .get("quickHash")
        .and_then(|v| v.as_str())
        .filter(|value| !value.is_empty())
    {
        let fp_mtime = current
            .get("quickHashMtime")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        if mtime_ms > 0.0 && (fp_mtime - mtime_ms).abs() < 0.001 {
            return Some((fp.to_string(), false));
        }
    }
    let fp = compute_quick_fingerprint(id, size).await.ok()?;
    let state = app.state::<AppState>();
    let mut meta = state.meta.lock().await;
    let mut latest = meta
        .get_model_meta(id)
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    latest.insert("quickHash".into(), json!(fp));
    latest.insert("quickHashMtime".into(), json!(mtime_ms));
    meta.set_model_meta(id, &Value::Object(latest));
    Some((fp, true))
}

fn same_member_set(a: &[String], b: &[String]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let members: HashSet<&String> = a.iter().collect();
    b.iter().all(|item| members.contains(item))
}

/// 同尺寸组的快指纹分组（按组成员集合缓存；成员变化自动重建）。
async fn ensure_group_sweep(
    app: &AppHandle,
    size: u64,
    members: Vec<String>,
) -> Option<GroupSweep> {
    {
        let state = app.state::<AppState>();
        let inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cached) = inner.group_sweeps.get(&size) {
            if same_member_set(&cached.members, &members) {
                return Some(cached.clone());
            }
        }
    }
    let mut sorted = members;
    sorted.sort();
    let mut fps: HashMap<String, Option<String>> = HashMap::new();
    let mut buckets: HashMap<String, Vec<String>> = HashMap::new();
    let mut any_changed = false;
    for member in &sorted {
        let Ok(stat) = tokio::fs::metadata(io_path(Path::new(member))).await else {
            fps.insert(member.clone(), None);
            continue;
        };
        if !stat.is_file() {
            fps.insert(member.clone(), None);
            continue;
        }
        let sz = stat.len();
        let mtime = mtime_ms_of(&stat);
        {
            let state = app.state::<AppState>();
            let mut inner = state
                .warmup
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            remember_info(&mut inner, member, sz, mtime);
        }
        match ensure_quick_fingerprint(app, member, sz, mtime).await {
            Some((value, changed)) => {
                if changed {
                    any_changed = true;
                }
                buckets
                    .entry(value.clone())
                    .or_default()
                    .push(member.clone());
                fps.insert(member.clone(), Some(value));
            }
            None => {
                fps.insert(member.clone(), None);
            }
        }
    }
    if any_changed {
        let state = app.state::<AppState>();
        let mut meta = state.meta.lock().await;
        meta.save_delta_now().await;
    }
    let sweep = GroupSweep {
        members: sorted,
        fps,
        buckets,
    };
    {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.group_sweeps.insert(size, sweep.clone());
    }
    Some(sweep)
}

enum WarmupOutcome {
    Completed {
        id: String,
        hash: String,
    },
    Failed {
        id: String,
        mtime_ms: Option<f64>,
        error: String,
    },
    Skipped {
        id: String,
    },
}

/// 执行单个预热任务：stat → 候选两阶段筛选（快指纹）→ 缓存/负缓存复核 →
/// 全量 SHA256 → 版本竞态复核 → 写回元数据。
async fn execute_warmup_task(app: &AppHandle, task: &WarmupTask) -> WarmupOutcome {
    let id = task.id.clone();
    let stat = match tokio::fs::metadata(io_path(Path::new(&id))).await {
        Ok(meta) if meta.is_file() => meta,
        _ => return WarmupOutcome::Skipped { id },
    };
    let size = stat.len();
    let mtime_ms = mtime_ms_of(&stat);
    {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        remember_info(&mut inner, &id, size, mtime_ms);
    }
    // 缓存有效直接跳过（含按需任务）：既避免重复读盘，也阻止重复副本组
    // 在进程内互相补入队形成循环。
    let current_meta = load_meta_value(app, &id).await;
    if hash_cache_valid(Some(&current_meta), mtime_ms) {
        return WarmupOutcome::Skipped { id };
    }
    if !task.force {
        if task.mode == "off" {
            return WarmupOutcome::Skipped { id };
        }
        if task.mode == "candidates" {
            let members = {
                let state = app.state::<AppState>();
                let inner = state
                    .warmup
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                inner
                    .size_index
                    .get(&size)
                    .map(|set| set.iter().cloned().collect::<Vec<String>>())
                    .unwrap_or_default()
            };
            if members.len() < 2 {
                return WarmupOutcome::Skipped { id };
            }
            let Some(sweep) = ensure_group_sweep(app, size, members).await else {
                return WarmupOutcome::Skipped { id };
            };
            if let Some(Some(fp)) = sweep.fps.get(&id) {
                let bucket = sweep.buckets.get(fp).cloned().unwrap_or_default();
                if bucket.len() < 2 {
                    return WarmupOutcome::Skipped { id };
                }
                let pending_peers: Vec<String> = {
                    let state = app.state::<AppState>();
                    let inner = state
                        .warmup
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    bucket
                        .into_iter()
                        .filter(|peer| {
                            *peer != id
                                && !inner.queued.contains(peer)
                                && !inner.inflight.contains(peer)
                        })
                        .collect()
                };
                // 同伴已有有效全量哈希缓存则不再补入队（防重复副本组循环）
                let mut eligible: Vec<String> = Vec::new();
                for peer in pending_peers {
                    let peer_mtime = {
                        let state = app.state::<AppState>();
                        let inner = state
                            .warmup
                            .inner
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        inner
                            .known_info
                            .get(&peer)
                            .map(|(_, mtime)| *mtime)
                            .unwrap_or(0.0)
                    };
                    let peer_meta = load_meta_value(app, &peer).await;
                    if hash_cache_valid(Some(&peer_meta), peer_mtime) {
                        continue;
                    }
                    eligible.push(peer);
                }
                if !eligible.is_empty() {
                    let now = now_epoch_ms();
                    let state = app.state::<AppState>();
                    let mut inner = state
                        .warmup
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    for peer in eligible {
                        if inner.queued.contains(&peer) || inner.inflight.contains(&peer) {
                            continue;
                        }
                        let peer_mtime = inner
                            .known_info
                            .get(&peer)
                            .map(|(_, mtime)| *mtime)
                            .filter(|value| *value > 0.0);
                        if is_hash_fail_suppressed(&mut inner, &peer, peer_mtime, now) {
                            continue;
                        }
                        inner.queued.insert(peer.clone());
                        inner.queue.push_back(WarmupTask {
                            id: peer,
                            force: false,
                            mode: "candidates".to_string(),
                        });
                    }
                }
            }
        }
    }
    if !task.force {
        let suppressed = {
            let state = app.state::<AppState>();
            let mut inner = state
                .warmup
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            is_hash_fail_suppressed(
                &mut inner,
                &id,
                if mtime_ms > 0.0 { Some(mtime_ms) } else { None },
                now_epoch_ms(),
            )
        };
        if suppressed {
            return WarmupOutcome::Skipped { id };
        }
    }
    let hash = match sha256_file_hex(Path::new(&id)).await {
        Ok(hash) => hash,
        Err(err) => {
            return WarmupOutcome::Failed {
                id,
                mtime_ms: Some(mtime_ms),
                error: err.to_string(),
            }
        }
    };
    // 版本竞态防护：计算期间文件被覆盖/删除则丢弃本次结果
    let after = match tokio::fs::metadata(io_path(Path::new(&id))).await {
        Ok(meta) if meta.is_file() => meta,
        _ => return WarmupOutcome::Skipped { id },
    };
    let after_mtime = mtime_ms_of(&after);
    if mtime_ms > 0.0 && (after_mtime - mtime_ms).abs() >= 0.001 {
        return WarmupOutcome::Skipped { id };
    }
    {
        let state = app.state::<AppState>();
        let mut meta = state.meta.lock().await;
        let mut latest = meta
            .get_model_meta(&id)
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        latest.insert("hash".into(), json!(hash));
        latest.insert("hashMtime".into(), json!(mtime_ms));
        if meta.set_model_meta(&id, &Value::Object(latest)).is_none() {
            return WarmupOutcome::Skipped { id };
        }
        meta.save_delta_now().await;
    }
    {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.failures.remove(&id);
    }
    WarmupOutcome::Completed { id, hash }
}

async fn handle_warmup_outcome(app: &AppHandle, outcome: WarmupOutcome) {
    let state = app.state::<AppState>();
    match outcome {
        WarmupOutcome::Completed { id, hash } => {
            let (done, remaining) = {
                let mut inner = state
                    .warmup
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                inner.inflight.remove(&id);
                inner.done += 1;
                (inner.done, inner.queue.len() + inner.inflight.len())
            };
            let _ = crate::events::emit_to_main(
                app,
                "models:warmupProgress",
                json!({
                    "active": false,
                    "id": id,
                    "percent": 0,
                    "hashedBytes": 0,
                    "totalBytes": 0,
                    "done": done,
                    "remaining": remaining,
                    "hash": hash,
                    "completions": [{"id": id, "hash": hash}],
                }),
            );
            println!("[ModelVault] 后台哈希预热完成: {id}");
        }
        WarmupOutcome::Failed {
            id,
            mtime_ms,
            error,
        } => {
            let mut inner = state
                .warmup
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.inflight.remove(&id);
            record_hash_failure(&mut inner, &id, mtime_ms, &error);
        }
        WarmupOutcome::Skipped { id } => {
            let mut inner = state
                .warmup
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.inflight.remove(&id);
        }
    }
}

async fn spawn_warmup_lane(
    app: &AppHandle,
    set: &mut tokio::task::JoinSet<(WarmupTask, WarmupOutcome)>,
) -> bool {
    let task = {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut found = None;
        while let Some(task) = inner.queue.pop_front() {
            inner.queued.remove(&task.id);
            if inner.inflight.contains(&task.id) {
                continue;
            }
            inner.inflight.insert(task.id.clone());
            found = Some(task);
            break;
        }
        found
    };
    let Some(task) = task else {
        return false;
    };
    let app_clone = app.clone();
    set.spawn(async move {
        let outcome = execute_warmup_task(&app_clone, &task).await;
        (task, outcome)
    });
    true
}

async fn resolve_warmup_limit(app: &AppHandle) -> usize {
    let (concurrency, head, head_size, cached_profile) = {
        let state = app.state::<AppState>();
        let inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let head = inner.queue.front().cloned();
        let head_size = head
            .as_ref()
            .and_then(|task| inner.known_info.get(&task.id).map(|(size, _)| *size))
            .unwrap_or(0);
        let cached_profile = head
            .as_ref()
            .and_then(|task| inner.disk_profiles.get(&drive_key(&task.id)).copied());
        (inner.concurrency, head, head_size, cached_profile)
    };
    if concurrency > 0 {
        return concurrency.clamp(1, 4) as usize;
    }
    let Some(head) = head else {
        return 1;
    };
    if let Some(profile) = cached_profile {
        return profile.clamp(1, 4);
    }
    let mut probe_size = head_size;
    if probe_size == 0 {
        if let Ok(stat) = tokio::fs::metadata(io_path(Path::new(&head.id))).await {
            probe_size = stat.len();
        }
    }
    if probe_size < DISK_PROBE_MIN_FILE_BYTES {
        return 1;
    }
    let key = drive_key(&head.id);
    let probed = probe_disk_concurrency(&head.id, probe_size)
        .await
        .clamp(1, 4);
    {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.disk_profiles.insert(key, probed);
    }
    probed
}

fn ensure_warmup_drain(app: &AppHandle) {
    let started = {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.draining || inner.queue.is_empty() {
            false
        } else {
            inner.draining = true;
            inner.done = 0;
            true
        }
    };
    if started {
        let app_clone = app.clone();
        tauri::async_runtime::spawn(async move {
            warmup_drain_loop(app_clone).await;
        });
    }
}

async fn warmup_drain_loop(app: AppHandle) {
    let wake = app.state::<AppState>().warmup.wake.clone();
    let mut first_round = true;
    loop {
        let (has_queue, has_force) = {
            let state = app.state::<AppState>();
            let inner = state
                .warmup
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                !inner.queue.is_empty(),
                inner.queue.iter().any(|task| task.force),
            )
        };
        if !has_queue {
            break;
        }
        if first_round && !has_force {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(WARMUP_DELAY_MS)) => {}
                _ = wake.notified() => { continue; }
            }
        }
        first_round = false;
        let busy_scan = matches!(
            app.state::<AppState>().maintenance.current_kind(),
            Some("scan") | Some("partial-scan")
        );
        if busy_scan {
            tokio::time::sleep(Duration::from_millis(WARMUP_SCAN_PAUSE_POLL_MS)).await;
            continue;
        }
        let limit = resolve_warmup_limit(&app).await.max(1);
        let mut set: tokio::task::JoinSet<(WarmupTask, WarmupOutcome)> =
            tokio::task::JoinSet::new();
        while set.len() < limit {
            if !spawn_warmup_lane(&app, &mut set).await {
                break;
            }
        }
        if set.is_empty() {
            continue;
        }
        while let Some(joined) = set.join_next().await {
            if let Ok((_task, outcome)) = joined {
                handle_warmup_outcome(&app, outcome).await;
            }
            let busy_scan = matches!(
                app.state::<AppState>().maintenance.current_kind(),
                Some("scan") | Some("partial-scan")
            );
            if !busy_scan {
                while set.len() < limit {
                    if !spawn_warmup_lane(&app, &mut set).await {
                        break;
                    }
                }
            }
        }
    }
    let restart = {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.draining = false;
        inner.done = 0;
        !inner.queue.is_empty()
    };
    if restart {
        ensure_warmup_drain(&app);
    }
}

/// 请求后台哈希预热（去重入队；支持全量快照/局部快照/按需优先任务）。
async fn request_hash_warmup(
    app: &AppHandle,
    models: Vec<Value>,
    mode: &str,
    concurrency: Option<i64>,
    full_snapshot: bool,
    priority: bool,
) {
    if models.is_empty() && !full_snapshot {
        return;
    }
    let mode = if priority {
        "full"
    } else {
        normalize_warmup_mode(mode)
    };
    let mut entries: Vec<(String, f64, u64, bool)> = Vec::new();
    {
        let state = app.state::<AppState>();
        let meta = state.meta.lock().await;
        for model in &models {
            let Some(id) = model
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let mtime = model.get("mtimeMs").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let size = model.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let cached = hash_cache_valid(meta.get_model_meta(id).as_ref(), mtime);
            entries.push((id.to_string(), mtime, size, cached));
        }
    }
    let now = now_epoch_ms();
    let added;
    let mut removed_any = false;
    let mut wake_needed = false;
    {
        let state = app.state::<AppState>();
        let mut inner = state
            .warmup
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(value) = concurrency {
            inner.concurrency = if value <= 0 { 0 } else { value.clamp(1, 4) };
        }
        if full_snapshot {
            let before = inner.queue.len();
            inner.queue.retain(|task| task.force);
            inner.queued = inner.queue.iter().map(|task| task.id.clone()).collect();
            removed_any = before != inner.queue.len();
            inner.known_info.clear();
            inner.size_index.clear();
            inner.group_sweeps.clear();
        }
        // 先登记全部模型体积/时间，确保 candidates 的同尺寸组统计完整
        for (id, mtime, size, _) in &entries {
            if *size > 0 || *mtime > 0.0 {
                remember_info(&mut inner, id, *size, *mtime);
            }
        }
        let mut added_count = 0usize;
        for (id, mtime, size, cached) in &entries {
            if *cached && !priority {
                continue;
            }
            if priority {
                // 已在队任务升级为 force 并移至队首；在途任务不重复入队
                if inner.queued.contains(id) {
                    if let Some(pos) = inner.queue.iter().position(|task| &task.id == id) {
                        if let Some(mut task) = inner.queue.remove(pos) {
                            task.force = true;
                            task.mode = "full".to_string();
                            inner.queue.push_front(task);
                            added_count += 1;
                        }
                    }
                    continue;
                }
                if inner.inflight.contains(id) {
                    continue;
                }
                inner.queued.insert(id.clone());
                inner.queue.push_front(WarmupTask {
                    id: id.clone(),
                    force: true,
                    mode: "full".to_string(),
                });
                added_count += 1;
                continue;
            }
            if mode == "off" {
                continue;
            }
            if inner.queued.contains(id) || inner.inflight.contains(id) {
                continue;
            }
            let suppressed = is_hash_fail_suppressed(
                &mut inner,
                id,
                if *mtime > 0.0 { Some(*mtime) } else { None },
                now,
            );
            if suppressed {
                continue;
            }
            if mode == "candidates" && *size > 0 {
                let group_len = inner.size_index.get(size).map(|set| set.len()).unwrap_or(0);
                if group_len < 2 {
                    continue;
                }
            }
            inner.queued.insert(id.clone());
            inner.queue.push_back(WarmupTask {
                id: id.clone(),
                force: false,
                mode: mode.to_string(),
            });
            added_count += 1;
        }
        // candidates 闭环：后续请求发现同尺寸新同伴时，为体积索引中此前被
        // 跳过/未入队且尚无有效哈希缓存的成员补入队（对齐旧 enqueueCollisionPeers）。
        if mode == "candidates" && !priority {
            let cache_map: HashMap<&str, bool> = entries
                .iter()
                .map(|(id, _, _, cached)| (id.as_str(), *cached))
                .collect();
            let mut touched_sizes: HashSet<u64> = HashSet::new();
            for (_, _, size, _) in &entries {
                if *size > 0 {
                    touched_sizes.insert(*size);
                }
            }
            for size in touched_sizes {
                let members: Vec<String> = match inner.size_index.get(&size) {
                    Some(set) if set.len() >= 2 => set.iter().cloned().collect(),
                    _ => continue,
                };
                for member in members {
                    if inner.queued.contains(&member) || inner.inflight.contains(&member) {
                        continue;
                    }
                    if cache_map.get(member.as_str()).copied().unwrap_or(false) {
                        continue;
                    }
                    let member_mtime = inner
                        .known_info
                        .get(&member)
                        .map(|(_, mtime)| *mtime)
                        .filter(|value| *value > 0.0);
                    if is_hash_fail_suppressed(&mut inner, &member, member_mtime, now) {
                        continue;
                    }
                    inner.queued.insert(member.clone());
                    inner.queue.push_back(WarmupTask {
                        id: member,
                        force: false,
                        mode: "candidates".to_string(),
                    });
                    added_count += 1;
                }
            }
        }
        added = added_count > 0;
        if added && priority {
            wake_needed = inner.draining;
        }
        let remaining = inner.queue.len();
        drop(inner);
        if added || (full_snapshot && removed_any) {
            let _ = crate::events::emit_to_main(
                app,
                "models:warmupProgress",
                json!({
                    "active": false,
                    "id": "",
                    "percent": 0,
                    "hashedBytes": 0,
                    "totalBytes": 0,
                    "done": 0,
                    "remaining": remaining,
                }),
            );
        }
    }
    if wake_needed {
        let state = app.state::<AppState>();
        state.warmup.wake.notify_one();
    }
    let _ = added;
    ensure_warmup_drain(app);
}

/// 启动后台哈希预热（全量快照：candidates/full/off；按设置并发计算并回写缓存）。
pub fn spawn_hash_warmup(app: AppHandle, models: Vec<Value>, mode: &str, concurrency: i64) {
    spawn_hash_warmup_range(app, models, mode, concurrency, true);
}

/// 局部扫描后的预热请求（非完整快照：不清空既有队列/体积索引）。
pub fn spawn_hash_warmup_partial(app: AppHandle, models: Vec<Value>, mode: &str, concurrency: i64) {
    spawn_hash_warmup_range(app, models, mode, concurrency, false);
}

fn spawn_hash_warmup_range(
    app: AppHandle,
    models: Vec<Value>,
    mode: &str,
    concurrency: i64,
    full_snapshot: bool,
) {
    if models.is_empty() && mode == "off" {
        return;
    }
    let mode = mode.to_string();
    tauri::async_runtime::spawn(async move {
        request_hash_warmup(&app, models, &mode, Some(concurrency), full_snapshot, false).await;
    });
}

/// 按需优先预热（详情页/识别链路，`models:warmupHash`）：插队并立即调度。
pub fn request_priority_warmup(app: AppHandle, id: String) {
    tauri::async_runtime::spawn(async move {
        request_hash_warmup(&app, vec![json!({"id": id})], "full", None, false, true).await;
    });
}

/* ---------------- 退出落盘与渲染进程存活监控 ---------------- */

/// 退出前收尾：停止目录监控、清空预热队列与延迟缩略图任务、等待元数据落盘、
/// 保存窗口状态（对齐旧 `quit.js` 的退出编排；调用方负责总超时上限）。
pub async fn flush_before_exit(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.watcher.stop();
    state.warmup.clear_for_library_switch();
    app.state::<crate::media::MediaRuntime>()
        .thumbs
        .clear_deferred_jobs();
    {
        let mut meta = state.meta.lock().await;
        meta.flush().await;
    }
    crate::window::persist_window_state(app);
    crate::logger::info("[ModelVault] 退出前数据落盘完成");
}

const RENDERER_HEARTBEAT_INTERVAL_MS: u64 = 5_000;
const RENDERER_HEARTBEAT_STALE_MS: u64 = 30_000;
const RENDERER_SUSPEND_GAP_MS: u64 = 15_000;
const RENDERER_RELOAD_MAX: u32 = 2;
const RENDERER_RELOAD_DELAY_MS: u64 = 1_000;
const RENDERER_SURVIVAL_RESET_MS: u64 = 10_000;
const RENDERER_RECOVER_TOTAL_MAX: u32 = 20;

#[derive(Default)]
struct RendererWatchdogState {
    consecutive: u32,
    total_recovered: u32,
    last_recovery_at: Option<Instant>,
    waiting_dialog: bool,
}

enum RendererRecoveryAction {
    Reload {
        delay: Duration,
        consecutive: u32,
        total: u32,
    },
    GiveUp(u32),
}

fn spawn_renderer_give_up_dialog(
    app: AppHandle,
    count: u32,
    wd_state: Arc<Mutex<RendererWatchdogState>>,
) {
    tauri::async_runtime::spawn(async move {
        let parent = app.get_webview_window("main");
        let response = crate::platform::dialog::show_message(
            &app,
            parent.as_ref(),
            "模匣",
            &format!("渲染进程连续异常退出（{count} 次）"),
            Some("自动恢复未成功。可重新加载页面（界面状态会从本地索引恢复），或退出应用。"),
            tauri_plugin_dialog::MessageDialogKind::Error,
            crate::platform::dialog::MessageButtons::Confirm {
                ok: "重新加载".to_string(),
                cancel: "退出".to_string(),
            },
        )
        .await;
        if response == 0 {
            {
                let mut wd = wd_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                wd.consecutive = 0;
                wd.waiting_dialog = false;
            }
            app.state::<AppState>().touch_renderer_heartbeat();
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.reload();
            }
        } else {
            app.exit(0);
        }
    });
}

/// 渲染进程存活监控（WebView2 崩溃/卡死自动恢复）：
/// 渲染层每 5s 经 `internal_renderer_heartbeat` 上报心跳；窗口可见且超过
/// 30s 无心跳视为渲染进程失联，按 1s×次数退避自动重载（至多 2 次），
/// 连续超限或会话累计达 20 次弹原生框交用户决策（对齐旧 OPT-12 编排）。
/// 系统休眠/挂起恢复（监控 tick 间隔异常拉长）重置心跳基准，避免误判。
pub fn schedule_renderer_watchdog(app: AppHandle) {
    let wd_state = Arc::new(Mutex::new(RendererWatchdogState::default()));
    tauri::async_runtime::spawn(async move {
        let mut last_tick = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(RENDERER_HEARTBEAT_INTERVAL_MS)).await;
            let gap = last_tick.elapsed();
            last_tick = Instant::now();
            if gap.as_millis() as u64 > RENDERER_SUSPEND_GAP_MS {
                app.state::<AppState>().touch_renderer_heartbeat();
                continue;
            }
            let Some(window) = app.get_webview_window("main") else {
                continue;
            };
            if !window.is_visible().unwrap_or(true) || window.is_minimized().unwrap_or(false) {
                continue;
            }
            let now = now_epoch_ms();
            let last_hb = app.state::<AppState>().renderer_heartbeat_ms();
            let age = now.saturating_sub(last_hb);
            let action = {
                let mut wd = wd_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if wd.waiting_dialog {
                    None
                } else if age < RENDERER_HEARTBEAT_STALE_MS {
                    if wd.consecutive > 0 {
                        if let Some(at) = wd.last_recovery_at {
                            if at.elapsed() >= Duration::from_millis(RENDERER_SURVIVAL_RESET_MS) {
                                wd.consecutive = 0;
                            }
                        }
                    }
                    None
                } else {
                    wd.consecutive += 1;
                    if wd.consecutive > RENDERER_RELOAD_MAX
                        || wd.total_recovered >= RENDERER_RECOVER_TOTAL_MAX
                    {
                        wd.waiting_dialog = true;
                        Some(RendererRecoveryAction::GiveUp(wd.consecutive))
                    } else {
                        let delay =
                            Duration::from_millis(RENDERER_RELOAD_DELAY_MS * wd.consecutive as u64);
                        wd.total_recovered += 1;
                        wd.last_recovery_at = Some(Instant::now());
                        Some(RendererRecoveryAction::Reload {
                            delay,
                            consecutive: wd.consecutive,
                            total: wd.total_recovered,
                        })
                    }
                }
            };
            match action {
                None => {}
                Some(RendererRecoveryAction::GiveUp(count)) => {
                    eprintln!("[ModelVault] 渲染进程自动恢复放弃（连续 {count} 次），交由用户决策");
                    spawn_renderer_give_up_dialog(app.clone(), count, wd_state.clone());
                }
                Some(RendererRecoveryAction::Reload {
                    delay,
                    consecutive,
                    total,
                }) => {
                    eprintln!(
                        "[ModelVault] 渲染进程心跳丢失，准备恢复：重载页面（第 {consecutive}/{RENDERER_RELOAD_MAX} 次，累计 {total}）"
                    );
                    tokio::time::sleep(delay).await;
                    app.state::<AppState>().touch_renderer_heartbeat();
                    if let Some(window) = app.get_webview_window("main") {
                        let _ = window.reload();
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warmup_backoff_grows_and_caps() {
        assert_eq!(warmup_backoff_ms(1), HASH_FAIL_RETRY_BASE_MS);
        assert_eq!(warmup_backoff_ms(2), HASH_FAIL_RETRY_BASE_MS * 4);
        assert_eq!(warmup_backoff_ms(3), HASH_FAIL_RETRY_BASE_MS * 16);
        assert_eq!(warmup_backoff_ms(20), HASH_FAIL_RETRY_MAX_MS);
        let mut inner = WarmupInner::default();
        record_hash_failure(&mut inner, "a", Some(10.0), "io");
        assert_eq!(inner.failures.get("a").unwrap().attempts, 1);
        record_hash_failure(&mut inner, "a", Some(10.0), "io");
        assert_eq!(inner.failures.get("a").unwrap().attempts, 2);
        assert!(is_hash_fail_suppressed(&mut inner, "a", Some(10.0), 0));
        assert!(!is_hash_fail_suppressed(
            &mut inner,
            "a",
            Some(10.0),
            u64::MAX
        ));
        // 文件版本变化（mtime 不同）立即失效负缓存
        assert!(!is_hash_fail_suppressed(&mut inner, "a", Some(11.0), 0));
        assert!(!inner.failures.contains_key("a"));
    }

    #[test]
    fn disk_latency_classification_matches_legacy_thresholds() {
        assert_eq!(classify_random_read_latency(1.9), 4);
        assert_eq!(classify_random_read_latency(2.0), 2);
        assert_eq!(classify_random_read_latency(7.9), 2);
        assert_eq!(classify_random_read_latency(8.0), 1);
        assert_eq!(classify_random_read_latency(f64::NAN), 1);
        assert_eq!(classify_random_read_latency(-1.0), 1);
    }

    #[test]
    fn warmup_queue_priority_and_dedupe_helpers() {
        let mut inner = WarmupInner::default();
        remember_info(&mut inner, r"D:\m\a.safetensors", 100, 1.0);
        remember_info(&mut inner, r"D:\m\b.safetensors", 100, 2.0);
        assert_eq!(inner.size_index.get(&100).map(|set| set.len()), Some(2));
        // 同尺寸组三成员 => 缓存失效
        remember_info(&mut inner, r"D:\m\c.safetensors", 100, 3.0);
        assert!(inner.group_sweeps.is_empty());
        // 尺寸变化：旧组移除、新组成立
        remember_info(&mut inner, r"D:\m\a.safetensors", 200, 4.0);
        assert_eq!(inner.size_index.get(&100).map(|set| set.len()), Some(2));
        assert_eq!(inner.size_index.get(&200).map(|set| set.len()), Some(1));
        assert_eq!(
            inner.known_info.get(r"D:\m\a.safetensors").copied(),
            Some((200, 4.0))
        );
    }

    #[tokio::test]
    async fn quick_fingerprint_matches_head_tail_sha256() {
        let dir = std::env::temp_dir().join(format!(
            "modelvault-quick-fp-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.bin");
        std::fs::write(&small, b"hello quick fingerprint").unwrap();
        let fp = compute_quick_fingerprint(&small.to_string_lossy(), 0)
            .await
            .unwrap();
        let expected = hex_digest(&Sha256::digest(b"hello quick fingerprint"));
        assert_eq!(fp, expected);
        // 大于 2MB 的文件：头 1MB + 尾 1MB（中段被跳过）
        let large = dir.join("large.bin");
        let mut bytes = vec![0u8; 2 * 1024 * 1024 + 4096];
        let total_len = bytes.len();
        bytes[0] = 1;
        bytes[total_len - 1] = 2;
        std::fs::write(&large, &bytes).unwrap();
        let fp = compute_quick_fingerprint(&large.to_string_lossy(), total_len as u64)
            .await
            .unwrap();
        let mut hasher = Sha256::new();
        hasher.update(&bytes[..1024 * 1024]);
        hasher.update(&bytes[total_len - 1024 * 1024..]);
        assert_eq!(fp, hex_digest(&hasher.finalize()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stat_snapshot_diff_detects_same_name_overwrite_and_hot_scope() {
        let root = r"D:\Models";
        let mut old = HashMap::new();
        old.insert(
            r"D:\Models\LoRA".to_string(),
            vec![StatEntry {
                name: "a.safetensors".to_string(),
                is_dir: false,
                size: Some(10),
                mtime_ms: Some(1000.0),
            }],
        );
        let mut new = old.clone();
        new.insert(
            r"D:\Models\LoRA".to_string(),
            vec![StatEntry {
                name: "a.safetensors".to_string(),
                is_dir: false,
                size: Some(12),
                mtime_ms: Some(2000.0),
            }],
        );
        assert_eq!(stat_snapshot_diff(root, &old, &new), vec!["LoRA"]);
        assert!(stat_snapshot_diff(root, &old, &old).is_empty());
        assert!(rel_is_root_or_hot(
            root,
            r"D:\Models\LoRA\角色",
            &["LoRA".to_string()]
        ));
        assert!(rel_is_root_or_hot(root, root, &[]));
        assert!(!rel_is_root_or_hot(
            root,
            r"D:\Models\Other",
            &["LoRA".to_string()]
        ));
    }

    #[tokio::test]
    async fn watcher_hot_subset_and_content_diff_detect_same_name_overwrite() {
        let dir = std::env::temp_dir().join(format!(
            "modelvault-watcher-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let sub = dir.join("Sub");
        let other = dir.join("Other");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(sub.join("a.txt"), b"abc").unwrap();
        std::fs::write(dir.join("b.txt"), b"x").unwrap();
        std::fs::write(other.join("c.txt"), b"c").unwrap();
        let root_text = dir.to_string_lossy().into_owned();
        let sub_text = sub.to_string_lossy().into_owned();
        let other_text = other.to_string_lossy().into_owned();
        let excludes: HashSet<String> = HashSet::new();
        let full = collect_snapshot(&root_text, &excludes).await;
        assert_eq!(full.get(&sub_text), Some(&vec!["a.txt".to_string()]));
        assert_eq!(full.get(&other_text), Some(&vec!["c.txt".to_string()]));
        let subset = collect_snapshot_subset(&root_text, &excludes, &["Sub".to_string()]).await;
        assert!(subset.contains_key(&root_text));
        assert_eq!(subset.get(&sub_text), Some(&vec!["a.txt".to_string()]));
        assert!(!subset.contains_key(&other_text));

        let old_entries = stat_dir_entries(&sub_text, &full[&sub_text]).await;
        assert_eq!(old_entries[0].size, Some(3));
        assert!(old_entries[0].mtime_ms.unwrap_or(0.0) > 0.0);
        std::fs::write(sub.join("a.txt"), b"overwritten-content").unwrap();
        let new_entries = stat_dir_entries(&sub_text, &full[&sub_text]).await;
        assert_ne!(old_entries[0], new_entries[0]);
        let mut old_map = HashMap::new();
        old_map.insert(sub_text.clone(), old_entries);
        let mut new_map = HashMap::new();
        new_map.insert(sub_text, new_entries);
        assert_eq!(
            stat_snapshot_diff(&root_text, &old_map, &new_map),
            vec!["Sub".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_descendants_keeps_top_level_subtrees() {
        let mut dirs = vec![
            "LoRA/a".to_string(),
            "LoRA".to_string(),
            "".to_string(),
            "Other/x".to_string(),
            "LoRA/a".to_string(),
        ];
        prune_descendants(&mut dirs);
        assert_eq!(dirs, vec!["LoRA", "", "Other/x"]);
    }

    #[test]
    fn snapshot_diff_reports_changed_dirs() {
        let root = r"D:\Models";
        let mut old = HashMap::new();
        old.insert(
            r"D:\Models\LoRA".to_string(),
            vec!["a.safetensors".to_string()],
        );
        let mut new = HashMap::new();
        new.insert(
            r"D:\Models\LoRA".to_string(),
            vec!["a.safetensors".to_string(), "b.safetensors".to_string()],
        );
        let diff = snapshot_diff(root, &old, &new);
        assert_eq!(diff, vec!["LoRA"]);
        let diff = snapshot_diff(root, &new, &new);
        assert!(diff.is_empty());
    }
}
