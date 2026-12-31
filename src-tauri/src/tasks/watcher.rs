//! 目录监控运行时：轮询快照比对 + 内容校验轮转 + 变更广播（autoRescan）。
//!
//! 状态机集中在 `watcher_loop`，对外仅暴露 `WatcherRuntime`。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::json;
use tauri::{AppHandle, Manager};
use tokio::sync::Notify;

use modelvault_core::fs::CancelFlag;
use modelvault_core::paths::{io_path, relative_within};
use modelvault_core::scan::{is_excluded_scan_entry_name, is_excluded_scan_name, MAX_SCAN_DEPTH};

use crate::state::AppState;

/// 空闲巡检退避阶梯（与旧 watcher-state.js DEFAULT_BACKOFF 一致）。
const WATCHER_IDLE_BACKOFF_MS: [u64; 4] = [2000, 5000, 10000, 30000];
/// 变更广播防抖（与旧 watcher-state.js DEFAULT_BROADCAST_DEBOUNCE 一致）。
const WATCHER_BROADCAST_DEBOUNCE_MS: u64 = 3000;
/// 监控异常重试阶梯/上限（与旧 watcher-state.js OPT-16 一致）。
const WATCHER_ERROR_RETRY_LADDER_MS: [u64; 4] = [30000, 60000, 120000, 300000];
const WATCHER_MAX_ERROR_RETRIES: usize = 5;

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
        full_names
            .len()
            .div_ceil(WATCHER_FULL_WALK_INTERVAL as usize),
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

#[cfg(test)]
mod tests {
    use super::super::now_ms;
    use super::*;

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
            now_ms()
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
