//! 后台任务运行时：目录监控轮询（autoRescan）、自动定期元数据备份、
//! 后台哈希预热（Civitai 识别加速）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use modelvault_core::backup::{build_backup_parts, write_backup_zip};
use modelvault_core::fs::CancelFlag;
use modelvault_core::media::hash::sha256_file_hex;
use modelvault_core::paths::{io_path, relative_within};
use modelvault_core::scan::{is_excluded_scan_entry_name, is_excluded_scan_name, MAX_SCAN_DEPTH};
use modelvault_core::store::{BACKUPS_DIR, DATA_DIR};

use crate::state::AppState;

/* ---------------- 目录监控（轮询快照） ---------------- */

struct ActiveWatcher {
    root: String,
    cancel: CancelFlag,
    snapshot: Arc<Mutex<HashMap<String, Vec<String>>>>,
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
        let snapshot = Arc::new(Mutex::new(baseline.unwrap_or_default()));
        let cancel = CancelFlag::new();
        let app_clone = app.clone();
        let root_owned = root.to_string();
        let excludes: HashSet<String> = exclude_dirs.iter().map(|d| d.to_lowercase()).collect();
        let snapshot_for_task = snapshot.clone();
        let cancel_for_task = cancel.clone();
        tauri::async_runtime::spawn(async move {
            watcher_loop(
                app_clone,
                root_owned,
                excludes,
                snapshot_for_task,
                cancel_for_task,
            )
            .await;
        });
        *inner = Some(ActiveWatcher {
            root: root.to_string(),
            cancel,
            snapshot,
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
        let mut snapshot = active
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 清除受影响子树内旧条目（失败子树保留）
        snapshot.retain(|dir, _| {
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
            snapshot.insert(dir.clone(), names.clone());
        }
    }
}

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

async fn watcher_loop(
    app: AppHandle,
    root: String,
    excludes: HashSet<String>,
    snapshot: Arc<Mutex<HashMap<String, Vec<String>>>>,
    cancel: CancelFlag,
) {
    // 首次建立基线（若扫描未提供）：只播种不广播
    {
        let empty = snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty();
        if empty {
            let baseline = collect_snapshot(&root, &excludes).await;
            *snapshot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = baseline;
        }
    }
    let mut pending: Vec<String> = Vec::new();
    let mut deadline: Option<Instant> = None;
    let mut idle_rounds: usize = 0;
    let mut error_retries: usize = 0;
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
        tokio::time::sleep(sleep).await;
        if cancel.is_cancelled() {
            return;
        }
        // 与旧 O8 一致：主窗口不可见时不做目录树读取（避免后台常驻 IO）
        let visible = app
            .get_webview_window("main")
            .map(|window| window.is_visible().unwrap_or(true))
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
        let current = collect_snapshot(&root, &excludes).await;
        let changed = {
            let guard = snapshot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            snapshot_diff(&root, &guard, &current)
        };
        if !changed.is_empty() {
            *snapshot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = current;
            pending.extend(changed);
            prune_descendants(&mut pending);
            pending.sort();
            idle_rounds = 0;
            if deadline.is_none() {
                deadline =
                    Some(Instant::now() + Duration::from_millis(WATCHER_BROADCAST_DEBOUNCE_MS));
            }
        } else if deadline.is_none() {
            idle_rounds += 1;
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

/// 启动后台哈希预热（candidates/full/off；按设置并发计算并回写元数据缓存）。
pub fn spawn_hash_warmup(app: AppHandle, models: Vec<Value>, mode: &str, concurrency: i64) {
    if mode == "off" || models.is_empty() {
        return;
    }
    let mode = mode.to_string();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        // 读取当前缺失哈希的模型集合
        let mut needed: Vec<(String, f64, u64)> = Vec::new();
        {
            let meta = state.meta.lock().await;
            for model in &models {
                let Some(id) = model.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let mtime = model.get("mtimeMs").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let size = model.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                if size == 0 {
                    continue;
                }
                let needs = match meta.get_model_meta(id) {
                    Some(existing) => {
                        let hash = existing.get("hash").and_then(|v| v.as_str()).unwrap_or("");
                        let hash_mtime = existing
                            .get("hashMtime")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        hash.is_empty() || (hash_mtime - mtime).abs() >= 0.001
                    }
                    None => true,
                };
                if needs {
                    needed.push((id.to_string(), mtime, size));
                }
            }
        }
        if mode == "candidates" {
            // 仅同尺寸组（>=2 个模型）计算，节省磁盘 IO
            let mut size_counts: HashMap<u64, usize> = HashMap::new();
            for model in &models {
                if let Some(size) = model.get("size").and_then(|v| v.as_u64()) {
                    if size > 0 {
                        *size_counts.entry(size).or_insert(0) += 1;
                    }
                }
            }
            needed.retain(|(_, _, size)| size_counts.get(size).copied().unwrap_or(0) > 1);
        }
        if needed.is_empty() {
            return;
        }
        // 进行中去重：loadStore/openLibrary/scan 可能连续触发预热，同一模型同轮
        // 只允许一个任务读盘计算，避免重复 SHA256 IO 与重复落盘。
        let selected: Vec<(String, f64, u64)> = {
            let state = app.state::<AppState>();
            let mut inflight = state
                .warmup_inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut selected = Vec::new();
            for item in needed {
                if inflight.insert(item.0.clone()) {
                    selected.push(item);
                }
            }
            selected
        };
        if selected.is_empty() {
            return;
        }
        let limit = if concurrency <= 0 {
            1usize
        } else {
            concurrency.clamp(1, 4) as usize
        };
        let total = selected.len();
        let mut done = 0usize;
        for chunk in selected.chunks(limit) {
            let mut set: tokio::task::JoinSet<(String, f64, String)> = tokio::task::JoinSet::new();
            for (id, mtime, _) in chunk {
                let id_owned = id.clone();
                let mtime_owned = *mtime;
                set.spawn(async move {
                    let hash = sha256_file_hex(Path::new(&id_owned))
                        .await
                        .unwrap_or_default();
                    (id_owned, mtime_owned, hash)
                });
            }
            while let Some(joined) = set.join_next().await {
                let Ok((id, mtime, hash)) = joined else {
                    continue;
                };
                if hash.is_empty() {
                    let state = app.state::<AppState>();
                    state
                        .warmup_inflight
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&id);
                    continue;
                }
                {
                    let state = app.state::<AppState>();
                    let mut meta = state.meta.lock().await;
                    // 未标注模型同样需要落缓存（此前仅更新已有元数据条目，
                    // 导致全库多数模型预热后哈希永远不落盘）
                    let mut next = meta
                        .get_model_meta(&id)
                        .and_then(|existing| existing.as_object().cloned())
                        .unwrap_or_default();
                    next.insert("hash".into(), json!(hash));
                    next.insert("hashMtime".into(), json!(mtime));
                    if meta.set_model_meta(&id, &Value::Object(next)).is_some() {
                        meta.save_delta_now().await;
                    }
                }
                {
                    let state = app.state::<AppState>();
                    state
                        .warmup_inflight
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&id);
                }
                done += 1;
                let _ = crate::events::emit_to_main(
                    &app,
                    "models:warmupProgress",
                    json!({
                        "active": false,
                        "id": id,
                        "percent": 0,
                        "hashedBytes": 0,
                        "totalBytes": 0,
                        "done": done,
                        "remaining": total.saturating_sub(done),
                        "hash": hash,
                        "completions": [{"id": id, "hash": hash}],
                    }),
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
